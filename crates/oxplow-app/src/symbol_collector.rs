//! The symbol collector (`.context/language-support.md` "The index"): the
//! `symbols.collect` pump consumer on `snapshot.taken` (registered after
//! `search.index`). The index is stored once per file version — a path and
//! the content hash its snapshot row already carries — so for each file a
//! snapshot changed in a supported language, a version another stream (or
//! an earlier snapshot) already parsed is neither read nor parsed again.
//! Otherwise it reads the file as the snapshot captured it and extracts its
//! definitions and relations with oxplow's own tree-sitter queries
//! (`oxplow_code_metrics::extract`). A snapshot that kept no contents
//! ("Track changes only") is read from the working tree, and only when its
//! bytes are still the ones the snapshot hashed. Versions no live tree
//! names any more are pruned. Each snapshot's coverage is a
//! `symbol_capture` row (`v_symbol_capture`). At boot, [`backfill`] parses
//! every version the live trees name that isn't stored.

use std::sync::{Arc, Weak};

use oxplow_db::{FileVersion, RelationRow, SnapshotStorage, SymbolCapture, SymbolRow};
use oxplow_domain::stores::StreamStore;
use oxplow_domain::{DomainError, StoredEvent, StreamId};

use crate::blob_store::BlobStore;
use crate::event_pump::AsyncEventConsumer;
use crate::Services;

pub const SYMBOLS_COLLECT: &str = "symbols.collect";

/// Register the collector on `svc`'s pump (boot, after `search.index`).
pub fn register(svc: &Arc<Services>) {
    svc.event_pump.register_async(Arc::new(SymbolCollector {
        services: Arc::downgrade(svc),
    }));
}

struct SymbolCollector {
    services: Weak<Services>,
}

#[async_trait::async_trait]
impl AsyncEventConsumer for SymbolCollector {
    fn name(&self) -> &'static str {
        SYMBOLS_COLLECT
    }

    fn handles(&self, event_type: &str) -> bool {
        matches!(
            event_type,
            "snapshot.taken" | "snapshot.base_recorded" | "stream.archived"
        )
    }

    async fn handle(&self, event: &StoredEvent) -> Result<(), DomainError> {
        let Some(svc) = self.services.upgrade() else {
            return Err(DomainError::Busy("services are shutting down".into()));
        };
        let payload = &event.envelope.payload;
        // An archived stream's tree names nothing any more: the versions
        // only it had go.
        if event.envelope.event_type == "stream.archived" {
            return svc.symbol_store.prune(None).await.map(|_| ());
        }
        // A worktree's base joined its tree: parse what it names that has
        // no version.
        if event.envelope.event_type == "snapshot.base_recorded" {
            let Some(stream) = payload["stream"]
                .as_str()
                .and_then(|s| s.parse::<StreamId>().ok())
            else {
                return Ok(());
            };
            let _one_at_a_time = svc.symbol_backfill.lock().await;
            let languages = svc.languages.current();
            return fill_stream(&svc, stream, &languages).await.map(|_| ());
        }
        if payload["unchanged"].as_bool() == Some(true) {
            return Ok(());
        }
        let stream = payload["stream"]
            .as_str()
            .and_then(|s| s.parse::<StreamId>().ok());
        let snapshot = payload["snapshot"].as_i64();
        let (Some(stream), Some(snapshot)) = (stream, snapshot) else {
            return Ok(());
        };
        collect(&svc, stream, snapshot).await.map(|_| ())
    }
}

/// A file to collect: its path, the content hash that keys its version,
/// and where its bytes are.
struct Wanted {
    path: String,
    hash: Option<String>,
    storage: SnapshotStorage,
    address: Option<String>,
}

/// Collect the files `snapshot` changed for `stream`: store a version for
/// each one not stored yet, record the capture, and prune the versions of
/// those paths no live tree names any more. Returns how many files were
/// parsed.
pub async fn collect(
    svc: &Services,
    stream: StreamId,
    snapshot: i64,
) -> Result<usize, DomainError> {
    let mut changed = svc.snapshot_store.list_files_for_snapshot(snapshot).await?;
    changed.sort_by(|a, b| a.path.cmp(&b.path));
    let languages = svc.languages.current();
    let paths: Vec<String> = changed.iter().map(|f| f.path.clone()).collect();
    let wanted: Vec<Wanted> = changed
        .into_iter()
        .filter(|f| f.storage != SnapshotStorage::Deleted && languages.for_path(&f.path).is_some())
        .map(|f| Wanted {
            hash: f.content_hash.or_else(|| {
                (f.storage == SnapshotStorage::Oxplow)
                    .then(|| f.blob_hash.clone())
                    .flatten()
            }),
            path: f.path,
            storage: f.storage,
            address: f.blob_hash,
        })
        .collect();
    let (versions, capture) = parse_unknown(svc, stream, &languages, wanted).await?;
    let parsed = versions.len();
    svc.symbol_store.record_versions(versions).await?;
    if capture != SymbolCapture::default() {
        svc.symbol_store
            .record_capture(stream.value(), snapshot, capture)
            .await?;
    }
    // An edit or a deletion leaves the path's earlier version unnamed,
    // unless another stream still has it.
    svc.symbol_store.prune(Some(paths)).await?;
    Ok(parsed)
}

/// Key each of `wanted` by its content hash (hashing a git object not
/// hashed yet, once, persisted), and parse those with no version stored.
/// A file that can't be read, or whose working-tree bytes no longer match
/// the hash when the snapshot kept no contents, is counted as failed.
async fn parse_unknown(
    svc: &Services,
    stream: StreamId,
    languages: &oxplow_code_metrics::Languages,
    mut wanted: Vec<Wanted>,
) -> Result<(Vec<FileVersion>, SymbolCapture), DomainError> {
    let mut capture = SymbolCapture::default();
    let oids: Vec<String> = wanted
        .iter()
        .filter(|w| w.hash.is_none() && w.storage == SnapshotStorage::Git)
        .filter_map(|w| w.address.clone())
        .collect();
    if !oids.is_empty() {
        let hashed = svc.snapshot_store.git_content_hashes(oids).await?;
        for w in wanted.iter_mut().filter(|w| w.hash.is_none()) {
            w.hash = w.address.as_ref().and_then(|a| hashed.get(a).cloned());
        }
    }
    let keys: Vec<(String, String)> = wanted
        .iter()
        .filter_map(|w| Some((w.path.clone(), w.hash.clone()?)))
        .collect();
    let known = svc.symbol_store.known_versions(keys).await?;
    let keeps_contents = svc.snapshot_captures.no_contents_reason().is_none();
    let files_api = svc.snapshot_files();
    let mut texts = Vec::new();
    for w in wanted {
        // No hash (an oversize file, a git object that is gone): nothing to
        // key a version by.
        let Some(hash) = w.hash else {
            capture.files_failed += 1;
            continue;
        };
        if known.contains(&(w.path.clone(), hash.clone())) {
            capture.files_collected += 1;
            continue;
        }
        let bytes = if keeps_contents {
            match w.address {
                Some(address) => files_api.read_bytes(w.storage, address).await.ok(),
                None => None,
            }
        } else {
            // The worktree may have moved on since the snapshot: a version
            // is only ever what the snapshot hashed.
            svc.workspace_files
                .read(Some(&stream.to_string()), w.path.clone())
                .await
                .ok()
                .map(|f| f.content.into_bytes())
                .filter(|b| BlobStore::hash(b) == hash)
        };
        match bytes.and_then(|b| String::from_utf8(b).ok()) {
            Some(text) => {
                capture.files_collected += 1;
                texts.push((w.path, hash, text));
            }
            None => capture.files_failed += 1,
        }
    }
    // Parsing is CPU work: off the async threads.
    let languages = languages.clone();
    let versions = tokio::task::spawn_blocking(move || {
        texts
            .into_iter()
            .filter_map(|(path, hash, text)| {
                let language = languages.for_path(&path)?;
                Some(file_version(&path, hash, &text, language))
            })
            .collect()
    })
    .await
    .map_err(|e| DomainError::Invalid(format!("the symbol parse stopped: {e}")))?;
    Ok((versions, capture))
}

/// What one pass reads from a file: part of each version's fingerprint, so
/// a pass that reads more restates every version once.
const INDEX_READS: &str = "definitions+imports+implements+module-items";

/// What a version of `language`'s files is parsed with: the language's own
/// fingerprint (its pack's declaration and files) and what a pass reads. A
/// pack edited, turned off or on restates only its own files.
fn language_fp(language: &oxplow_code_metrics::Language) -> String {
    format!("{:016x}:{INDEX_READS}", language.fingerprint())
}

/// Bring the index in line with the language set and the live trees: drop
/// the versions of languages no longer in the set or parsed with another
/// fingerprint, parse every file a live stream's current tree names that
/// has no version (a new database, a pack changed while oxplow was off, a
/// stream whose collection was missed), then prune what no tree names.
/// Boot runs it, and so does each activation that changes the set. Returns
/// how many files were parsed.
pub async fn backfill(svc: &Services) -> Result<usize, DomainError> {
    // One at a time; the set is read after the wait, so a restate that queued
    // behind another starts from the set as it stands then.
    let _one_at_a_time = svc.symbol_backfill.lock().await;
    let languages = svc.languages.current();
    let current: Vec<(String, String)> = languages
        .all()
        .iter()
        .filter(|l| l.analyzable())
        .map(|l| (l.name().to_string(), language_fp(l)))
        .collect();
    svc.symbol_store.restate_languages(current).await?;
    let mut parsed = 0;
    for stream in svc.stream_store.list().await? {
        if stream.archived_at.is_some() {
            continue;
        }
        parsed += fill_stream(svc, stream.id, &languages).await?;
    }
    svc.symbol_store.prune(None).await?;
    Ok(parsed)
}

/// Parse every file `stream`'s current tree names that has no version
/// stored. Returns how many were parsed.
async fn fill_stream(
    svc: &Services,
    stream: StreamId,
    languages: &oxplow_code_metrics::Languages,
) -> Result<usize, DomainError> {
    let wanted: Vec<Wanted> = svc
        .symbol_store
        .unparsed_files(stream.value())
        .await?
        .into_iter()
        .filter(|f| languages.for_path(&f.path).is_some())
        .map(|f| Wanted {
            storage: SnapshotStorage::from_db_str(&f.storage),
            path: f.path,
            hash: f.content_hash,
            address: f.address,
        })
        .collect();
    if wanted.is_empty() {
        return Ok(0);
    }
    let (versions, _) = parse_unknown(svc, stream, languages, wanted).await?;
    let parsed = versions.len();
    svc.symbol_store.record_versions(versions).await?;
    Ok(parsed)
}

/// What parsing `text` (the version of `path` whose bytes hash to `hash`)
/// gives: its definitions, and its relations with what each may name.
fn file_version(
    path: &str,
    hash: String,
    text: &str,
    language: &oxplow_code_metrics::Language,
) -> FileVersion {
    let defs = oxplow_code_metrics::extract_with_language(text, language);
    // The definition a line is inside: the innermost (latest-starting) one
    // whose lines hold it.
    let inside = |line: u32| {
        defs.iter()
            .filter(|d| d.start_line <= line && line <= d.end_line)
            .max_by_key(|d| d.start_line)
            .map(|d| d.id.clone())
    };
    let resolve = language.spec().import_resolve;
    let relations = oxplow_code_deps::extract_with_language(path, text, language)
        .into_iter()
        .map(|e| {
            // What files it may name, when the pack says how its imports
            // resolve; none: it stays `unresolved`.
            let found = resolve.map(|r| oxplow_code_deps::resolve::candidates(r, path, &e.module));
            (e, found)
        })
        .map(|(e, found)| RelationRow {
            kind: "import".into(),
            from_symbol: inside(e.start_line),
            target_name: e.module,
            line: e.start_line.into(),
            end_line: e.end_line.into(),
            certainty: match &found {
                Some(c) if c.is_external() => "external".into(),
                _ => "unresolved".into(),
            },
            raw: Some(e.raw),
            candidate_name: None,
            candidate_suffix: found.as_ref().and_then(|c| c.suffix.clone()),
            candidates: found.map(|c| c.exact).unwrap_or_default(),
        })
        .collect();
    // Implements and extends, as the pack's query captures them: from the
    // type (its name without generics), to the target found by name when
    // read (`candidate_name`, its last path segment).
    let bare = |t: &str| t.split('<').next().unwrap_or(t).trim().to_string();
    let mut relations: Vec<RelationRow> = relations;
    relations.extend(
        oxplow_code_metrics::extract_relations_with_language(text, language)
            .into_iter()
            .map(|r| {
                let target = bare(&r.target);
                let name = target
                    .rsplit(['.', ':'])
                    .next()
                    .unwrap_or(&target)
                    .to_string();
                RelationRow {
                    kind: r.kind,
                    from_symbol: Some(bare(&r.source)),
                    target_name: r.target,
                    line: r.line.into(),
                    end_line: r.end_line.into(),
                    certainty: "unresolved".into(),
                    raw: None,
                    candidates: Vec::new(),
                    candidate_suffix: None,
                    candidate_name: Some(name),
                }
            }),
    );
    let rows = defs
        .into_iter()
        .map(|d| SymbolRow {
            container: (!d.container.is_empty()).then(|| d.container.join("::")),
            kind: d.kind.as_str().into(),
            id: d.id,
            name: d.name,
            signature: d.signature,
            line: d.name_line.into(),
            col: d.name_col.into(),
            start_line: d.start_line.into(),
            start_col: d.start_col.into(),
            end_line: d.end_line.into(),
            end_col: d.end_col.into(),
        })
        .collect();
    FileVersion {
        path: path.into(),
        content_hash: hash,
        language: language.name().into(),
        language_fp: language_fp(language),
        rows,
        relations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxplow_domain::events::schema::{SnapshotTaken, SnapshotTakenV3};

    /// Services over a repo, with the collector registered.
    async fn fixture() -> (Arc<Services>, tempfile::TempDir, StreamId) {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        crate::test_fixtures::enable_language_packs(dir.path());
        let svc = Services::in_memory(dir.path()).await.unwrap();
        let stream = svc.streams.ensure_primary().await.unwrap();
        register(&svc);
        (svc, dir, stream.id)
    }

    /// A snapshot capturing `files` (`None` content: deleted), announced as
    /// `snapshot.taken` and handled.
    async fn snapshot(svc: &Services, stream: StreamId, files: &[(&str, Option<&str>)]) -> i64 {
        let snap = record(svc, stream, files).await;
        announce(svc, stream, snap, files.len()).await;
        snap
    }

    /// A snapshot capturing `files`, not announced.
    async fn record(svc: &Services, stream: StreamId, files: &[(&str, Option<&str>)]) -> i64 {
        use oxplow_domain::Timestamp;
        let snap = svc.snapshot_store.create_snapshot(stream).await.unwrap();
        for (path, content) in files {
            let (blob_hash, size, storage) = match content {
                Some(text) => (
                    Some(svc.blobs.write(text.as_bytes()).unwrap()),
                    text.len() as i64,
                    SnapshotStorage::Oxplow,
                ),
                None => (None, 0, SnapshotStorage::Deleted),
            };
            svc.snapshot_store
                .capture(oxplow_db::FileSnapshot {
                    id: 0,
                    stream_id: stream,
                    path: path.to_string(),
                    blob_hash,
                    size_bytes: size,
                    captured_at: Timestamp::from_unix_ms(0),
                    storage,
                    snapshot_id: Some(snap),
                    mtime_ms: Some(0),
                    content_hash: None,
                })
                .await
                .unwrap();
        }
        snap
    }

    /// `snapshot.taken` for `snap`, handled.
    async fn announce(svc: &Services, stream: StreamId, snap: i64, file_count: usize) {
        svc.event_log_store
            .append(oxplow_domain::Envelope::typed::<SnapshotTaken>(
                "system:test",
                &SnapshotTakenV3 {
                    stream: stream.to_string(),
                    snapshot: snap,
                    parent: None,
                    trigger: oxplow_domain::snapshot::SnapshotTrigger::TurnEnd,
                    unchanged: false,
                    file_count: file_count as u32,
                    elapsed_ms: 1,
                    budget_ms: None,
                    over_budget: false,
                },
            ))
            .await
            .unwrap();
        svc.event_pump.run_once().await.unwrap();
    }

    /// A worktree stream beside the primary, at `dir`.
    async fn worktree_stream(svc: &Services, id: i64, dir: &std::path::Path) -> StreamId {
        let path = dir.to_string_lossy().to_string();
        svc.db
            .transaction(move |tx| {
                tx.execute(
                    "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source,
                                          worktree_path, created_at, updated_at)
                     VALUES (?1, 'worktree', 'w', 'w', 'refs/heads/w', 'main', ?2, 'now', 'now')",
                    rusqlite::params![id, path],
                )
                .map(|_| ())
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        StreamId::new(id)
    }

    async fn rows(svc: &Services, sql_text: &'static str) -> serde_json::Value {
        let r = crate::sql_gateway::SqlGateway::new(svc.db.clone())
            .query_sql(sql_text, vec![], None)
            .await
            .unwrap();
        serde_json::to_value(r.rows).unwrap()
    }

    const WIDGET: &str = "class Widget:\n    def spin(self): pass\n";

    /// A snapshot's changed files get their `v_symbol` rows from
    /// tree-sitter — no language server running — under rev-less refs; a
    /// later snapshot restates what changed and a deleted file drops out.
    #[tokio::test]
    async fn a_snapshots_files_get_their_symbols_without_a_language_server() {
        let (svc, _dir, stream) = fixture().await;
        let snap = snapshot(
            &svc,
            stream,
            &[
                ("a.py", Some(WIDGET)),
                ("Lib/b.py", Some(WIDGET)),
                ("README.md", Some("# hi")),
            ],
        )
        .await;
        assert_eq!(
            rows(
                &svc,
                "SELECT uri, kind, container, snapshot_id FROM v_symbol ORDER BY uri"
            )
            .await,
            serde_json::json!([
                [
                    "oxplow:oxplow/symbol?path=Lib/b.py&symbol=Widget",
                    "class",
                    null,
                    snap
                ],
                [
                    "oxplow:oxplow/symbol?path=Lib/b.py&symbol=Widget::spin",
                    "method",
                    "Widget",
                    snap
                ],
                [
                    "oxplow:oxplow/symbol?path=a.py&symbol=Widget",
                    "class",
                    null,
                    snap
                ],
                [
                    "oxplow:oxplow/symbol?path=a.py&symbol=Widget::spin",
                    "method",
                    "Widget",
                    snap
                ],
            ])
        );
        assert_eq!(
            rows(
                &svc,
                "SELECT files_collected, files_failed FROM v_symbol_capture"
            )
            .await,
            serde_json::json!([[2, 0]])
        );

        let later = snapshot(
            &svc,
            stream,
            &[("Lib/b.py", Some("def go(): pass\n")), ("a.py", None)],
        )
        .await;
        assert_eq!(
            rows(&svc, "SELECT uri, snapshot_id FROM v_symbol ORDER BY uri").await,
            serde_json::json!([["oxplow:oxplow/symbol?path=Lib/b.py&symbol=go", later]])
        );
    }

    /// An empty index is filled from each stream's current tree; a filled
    /// one is left alone.
    #[tokio::test]
    async fn backfill_fills_an_empty_index_from_the_latest_snapshot() {
        let (svc, _dir, stream) = fixture().await;
        let snap = snapshot(&svc, stream, &[("a.py", Some(WIDGET))]).await;
        svc.db
            .transaction(|tx| {
                tx.execute_batch(
                    "DELETE FROM code_def; DELETE FROM code_ref; DELETE FROM code_file;",
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(backfill(&svc).await.unwrap(), 1);
        assert_eq!(
            rows(&svc, "SELECT uri, snapshot_id FROM v_symbol ORDER BY uri").await,
            serde_json::json!([
                ["oxplow:oxplow/symbol?path=a.py&symbol=Widget", snap],
                ["oxplow:oxplow/symbol?path=a.py&symbol=Widget::spin", snap]
            ])
        );
        assert_eq!(backfill(&svc).await.unwrap(), 0);
    }

    /// The index follows the language set: with Python's pack off its
    /// symbols go (and a deleted file's rows go whatever its language); on
    /// again, they are restated from the latest snapshot.
    #[tokio::test]
    async fn the_index_follows_the_language_set() {
        let (svc, _dir, stream) = fixture().await;
        let snap = snapshot(&svc, stream, &[("a.py", Some(WIDGET))]).await;
        backfill(&svc).await.unwrap();
        let all = svc.languages.current();
        let symbols = || async { rows(&svc, "SELECT uri FROM v_symbol ORDER BY uri").await };
        assert_eq!(symbols().await.as_array().unwrap().len(), 2);
        let without_python = oxplow_code_metrics::Languages::build(
            &all.sources()
                .iter()
                .filter(|s| s.decl.id != "python")
                .cloned()
                .collect::<Vec<_>>(),
        )
        .0;
        svc.languages.swap(without_python);
        backfill(&svc).await.unwrap();
        assert_eq!(symbols().await, serde_json::json!([]));
        svc.languages.swap((*all).clone());
        assert_eq!(backfill(&svc).await.unwrap(), 1);
        assert_eq!(
            rows(&svc, "SELECT uri, snapshot_id FROM v_symbol ORDER BY uri").await,
            serde_json::json!([
                ["oxplow:oxplow/symbol?path=a.py&symbol=Widget", snap],
                ["oxplow:oxplow/symbol?path=a.py&symbol=Widget::spin", snap]
            ])
        );
        assert_eq!(backfill(&svc).await.unwrap(), 0);
    }

    /// A version parsed with another fingerprint (a pass that reads less, a
    /// pack since edited) is restated once: its imports are stored, and the
    /// next backfill has nothing to do.
    #[tokio::test]
    async fn a_version_with_another_fingerprint_is_restated_once() {
        let (svc, _dir, stream) = fixture().await;
        snapshot(
            &svc,
            stream,
            &[(
                "a.py",
                Some("import os\nfrom pkg import mod\n\nclass Widget:\n    pass\n"),
            )],
        )
        .await;
        let db = svc.db.clone();
        db.transaction(|tx| {
            tx.execute_batch(
                "DELETE FROM code_ref; UPDATE code_file SET language_fp = 'before-relations';",
            )
            .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap();
        assert_eq!(backfill(&svc).await.unwrap(), 1);
        assert_eq!(
            rows(&svc, "SELECT target_name, certainty FROM v_code_relation WHERE path = 'a.py' ORDER BY line").await,
            serde_json::json!([["os", "unresolved"], ["pkg", "unresolved"]])
        );
        assert_eq!(backfill(&svc).await.unwrap(), 0);
    }

    /// A backfill that fails stores nothing for the files it was parsing,
    /// so the next run parses them again.
    #[tokio::test]
    async fn a_failed_backfill_is_done_again() {
        let (svc, _dir, stream) = fixture().await;
        snapshot(&svc, stream, &[("a.py", Some(WIDGET))]).await;
        let sql = |sql: &'static str| {
            let db = svc.db.clone();
            async move {
                db.transaction(move |tx| tx.execute_batch(sql).map_err(oxplow_db::map_sql_err))
                    .await
                    .unwrap()
            }
        };
        sql("DELETE FROM code_def; DELETE FROM code_ref; DELETE FROM code_file;").await;
        sql("CREATE TRIGGER refuse_versions BEFORE INSERT ON code_file BEGIN SELECT RAISE(ABORT, 'refused'); END;")
            .await;
        assert!(backfill(&svc).await.is_err());
        sql("DROP TRIGGER refuse_versions;").await;
        assert_eq!(backfill(&svc).await.unwrap(), 1, "it parses again");
        assert_eq!(backfill(&svc).await.unwrap(), 0);
    }

    /// A stream whose files another stream already has parses none of them:
    /// it reads the versions the other stream's collection stored. Its own
    /// edit is parsed, and the old version stays while the first stream
    /// still has it.
    #[tokio::test]
    async fn a_stream_with_the_same_files_parses_nothing() {
        let (svc, dir, primary) = fixture().await;
        snapshot(
            &svc,
            primary,
            &[("a.py", Some(WIDGET)), ("b.py", Some(WIDGET))],
        )
        .await;
        let other = worktree_stream(&svc, 2, dir.path()).await;
        let snap = record(
            &svc,
            other,
            &[("a.py", Some(WIDGET)), ("b.py", Some(WIDGET))],
        )
        .await;
        assert_eq!(collect(&svc, other, snap).await.unwrap(), 0);
        assert_eq!(
            rows(
                &svc,
                "SELECT stream_id, count(*) FROM v_symbol GROUP BY stream_id ORDER BY 1"
            )
            .await,
            serde_json::json!([[1, 4], [2, 4]])
        );
        let edit = record(&svc, other, &[("a.py", Some("def go(): pass\n"))]).await;
        assert_eq!(collect(&svc, other, edit).await.unwrap(), 1);
        assert_eq!(
            rows(
                &svc,
                "SELECT stream_id, uri FROM v_symbol WHERE path = 'a.py' ORDER BY 1, 2"
            )
            .await,
            serde_json::json!([
                [1, "oxplow:oxplow/symbol?path=a.py&symbol=Widget"],
                [1, "oxplow:oxplow/symbol?path=a.py&symbol=Widget::spin"],
                [2, "oxplow:oxplow/symbol?path=a.py&symbol=go"]
            ])
        );
        let versions: i64 = svc
            .db
            .read(|tx| {
                tx.query_row("SELECT count(*) FROM code_file", [], |r| r.get(0))
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(versions, 3, "a.py's first version stays: stream 1 has it");
    }

    /// Archiving a stream drops the versions only it had; one another
    /// stream still has stays.
    #[tokio::test]
    async fn an_archived_streams_own_versions_go() {
        let (svc, dir, primary) = fixture().await;
        snapshot(&svc, primary, &[("a.py", Some(WIDGET))]).await;
        let other = worktree_stream(&svc, 2, dir.path()).await;
        snapshot(
            &svc,
            other,
            &[("a.py", Some(WIDGET)), ("b.py", Some("def go(): pass\n"))],
        )
        .await;
        let versions = || async {
            svc.db
                .read(|tx| {
                    tx.query_row("SELECT group_concat(path, ',') FROM (SELECT path FROM code_file ORDER BY path)", [], |r| r.get::<_, String>(0))
                        .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
        };
        assert_eq!(versions().await, "a.py,b.py");
        svc.stream_store.archive(&other).await.unwrap();
        svc.event_log_store
            .append(oxplow_domain::Envelope::typed::<
                oxplow_domain::events::schema::StreamArchived,
            >(
                "system:test",
                &oxplow_domain::events::schema::StreamArchivedV1 {
                    stream: other.to_string(),
                    threads: vec![],
                },
            ))
            .await
            .unwrap();
        svc.event_pump.run_once().await.unwrap();
        assert_eq!(versions().await, "a.py");
    }

    /// A worktree's base, recorded into its first snapshot, is parsed when
    /// `snapshot.base_recorded` says so: the stream's index covers the
    /// files it never changed, without waiting for a boot.
    #[tokio::test]
    async fn a_streams_base_is_parsed_when_recorded() {
        let (svc, dir, _primary) = fixture().await;
        let other = worktree_stream(&svc, 2, dir.path()).await;
        snapshot(&svc, other, &[("a.py", Some(WIDGET))]).await;
        let blob = svc.blobs.write(b"def base(): pass\n").unwrap();
        let based = svc
            .snapshot_store
            .record_base(
                other,
                vec![oxplow_db::FileSnapshot {
                    id: 0,
                    stream_id: other,
                    path: "b.py".into(),
                    blob_hash: Some(blob),
                    size_bytes: 17,
                    captured_at: oxplow_domain::Timestamp::from_unix_ms(0),
                    storage: SnapshotStorage::Oxplow,
                    snapshot_id: None,
                    mtime_ms: Some(0),
                    content_hash: None,
                }],
            )
            .await
            .unwrap();
        assert_eq!(based.map(|(_, n)| n), Some(1));
        svc.event_pump.run_once().await.unwrap();
        assert_eq!(
            rows(
                &svc,
                "SELECT uri FROM v_symbol WHERE stream_id = 2 AND path = 'b.py'"
            )
            .await,
            serde_json::json!([["oxplow:oxplow/symbol?path=b.py&symbol=base"]])
        );
    }

    /// With "Track changes only" the file is read from the working tree,
    /// and only when its bytes are the ones the snapshot hashed: a file
    /// edited since is skipped (its next snapshot has it), so a version
    /// never holds another content's symbols.
    #[tokio::test]
    async fn a_worktree_read_that_no_longer_matches_is_skipped() {
        let (svc, dir, stream) = fixture().await;
        svc.snapshot_captures
            .set_content_policy(crate::snapshot_capture::ContentPolicy::HashesOnly);
        std::fs::write(dir.path().join("a.py"), "def other(): pass\n").unwrap();
        snapshot(&svc, stream, &[("a.py", Some(WIDGET))]).await;
        assert_eq!(
            rows(&svc, "SELECT count(*) FROM v_symbol").await,
            serde_json::json!([[0]])
        );
        assert_eq!(
            rows(
                &svc,
                "SELECT files_collected, files_failed FROM v_symbol_capture"
            )
            .await,
            serde_json::json!([[0, 1]])
        );
        std::fs::write(dir.path().join("a.py"), WIDGET).unwrap();
        snapshot(&svc, stream, &[("a.py", Some(WIDGET))]).await;
        assert_eq!(
            rows(&svc, "SELECT count(*) FROM v_symbol").await,
            serde_json::json!([[2]])
        );
    }

    /// One restate at a time: a second waits for the first, then reads the
    /// set as it stands.
    #[tokio::test]
    async fn backfills_run_one_at_a_time() {
        let (svc, _dir, stream) = fixture().await;
        snapshot(&svc, stream, &[("a.py", Some(WIDGET))]).await;
        let held = svc.symbol_backfill.lock().await;
        let svc2 = svc.clone();
        let waiting = tokio::spawn(async move { backfill(&svc2).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !waiting.is_finished(),
            "it waits while another restate runs"
        );
        drop(held);
        waiting.await.unwrap().unwrap();
    }
}
