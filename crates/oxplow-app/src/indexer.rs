//! Site-wide search: the file kind.
//!
//! The unified `search_store` holds every kind. Tasks, knowledge pages,
//! pages, commands and the rest are search kinds whose rows come from a
//! dataset (`v_search_<kind>`), restated as assets by `kind_search`. A
//! file's text comes from snapshot blobs, outside the tables, so it is
//! ingestion: on each `snapshot.taken` (the `search.index` pump consumer —
//! durable, redelivered after a crash), when HEAD's files of a worktree
//! with no snapshot change, and once per stream at boot, the
//! stream's files are **restated to its snapshot tree** — every file the
//! tree has, named by its file name, titled by its path, with its contents
//! as the body when they can be read. Each entry is versioned by its blob,
//! so only the files that changed are read and written; a file the tree no
//! longer has leaves the index.

use std::collections::BTreeMap;
use std::sync::Arc;

use oxplow_db::search_store::{self, EntryKey, EntryText, Restated};
use oxplow_domain::uri::build::file_uri;
use oxplow_domain::uri::resources::FILE;
use oxplow_domain::StreamId;

use crate::Services;

/// The pump consumer's name.
pub const SEARCH_INDEX: &str = "search.index";

/// Register the `search.index` consumer on `svc`'s pump (boot, before it
/// spawns).
pub fn register(svc: &Arc<Services>) {
    svc.event_pump.register_async(Arc::new(SearchIndexConsumer {
        services: Arc::downgrade(svc),
    }));
}

/// Restate every stream's files to its latest snapshot (boot): the index
/// heals whatever a missed delivery or an older index left.
pub async fn reconcile_all(svc: &Arc<Services>) {
    let Ok(streams) = svc.streams.list_streams().await else {
        return;
    };
    let indexer = Indexer::new(svc.clone());
    for stream in streams.iter().filter(|s| s.archived_at.is_none()) {
        if let Ok(snapshot) = svc
            .snapshot_store
            .latest_snapshot_id_for_stream(stream.id)
            .await
        {
            indexer.reconcile_stream_files(&stream.id, snapshot).await;
        }
    }
}

/// Keeps each stream's files in the search index from the event log.
struct SearchIndexConsumer {
    services: std::sync::Weak<Services>,
}

#[async_trait::async_trait]
impl crate::event_pump::AsyncEventConsumer for SearchIndexConsumer {
    fn name(&self) -> &'static str {
        SEARCH_INDEX
    }

    fn handles(&self, event_type: &str) -> bool {
        matches!(event_type, "snapshot.taken" | "stream.head_tree_changed")
    }

    async fn handle(
        &self,
        event: &oxplow_domain::StoredEvent,
    ) -> Result<(), oxplow_domain::DomainError> {
        let Some(svc) = self.services.upgrade() else {
            return Err(oxplow_domain::DomainError::Busy(
                "services are shutting down".into(),
            ));
        };
        let payload = &event.envelope.payload;
        let stream = payload["stream"]
            .as_str()
            .and_then(|s| s.parse::<StreamId>().ok());
        // HEAD's files are all a worktree with no snapshot has. With one, the
        // take that follows a moved HEAD says what changed.
        if event.envelope.event_type == "stream.head_tree_changed" {
            let Some(stream) = stream else {
                return Ok(());
            };
            let latest = svc
                .snapshot_store
                .latest_snapshot_id_for_stream(stream)
                .await?;
            if latest.is_none() {
                Indexer::new(svc)
                    .reconcile_stream_files(&stream, None)
                    .await;
            }
            return Ok(());
        }
        let snapshot = payload["snapshot"].as_i64();
        let files = payload["file_count"].as_u64().unwrap_or(0);
        // A snapshot that changed no file has the tree already indexed.
        if let (Some(stream), Some(snapshot), true) = (stream, snapshot, files > 0) {
            Indexer::new(svc)
                .reconcile_stream_files(&stream, Some(snapshot))
                .await;
        }
        Ok(())
    }
}

/// Skip indexing file bodies larger than this (the FTS index stores its own
/// copy of the text; bound it so a few huge files can't bloat the DB).
const MAX_INDEX_FILE_BYTES: i64 = 512 * 1024;

/// Skip indexing a file whose longest line exceeds this — a single very
/// long line means minified/bundled output or a source map, which is
/// useless for search and bloats the index. Hand-written source rarely
/// exceeds a few hundred bytes per line.
const MAX_INDEX_LINE_BYTES: usize = 5_000;

/// How many files, and how much of their text, one write transaction
/// restates: a first index of a large tree, or a few large files, don't
/// hold the write lock for all of it.
const WRITE_CHUNK: usize = 500;
const WRITE_CHUNK_BYTES: i64 = 2 * 1024 * 1024;

/// Split `keys` into the chunks one write transaction each restates: at
/// most `max_files` files and `max_bytes` of text, in order. A file larger
/// than `max_bytes` is a chunk of its own.
fn write_chunks(
    keys: &[EntryKey],
    size: impl Fn(&EntryKey) -> i64,
    max_files: usize,
    max_bytes: i64,
) -> Vec<&[EntryKey]> {
    let mut chunks = Vec::new();
    let (mut start, mut bytes) = (0, 0);
    for (at, key) in keys.iter().enumerate() {
        let n = size(key);
        if at > start && (at - start == max_files || bytes + n > max_bytes) {
            chunks.push(&keys[start..at]);
            (start, bytes) = (at, 0);
        }
        bytes += n;
    }
    if start < keys.len() {
        chunks.push(&keys[start..]);
    }
    chunks
}

/// Length (bytes) of the longest `\n`-delimited line in `bytes`.
fn longest_line_bytes(bytes: &[u8]) -> usize {
    bytes
        .split(|&b| b == b'\n')
        .map(|line| line.len())
        .max()
        .unwrap_or(0)
}

/// One restate of a stream's files at a time: the boot pass and the
/// consumer may both reach the same stream.
static RECONCILING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone)]
pub struct Indexer {
    services: Arc<Services>,
}

impl Indexer {
    pub fn new(services: Arc<Services>) -> Self {
        Self { services }
    }

    /// Restate `stream_id`'s files to its tree at `snapshot_id`, or to its
    /// HEAD's with no snapshot (see the module). Failures are logged: the
    /// next snapshot restates again.
    pub async fn reconcile_stream_files(
        &self,
        stream_id: &StreamId,
        snapshot_id: Option<i64>,
    ) -> Restated {
        let _one = RECONCILING.lock().await;
        match self.reconcile(stream_id, snapshot_id).await {
            Ok(restated) => restated,
            Err(error) => {
                tracing::warn!(%error, stream = %stream_id, ?snapshot_id, "indexing the stream's files failed");
                Restated::default()
            }
        }
    }

    async fn reconcile(
        &self,
        stream_id: &StreamId,
        snapshot_id: Option<i64>,
    ) -> Result<Restated, oxplow_domain::DomainError> {
        let svc = &self.services;
        if !self.live(stream_id).await {
            return Ok(Restated::default());
        }
        // Every file the stream has: its working tree as the stream's
        // filter keeps it (what `v_file` lists).
        let stream = stream_id.to_string();
        let paths = svc
            .workspace_files
            .list_paths(Some(&stream), None)
            .await
            .map_err(|e| oxplow_domain::DomainError::Storage(e.to_string()))?;
        // The contents, where the snapshot tree has them. "Track changes
        // only" keeps none: then every file is found by name alone.
        let bodies = svc.snapshot_captures.no_contents_reason().is_none();
        let mut captured: BTreeMap<String, Body> = BTreeMap::new();
        match snapshot_id {
            _ if !bodies => {}
            Some(snapshot) => {
                for f in svc.snapshot_store.list_tree_files_at(snapshot).await? {
                    if let Some(address) = f.blob_hash.filter(|_| !f.storage.is_oversize()) {
                        captured.insert(
                            f.path,
                            Body {
                                storage: f.storage,
                                address,
                                size: f.size_bytes,
                            },
                        );
                    }
                }
            }
            None => {
                let head = svc.snapshot_store.head_tree(*stream_id).await?;
                for (path, address) in head.map(|(_, files)| files).unwrap_or_default() {
                    captured.insert(
                        path,
                        Body {
                            storage: oxplow_db::SnapshotStorage::Git,
                            address,
                            size: 0,
                        },
                    );
                }
            }
        }
        let mut versions: BTreeMap<EntryKey, String> = BTreeMap::new();
        let mut files: BTreeMap<EntryKey, (String, Option<Body>)> = BTreeMap::new();
        for p in paths.into_iter().filter(|p| !p.is_dir) {
            let key = (file_uri(&p.path), Some(stream.clone()));
            let snap = captured.remove(&p.path);
            let version = match &snap {
                Some(f) => format!("{}:{}", f.storage.as_db_str(), f.address),
                None => "name".to_string(),
            };
            versions.insert(key.clone(), version);
            files.insert(key, (p.path, snap));
        }
        let plan = {
            let (stream, versions) = (stream.clone(), versions.clone());
            svc.db
                .read(move |tx| search_store::plan_restate_tx(tx, FILE, Some(&stream), &versions))
                .await?
        };
        let keys: Vec<EntryKey> = plan.write.iter().map(|(key, ..)| key.clone()).collect();
        let chunks: Vec<&[EntryKey]> = if keys.is_empty() {
            if plan.remove.is_empty() {
                return Ok(Restated::default());
            }
            vec![&[]]
        } else {
            // The text indexed is the file's, up to the indexed cap.
            let size = |key: &EntryKey| {
                files
                    .get(key)
                    .and_then(|(_, snap)| snap.as_ref())
                    .map_or(0, |f| f.size.clamp(0, MAX_INDEX_FILE_BYTES))
            };
            write_chunks(&keys, size, WRITE_CHUNK, WRITE_CHUNK_BYTES)
        };
        let versions = std::sync::Arc::new(versions);
        let mut out = Restated::default();
        let last = chunks.len() - 1;
        for (at, chunk) in chunks.into_iter().enumerate() {
            // A stream archived meanwhile keeps none of its files.
            if !self.live(stream_id).await {
                return Ok(out);
            }
            let wanted: Vec<(EntryKey, String, Option<Body>)> = chunk
                .iter()
                .filter_map(|key| {
                    let (path, snap) = files.get(key)?;
                    Some((key.clone(), path.clone(), snap.clone()))
                })
                .collect();
            let content = svc.snapshot_content.clone();
            let texts: BTreeMap<EntryKey, EntryText> = tokio::task::spawn_blocking(move || {
                wanted
                    .into_iter()
                    .map(|(key, path, snap)| {
                        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
                        let body = snap.map(|f| body(&content, &f)).unwrap_or_default();
                        (key, EntryText::named(name, path, body))
                    })
                    .collect()
            })
            .await
            .map_err(|e| oxplow_domain::DomainError::Storage(format!("reading files: {e}")))?;
            // Planned again in the write: what is stored may have moved
            // since the read. This chunk writes the entries it read the
            // text of; the last one also removes the files gone.
            let (stream, versions) = (stream.clone(), versions.clone());
            let wrote = svc
                .db
                .transaction(move |tx| {
                    let mut plan =
                        search_store::plan_restate_tx(tx, FILE, Some(&stream), &versions)?;
                    plan.write.retain(|(key, ..)| texts.contains_key(key));
                    if at != last {
                        plan.remove.clear();
                    }
                    search_store::apply_restate_tx(tx, FILE, &plan, &texts)
                })
                .await?;
            out.added += wrote.added;
            out.changed += wrote.changed;
            out.removed += wrote.removed;
        }
        Ok(out)
    }

    /// Whether the stream is still there and not archived.
    async fn live(&self, stream_id: &StreamId) -> bool {
        matches!(
            self.services.streams.list_streams().await,
            Ok(streams) if streams.iter().any(|s| s.id == *stream_id && s.archived_at.is_none())
        )
    }
}

/// Where a file's contents are, and how large they are (0: not known).
#[derive(Clone)]
struct Body {
    storage: oxplow_db::SnapshotStorage,
    address: String,
    size: i64,
}

/// A file's contents as text, or nothing: a too-large body, binary content
/// or minified output has none worth indexing.
fn body(content: &crate::snapshot_content::SnapshotContent, f: &Body) -> String {
    if f.size > MAX_INDEX_FILE_BYTES {
        return String::new();
    }
    // Route through the read seam so VCS-backed rows resolve via the
    // object store (their address is an object id).
    let Ok(bytes) = content.read(f.storage, &f.address) else {
        return String::new();
    };
    // A HEAD file in a worktree's tree carries no size: its bytes say.
    if bytes.len() as i64 > MAX_INDEX_FILE_BYTES {
        return String::new();
    }
    // Binary: a NUL byte is the cheap, reliable heuristic.
    if bytes.contains(&0) || longest_line_bytes(&bytes) > MAX_INDEX_LINE_BYTES {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn services() -> (Arc<Services>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        git2::Repository::init(dir.path()).unwrap();
        let svc = Services::in_memory(dir.path())
            .await
            .expect("in-memory services");
        (svc, dir)
    }

    #[test]
    fn longest_line_bytes_flags_minified() {
        assert_eq!(longest_line_bytes(b"abc\nde\nfghij"), 5);
        assert_eq!(longest_line_bytes(b""), 0);
        // A minified/bundled blob (one giant line) trips the threshold...
        let minified = vec![b'x'; MAX_INDEX_LINE_BYTES + 1000];
        assert!(longest_line_bytes(&minified) > MAX_INDEX_LINE_BYTES);
        // ...but ordinary multi-line source does not.
        let normal = b"fn main() { println!(\"hi\"); }\n".repeat(200);
        assert!(longest_line_bytes(&normal) <= MAX_INDEX_LINE_BYTES);
    }

    /// Capture a `file_snapshot` row for `path` with optional content, under a
    /// fresh snapshot id. Returns the snapshot id so the caller can index it.
    async fn capture_file(
        svc: &Services,
        stream: &StreamId,
        path: &str,
        content: Option<&[u8]>,
    ) -> i64 {
        use oxplow_domain::Timestamp;
        // The file in the working tree too, as a capture finds it.
        let on_disk = svc.layout.project_dir.join(path);
        match content {
            Some(bytes) => {
                std::fs::create_dir_all(on_disk.parent().unwrap()).unwrap();
                std::fs::write(&on_disk, bytes).unwrap();
            }
            None => {
                let _ = std::fs::remove_file(&on_disk);
            }
        }
        let snap_id = svc.snapshot_store.create_snapshot(*stream).await.unwrap();
        let (blob_hash, size) = match content {
            Some(bytes) => (Some(svc.blobs.write(bytes).unwrap()), bytes.len() as i64),
            None => (None, 0),
        };
        svc.snapshot_store
            .capture(oxplow_db::FileSnapshot {
                id: 0,
                stream_id: *stream,
                path: path.into(),
                blob_hash,
                size_bytes: size,
                captured_at: Timestamp::from_unix_ms(0),
                storage: oxplow_db::SnapshotStorage::Oxplow,
                snapshot_id: Some(snap_id),
                mtime_ms: Some(0),
                content_hash: None,
            })
            .await
            .unwrap();
        snap_id
    }

    async fn search(svc: &Services, stream: &StreamId, q: &str) -> Vec<String> {
        svc.search_store
            .search(
                q,
                Some(&stream.to_string()),
                &oxplow_db::KindFilter::default(),
                10,
            )
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.uri)
            .collect()
    }

    /// One write indexes a bounded amount of text, not a number of files
    /// alone: 500 large files in one transaction held every other writer
    /// for seconds.
    #[test]
    fn a_chunk_holds_at_most_its_files_and_its_bytes() {
        let keys: Vec<EntryKey> = (0..7).map(|i| (format!("f{i}"), None)).collect();
        let sizes = [40, 40, 30, 100, 10, 10, 10];
        let size = |k: &EntryKey| sizes[k.0[1..].parse::<usize>().unwrap()];
        let chunks: Vec<Vec<&str>> = write_chunks(&keys, size, 3, 80)
            .into_iter()
            .map(|c| c.iter().map(|k| k.0.as_str()).collect())
            .collect();
        // 40+40 fills the budget; a file larger than it goes alone; three
        // files is the most one chunk takes.
        assert_eq!(
            chunks,
            vec![
                vec!["f0", "f1"],
                vec!["f2"],
                vec!["f3"],
                vec!["f4", "f5", "f6"]
            ]
        );
        assert!(write_chunks(&[], size, 3, 80).is_empty());
    }

    #[tokio::test]
    async fn indexes_and_removes_file_contents() {
        let (svc, _dir) = services().await;
        let stream = svc.streams.ensure_primary().await.unwrap();
        let indexer = Indexer::new(svc.clone());

        let snap = capture_file(&svc, &stream.id, "src/frob.rs", Some(b"fn frobnicate() {}")).await;
        indexer.reconcile_stream_files(&stream.id, Some(snap)).await;
        let hits = svc
            .search_store
            .search(
                "frobnicate",
                Some(&stream.id.to_string()),
                &oxplow_db::KindFilter::default(),
                10,
            )
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].resource, oxplow_domain::uri::resources::FILE);
        assert_eq!(hits[0].uri, "oxplow:oxplow/file?path=src/frob.rs");

        // A later capture with no blob = deletion → index row removed.
        let snap2 = capture_file(&svc, &stream.id, "src/frob.rs", None).await;
        indexer
            .reconcile_stream_files(&stream.id, Some(snap2))
            .await;
        assert!(search(&svc, &stream.id, "frobnicate").await.is_empty());
        assert!(search(&svc, &stream.id, "frob").await.is_empty());
    }

    /// The whole tree is indexed, not the snapshot's delta alone: a file
    /// captured earlier and unchanged since is found by its name.
    #[tokio::test]
    async fn every_file_of_the_tree_is_found_by_its_name() {
        let (svc, _dir) = services().await;
        let stream = svc.streams.ensure_primary().await.unwrap();
        capture_file(&svc, &stream.id, "src/MarkdownView.tsx", Some(b"export {}")).await;
        let snap = capture_file(&svc, &stream.id, "DEV.md", Some(b"run from source")).await;
        Indexer::new(svc.clone())
            .reconcile_stream_files(&stream.id, Some(snap))
            .await;
        assert_eq!(
            search(&svc, &stream.id, "view").await,
            vec!["oxplow:oxplow/file?path=src/MarkdownView.tsx"]
        );
        assert_eq!(
            search(&svc, &stream.id, "dev").await,
            vec!["oxplow:oxplow/file?path=DEV.md"]
        );
    }

    /// A worktree stream on a clean tree has no snapshot: its files are
    /// found, by name and by what HEAD has in them, once it is there.
    #[tokio::test]
    async fn a_new_worktrees_files_are_found() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let svc = Services::in_memory(dir.path()).await.unwrap();
        register(&svc);
        std::fs::write(dir.path().join("frob.rs"), "fn widget() {}").unwrap();
        crate::test_fixtures::commit_all(dir.path(), "base");
        crate::test_fixtures::add_worktree_stream(&svc, 9, dir.path()).await;
        let stream = StreamId::new(9);
        assert!(crate::stream_head::reconcile(&svc, stream).await.unwrap());
        svc.event_pump.run_once().await.unwrap();
        let found = vec!["oxplow:oxplow/file?path=frob.rs"];
        assert_eq!(search(&svc, &stream, "frob").await, found);
        assert_eq!(search(&svc, &stream, "widget").await, found);

        // So at boot, with nothing left to consume.
        svc.search_store.purge_stream_files("str9").await.unwrap();
        assert!(search(&svc, &stream, "frob").await.is_empty());
        reconcile_all(&svc).await;
        assert_eq!(search(&svc, &stream, "widget").await, found);
    }

    /// A file of the working tree no snapshot holds (a worktree stream's
    /// snapshots hold only what it touched) is found by its name.
    #[tokio::test]
    async fn a_file_no_snapshot_holds_is_found_by_its_name() {
        let (svc, _dir) = services().await;
        let stream = svc.streams.ensure_primary().await.unwrap();
        let root = svc.layout.project_dir.clone();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/untouched.md"), "never captured").unwrap();
        let snap = capture_file(&svc, &stream.id, "a.rs", Some(b"fn a() {}")).await;
        Indexer::new(svc.clone())
            .reconcile_stream_files(&stream.id, Some(snap))
            .await;
        assert_eq!(
            search(&svc, &stream.id, "untouched").await,
            vec!["oxplow:oxplow/file?path=docs/untouched.md"]
        );
    }

    /// "Track changes only" keeps no file bytes: files are found by name
    /// alone.
    #[tokio::test]
    async fn without_contents_files_are_found_by_name_only() {
        let (svc, _dir) = services().await;
        let stream = svc.streams.ensure_primary().await.unwrap();
        svc.snapshot_captures
            .set_content_policy(crate::snapshot_capture::ContentPolicy::HashesOnly);
        let snap = capture_file(&svc, &stream.id, "src/frob.rs", Some(b"fn widget() {}")).await;
        Indexer::new(svc.clone())
            .reconcile_stream_files(&stream.id, Some(snap))
            .await;
        assert!(search(&svc, &stream.id, "widget").await.is_empty());
        assert_eq!(
            search(&svc, &stream.id, "frob").await,
            vec!["oxplow:oxplow/file?path=src/frob.rs"]
        );
    }

    #[tokio::test]
    async fn binary_content_is_found_by_name_only() {
        let (svc, _dir) = services().await;
        let stream = svc.streams.ensure_primary().await.unwrap();
        // NUL byte → treated as binary: its body isn't indexed.
        let snap = capture_file(&svc, &stream.id, "a.bin", Some(b"frobnicate\0\xffbinary")).await;
        Indexer::new(svc.clone())
            .reconcile_stream_files(&stream.id, Some(snap))
            .await;
        assert!(search(&svc, &stream.id, "frobnicate").await.is_empty());
        assert_eq!(
            search(&svc, &stream.id, "a.bin").await,
            vec!["oxplow:oxplow/file?path=a.bin"]
        );
    }

    /// Restating the same tree writes nothing.
    #[tokio::test]
    async fn an_unchanged_tree_writes_nothing() {
        let (svc, _dir) = services().await;
        let stream = svc.streams.ensure_primary().await.unwrap();
        let snap = capture_file(&svc, &stream.id, "a.rs", Some(b"fn a() {}")).await;
        let indexer = Indexer::new(svc.clone());
        assert!(indexer
            .reconcile_stream_files(&stream.id, Some(snap))
            .await
            .wrote());
        assert!(!indexer
            .reconcile_stream_files(&stream.id, Some(snap))
            .await
            .wrote());
    }
}
