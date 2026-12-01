//! The symbol collector (`.context/language-support.md` "Symbols"): the
//! `symbols.collect` pump consumer on `snapshot.taken` (registered after
//! `search.index`). For each file a snapshot changed in a supported
//! language, it reads the file as the snapshot captured it, extracts its
//! definitions with oxplow's own tree-sitter queries
//! (`oxplow_code_metrics::extract`) and restates the file in `symbol`
//! (`v_symbol`); a deleted file drops out. No language server is involved.
//! A snapshot that kept no contents ("Track changes only") is read from the
//! working tree instead. Each snapshot's coverage is a `symbol_capture` row
//! (`v_symbol_capture`). At boot, an empty index is filled from each
//! stream's latest snapshot ([`backfill`]).

use std::path::PathBuf;
use std::sync::{Arc, Weak};

use oxplow_db::{FileSymbols, RelationRow, SnapshotStorage, SymbolCapture, SymbolRow};
use oxplow_domain::stores::StreamStore;
use oxplow_domain::vcs::Revision;
use oxplow_domain::{DomainError, StoredEvent, StreamId};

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
        event_type == "snapshot.taken"
    }

    async fn handle(&self, event: &StoredEvent) -> Result<(), DomainError> {
        let Some(svc) = self.services.upgrade() else {
            return Err(DomainError::Busy("services are shutting down".into()));
        };
        let payload = &event.envelope.payload;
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
        collect(&svc, stream, snapshot).await
    }
}

/// Collect `snapshot`'s changed files' symbols for `stream`.
pub async fn collect(svc: &Services, stream: StreamId, snapshot: i64) -> Result<(), DomainError> {
    let mut changed = svc.snapshot_store.list_files_for_snapshot(snapshot).await?;
    changed.sort_by(|a, b| a.path.cmp(&b.path));
    let keeps_contents = svc.snapshot_captures.no_contents_reason().is_none();
    let files_api = svc.snapshot_files();
    let mut files = Vec::new();
    let mut capture = SymbolCapture::default();
    let languages = svc.languages.current();
    for file in changed {
        // A deleted file drops out whatever its language: one whose pack is
        // off now still has the rows it was indexed with.
        if file.storage == SnapshotStorage::Deleted {
            files.push(FileSymbols {
                language: languages
                    .for_path(&file.path)
                    .map(|l| l.name().to_string())
                    .unwrap_or_default(),
                path: file.path,
                rows: None,
                relations: Vec::new(),
            });
            continue;
        }
        let Some(language) = languages.for_path(&file.path) else {
            continue;
        };
        let bytes = if keeps_contents {
            files_api
                .read_file_at_snapshot(snapshot, &file.path)
                .await
                .ok()
                .flatten()
        } else {
            svc.workspace_files
                .read(Some(&stream.to_string()), file.path.clone())
                .await
                .ok()
                .map(|f| f.content.into_bytes())
        };
        match bytes.and_then(|b| String::from_utf8(b).ok()) {
            Some(text) => {
                capture.files_collected += 1;
                files.push(file_symbols(&file.path, &text, language));
            }
            None => capture.files_failed += 1,
        }
    }
    if files.is_empty() && capture == SymbolCapture::default() {
        return Ok(());
    }
    svc.symbol_store
        .record(stream.value(), snapshot, files, capture)
        .await?;
    resolve_relations(svc, stream).await
}

/// Resolve `stream`'s relations against what it holds now: an import to the
/// first of its candidate files the stream has (any file, not only one with
/// definitions), else a file ending as its suffix says (another crate's
/// `/<name>/src/lib.rs`); an implements or extends relation to the stream's
/// trait or interface (extends: class, interface or trait) of its name in
/// the same language (`name` for one, `ambiguous` for several, `external`
/// for none). Run after each snapshot's
/// collection and after a backfill, so a target added or removed since a
/// file was read is right; only the relations whose result changed are
/// written.
pub async fn resolve_relations(svc: &Services, stream: StreamId) -> Result<(), DomainError> {
    let rows = svc.symbol_store.relation_targets(stream.value()).await?;
    if rows.is_empty() {
        return Ok(());
    }
    let files: std::collections::HashSet<String> = svc
        .snapshot_store
        .latest_stat_per_path(stream)
        .await?
        .into_iter()
        .filter(|(_, s)| s.storage != SnapshotStorage::Deleted)
        .map(|(p, _)| p)
        .collect();
    // Each crate root by the path ending a suffix names (`/name/src/lib.rs`),
    // the first by path when two folders share a name.
    let mut sorted: Vec<&String> = files.iter().collect();
    sorted.sort();
    let mut roots: std::collections::HashMap<String, String> = Default::default();
    for p in sorted {
        if let Some(dir) = p.strip_suffix("/src/lib.rs") {
            let name = dir.rsplit('/').next().unwrap_or(dir);
            roots
                .entry(format!("/{name}/src/lib.rs"))
                .or_insert_with(|| p.clone());
        }
    }
    // Traits, interfaces and classes by (language, name), by path.
    type Named = std::collections::HashMap<(String, String), Vec<(String, String, String)>>;
    let mut types: Named = Default::default();
    for (name, kind, language, path, uri) in svc.symbol_store.type_names(stream.value()).await? {
        types
            .entry((language, name))
            .or_default()
            .push((kind, path, uri));
    }
    // The stream's worktree, for a candidate the snapshot log doesn't keep;
    // each path looked at once a pass.
    let root = crate::change_analysis::stream_root(&svc.worktrees, stream.value()).await;
    let mut seen: std::collections::HashMap<String, bool> = Default::default();
    let mut on_disk = |path: &String| {
        *seen
            .entry(path.clone())
            .or_insert_with(|| root.join(path).is_file())
    };
    let mut changed = Vec::new();
    for r in rows {
        let found: (Option<String>, Option<String>, &str) = if r.kind == "import" {
            match r
                .candidates
                .iter()
                .find(|c| files.contains(*c))
                .cloned()
                // A file the snapshot log doesn't keep (generated, ignored)
                // that the worktree has.
                .or_else(|| r.candidates.iter().find(|c| on_disk(c)).cloned())
                .or_else(|| {
                    r.candidate_suffix
                        .as_ref()
                        .and_then(|s| roots.get(s).cloned())
                }) {
                Some(path) => (Some(path), None, "exact"),
                // Nothing to look for: what collection decided stands
                // (`external` by the pack's rule, `unresolved` with no rule).
                None if r.candidates.is_empty() && r.candidate_suffix.is_none() => {
                    (None, None, r.certainty.as_str())
                }
                // A name another crate could have: no local module and no
                // workspace crate folder of it, so a dependency outside.
                None if r.candidate_suffix.is_some() => (None, None, "external"),
                None => (None, None, "unresolved"),
            }
        } else {
            // A trait or an interface is implemented; a class, an interface
            // or a trait is extended; in the relation's own language.
            let kinds: &[&str] = if r.kind == "implements" {
                &["trait", "interface"]
            } else {
                &["class", "interface", "trait"]
            };
            let found: Vec<&(String, String, String)> = r
                .candidate_name
                .as_ref()
                .and_then(|n| types.get(&(r.language.clone(), n.clone())))
                .map(|all| {
                    all.iter()
                        .filter(|(k, _, _)| kinds.contains(&k.as_str()))
                        .collect()
                })
                .unwrap_or_default();
            match found.first() {
                None => (None, None, "external"),
                Some((_, path, uri)) => (
                    Some(path.clone()),
                    Some(uri.clone()),
                    if found.len() == 1 {
                        "name"
                    } else {
                        "ambiguous"
                    },
                ),
            }
        };
        if (found.0.as_ref(), found.1.as_ref(), found.2)
            != (
                r.target_path.as_ref(),
                r.target_symbol.as_ref(),
                r.certainty.as_str(),
            )
        {
            changed.push((r.id, found.0, found.1, found.2.to_string()));
        }
    }
    svc.symbol_store.set_relation_targets(changed).await
}

/// What the index was filled with: the language set, and what one pass
/// reads from a file (its version), so a pass that reads more — relations
/// beside definitions — restates every file once.
const INDEX_READS: &str = "definitions+imports+implements+resolved-when-collected+module-items";

fn index_fingerprint(languages: &oxplow_code_metrics::Languages) -> String {
    format!("{:016x}:{INDEX_READS}", languages.fingerprint())
}

/// Bring the index in line with the language set: when the index is empty
/// (a new database, one a migration cleared) or was filled with another set
/// (a pack turned on or off, a language edited, possibly while oxplow was
/// off), drop the symbols of languages no longer in it and restate every
/// file of a parseable language from each live stream's latest snapshot.
/// Boot runs it, and so does each activation that changes the set.
pub async fn backfill(svc: &Services) -> Result<usize, DomainError> {
    // One at a time; the set is read after the wait, so a restate that queued
    // behind another starts from the set as it stands then.
    let _one_at_a_time = svc.symbol_backfill.lock().await;
    let languages = svc.languages.current();
    let fingerprint = index_fingerprint(&languages);
    let empty = svc.symbol_store.is_empty().await?;
    let indexed = svc.symbol_store.indexed_languages().await?;
    if !empty && indexed.as_deref() == Some(fingerprint.as_str()) {
        return Ok(0);
    }
    let ids: Vec<String> = languages
        .all()
        .iter()
        .filter(|l| l.analyzable())
        .map(|l| l.name().to_string())
        .collect();
    svc.symbol_store.restate_languages(ids).await?;
    let keeps_contents = svc.snapshot_captures.no_contents_reason().is_none();
    let project_dir = svc.snapshot_files().project_dir;
    let mut filled = 0;
    for stream in svc.stream_store.list().await? {
        if stream.archived_at.is_some() {
            continue;
        }
        let Some(snapshot) = svc
            .snapshot_store
            .latest_snapshot_id_for_stream(stream.id)
            .await?
        else {
            continue;
        };
        let ws = match stream.worktree_path.as_str() {
            "" => project_dir.clone(),
            p => PathBuf::from(p),
        };
        let rev = if keeps_contents {
            Revision::Snapshot(snapshot)
        } else {
            Revision::Working
        };
        let supported = |p: &str| languages.for_path(p).is_some();
        let corpus = svc.trees.corpus(&ws, &rev, supported).await?;
        // Parsing is CPU work over every file: off the async threads.
        let parse_with = languages.clone();
        let files: Vec<FileSymbols> = tokio::task::spawn_blocking(move || {
            corpus
                .iter()
                .filter_map(|(path, text)| {
                    let language = parse_with.for_path(path)?;
                    Some(file_symbols(path, text, language))
                })
                .collect()
        })
        .await
        .map_err(|e| DomainError::Invalid(format!("the symbol parse stopped: {e}")))?;
        let capture = SymbolCapture {
            files_collected: files.len() as i64,
            files_failed: 0,
        };
        // A snapshot newer than this one may have landed while it read: its
        // own collection restated only the files it changed, so this stream's
        // other files get their symbols from here. `record` keeps a newer
        // snapshot's rows for a file it did restate.
        filled += files.len();
        svc.symbol_store
            .record(stream.id.value(), snapshot, files, capture)
            .await?;
        resolve_relations(svc, stream.id).await?;
    }
    // Every stream is restated: now the index is current for this set.
    svc.symbol_store.mark_languages_indexed(fingerprint).await?;
    Ok(filled)
}

fn file_symbols(path: &str, text: &str, language: &oxplow_code_metrics::Language) -> FileSymbols {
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
            target_path: None,
            target_symbol: None,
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
    // the relations are resolved (`candidate_name`, its last path segment).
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
                    target_path: None,
                    target_symbol: None,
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
    FileSymbols {
        path: path.into(),
        language: language.name().into(),
        rows: Some(rows),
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
        svc.event_log_store
            .append(oxplow_domain::Envelope::typed::<SnapshotTaken>(
                "system:test",
                &SnapshotTakenV3 {
                    stream: stream.to_string(),
                    snapshot: snap,
                    parent: None,
                    trigger: oxplow_domain::snapshot::SnapshotTrigger::TurnEnd,
                    unchanged: false,
                    file_count: files.len() as u32,
                    elapsed_ms: 1,
                    budget_ms: None,
                    over_budget: false,
                },
            ))
            .await
            .unwrap();
        svc.event_pump.run_once().await.unwrap();
        snap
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

    /// An empty index is filled from each stream's latest snapshot; a
    /// filled one is left alone.
    #[tokio::test]
    async fn backfill_fills_an_empty_index_from_the_latest_snapshot() {
        let (svc, _dir, stream) = fixture().await;
        let snap = snapshot(&svc, stream, &[("a.py", Some(WIDGET))]).await;
        svc.db
            .transaction(|tx| {
                tx.execute("DELETE FROM symbol", [])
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

    /// An index filled before relations were read (another fingerprint) is
    /// restated once: its files' imports are stored, and the next backfill
    /// has nothing to do.
    #[tokio::test]
    async fn an_index_without_relations_is_restated_once() {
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
                "DELETE FROM code_relation; UPDATE symbol_index_state SET languages = 'before-relations';",
            )
            .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap();
        assert!(backfill(&svc).await.unwrap() > 0);
        assert_eq!(
            rows(&svc, "SELECT target_name, certainty FROM v_code_relation WHERE path = 'a.py' ORDER BY line").await,
            serde_json::json!([["os", "unresolved"], ["pkg", "unresolved"]])
        );
        assert_eq!(backfill(&svc).await.unwrap(), 0);
    }

    /// The set is written as the index's only once every stream is restated:
    /// a restate that fails (or is cut short by a quit) leaves the index not
    /// current, and the next run restates again.
    #[tokio::test]
    async fn a_failed_backfill_leaves_the_index_not_current() {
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
        sql("DELETE FROM symbol; DELETE FROM symbol_index_state;").await;
        sql("CREATE TRIGGER refuse_symbols BEFORE INSERT ON symbol BEGIN SELECT RAISE(ABORT, 'refused'); END;")
            .await;
        assert!(backfill(&svc).await.is_err());
        let fingerprint = index_fingerprint(&svc.languages.current());
        assert_ne!(
            svc.symbol_store
                .indexed_languages()
                .await
                .unwrap()
                .as_deref(),
            Some(fingerprint.as_str()),
            "a failed restate isn't recorded as done"
        );
        sql("DROP TRIGGER refuse_symbols;").await;
        assert_eq!(backfill(&svc).await.unwrap(), 1, "it restates again");
        assert_eq!(
            svc.symbol_store
                .indexed_languages()
                .await
                .unwrap()
                .as_deref(),
            Some(fingerprint.as_str())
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
