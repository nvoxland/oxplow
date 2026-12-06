//! The page runner's open runs keep up with what changes under them: a failed file loader, an anchored read, a run shown again.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use oxplow_app::pages::open_runs::PageRuns;
use oxplow_app::pages::runner::{RunRequest, RunTarget};
use oxplow_app::pages::schema::parse_inline_page;
use oxplow_app::pages::spec::ViewContext;
use oxplow_domain::Actor;

async fn project() -> (tempfile::TempDir, Arc<oxplow_app::Services>) {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut options = git2::RepositoryInitOptions::new();
        options.initial_head("main");
        let repo = git2::Repository::init_opts(dir.path(), &options).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "test").unwrap();
        config.set_str("user.email", "test@example.com").unwrap();
        let sig = repo.signature().unwrap();
        let tree_id = repo.index().unwrap().write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
    }
    let svc = oxplow_app::Services::in_memory(dir.path()).await.unwrap();
    (dir, svc)
}

async fn snapshot(svc: &oxplow_app::Services, files: &[(&str, &str)]) {
    use oxplow_db::{FileSnapshot, SnapshotStorage, TakeRecord};
    let stream = svc.streams.ensure_primary().await.unwrap().id;
    let rows = files
        .iter()
        .map(|(path, body)| FileSnapshot {
            id: 0,
            stream_id: stream,
            path: path.to_string(),
            blob_hash: Some(svc.blobs.write(body.as_bytes()).unwrap()),
            size_bytes: body.len() as i64,
            captured_at: oxplow_domain::Timestamp::now(),
            storage: SnapshotStorage::Oxplow,
            snapshot_id: None,
            mtime_ms: Some(1),
            content_hash: None,
        })
        .collect();
    svc.snapshot_store
        .record_take(TakeRecord {
            stream_id: stream,
            rows,
            trigger: oxplow_domain::snapshot::SnapshotTrigger::Manual,
            thread_id: None,
            turn_id: None,
            branch: None,
            revision: None,
            elapsed_ms: 1,
            budget_ms: None,
            source: "test".into(),
            provider: None,
            contents: false,
            handle: None,
            changed_at: Default::default(),
            git_oids: Default::default(),
        })
        .await
        .unwrap();
}

fn inline(text: &str) -> RunRequest {
    RunRequest {
        target: RunTarget::Spec(Arc::new(parse_inline_page(text).unwrap())),
        params: BTreeMap::new(),
        ctx: ViewContext::default(),
        viewer: Actor::Human,
    }
}

fn files(keys: &[&str]) -> Vec<oxplow_db::KeyedChange> {
    vec![oxplow_db::KeyedChange {
        dataset: "v_snapshot_file".into(),
        column: "path".into(),
        keys: keys.iter().map(|k| k.to_string()).collect(),
    }]
}

const PARSE: &str = "title: T\nloaders:\n  doc: { parse: json, file: config/app.json }\nview: { viz: table, from: doc }\n";

/// Control: a parse-file page whose file is there re-runs when a capture
/// changes the file.
#[tokio::test]
async fn control_parse_file_re_runs_when_its_file_changes() {
    let (_dir, svc) = project().await;
    snapshot(&svc, &[("config/app.json", "{\"a\": 1}")]).await;
    let runs = PageRuns::default();
    let (id, first) = runs.open(&svc, inline(PARSE), "w").await.unwrap();
    assert_eq!(first.loaders["doc"].error, None);
    let before = first.loaders["doc"].result.rows.len();
    snapshot(&svc, &[("config/app.json", "{\"a\": 1, \"b\": 2}")]).await;
    runs.changed_keyed(&svc, &[], &[], &files(&["config/app.json"]))
        .await;
    let after = runs.get(&id).unwrap().loaders["doc"].result.rows.len();
    assert!(after > before, "{before} -> {after}");
}

/// Probe: the file is missing at open (the loader's error); a later capture
/// that adds the file must run the page again.
#[tokio::test]
async fn parse_file_re_runs_when_its_missing_file_appears() {
    let (_dir, svc) = project().await;
    snapshot(&svc, &[("src/a.rs", "fn a() {}\n")]).await;
    let runs = PageRuns::default();
    let (id, first) = runs.open(&svc, inline(PARSE), "w").await.unwrap();
    let doc = &first.loaders["doc"];
    assert!(doc.error.is_some(), "the file is missing: {doc:?}");
    eprintln!("errored loader reads: {:?}", doc.result.reads);
    snapshot(
        &svc,
        &[
            ("src/a.rs", "fn a() {}\n"),
            ("config/app.json", "{\"a\": 1}"),
        ],
    )
    .await;
    runs.changed_keyed(&svc, &[], &[], &files(&["config/app.json"]))
        .await;
    let now = runs.get(&id).unwrap();
    assert_eq!(
        now.loaders["doc"].error, None,
        "the file is captured now, but the open run kept its error"
    );
}

/// Probe: the same, for a file that is not valid JSON at open and is fixed.
#[tokio::test]
async fn parse_file_re_runs_when_its_bad_file_is_fixed() {
    let (_dir, svc) = project().await;
    snapshot(&svc, &[("config/app.json", "{\"a\": ")]).await;
    let runs = PageRuns::default();
    let (id, first) = runs.open(&svc, inline(PARSE), "w").await.unwrap();
    assert!(first.loaders["doc"].error.is_some());
    snapshot(&svc, &[("config/app.json", "{\"a\": 1}")]).await;
    runs.changed_keyed(&svc, &[], &[], &files(&["config/app.json"]))
        .await;
    let now = runs.get(&id).unwrap();
    assert_eq!(
        now.loaders["doc"].error, None,
        "the file is valid now, but the open run kept its error"
    );
}

const LIST: &str = "SELECT DISTINCT 'oxplow:oxplow/file?path=' || path || '#lines=1-1' AS uri FROM v_snapshot_file";

/// Control: a loader that lists the captured files re-runs when a capture
/// adds a file.
#[tokio::test]
async fn control_a_whole_read_of_the_files_re_runs_on_a_new_path() {
    let (_dir, svc) = project().await;
    snapshot(&svc, &[("a.txt", "one\n")]).await;
    let runs = PageRuns::default();
    let page = format!(
        "title: T\nloaders:\n  files: {{ sql: \"{LIST}\" }}\nview: {{ viz: table, from: files }}\n"
    );
    let (id, first) = runs.open(&svc, inline(&page), "w").await.unwrap();
    assert_eq!(first.loaders["files"].error, None);
    let before = first.loaders["files"].result.rows.len();
    assert!(before >= 1);
    snapshot(&svc, &[("a.txt", "one\n"), ("new.txt", "two\n")]).await;
    runs.changed_keyed(&svc, &[], &[], &files(&["new.txt"]))
        .await;
    let after = runs.get(&id).unwrap().loaders["files"].result.rows.len();
    assert!(after > before, "{before} -> {after}");
}

/// Probe: the same loader with `anchors:` must still re-run on a new path:
/// its own SQL reads the dataset whole.
#[tokio::test]
async fn anchors_keep_a_whole_read_of_the_files_whole() {
    let (_dir, svc) = project().await;
    snapshot(&svc, &[("a.txt", "one\n")]).await;
    let runs = PageRuns::default();
    let page = format!(
        "title: T\nloaders:\n  files: {{ sql: \"{LIST}\", anchors: uri }}\nview: {{ viz: table, from: files }}\n"
    );
    let (id, first) = runs.open(&svc, inline(&page), "w").await.unwrap();
    assert_eq!(first.loaders["files"].error, None);
    eprintln!("anchored reads: {:?}", first.loaders["files"].result.reads);
    let before = first.loaders["files"].result.rows.len();
    assert!(before >= 1);
    snapshot(&svc, &[("a.txt", "one\n"), ("new.txt", "two\n")]).await;
    runs.changed_keyed(&svc, &[], &[], &files(&["new.txt"]))
        .await;
    let after = runs.get(&id).unwrap().loaders["files"].result.rows.len();
    assert!(
        after > before,
        "a capture added new.txt, but the open run kept {before} rows ({after})"
    );
}

const TWO: &str = "title: T\nloaders:\n  a: { sql: \"SELECT count(*) AS n, abs(random()) AS r FROM v_dataset\" }\n  b: { sql: \"SELECT count(*) AS n, abs(random()) AS r FROM v_stream\" }\nview:\n  stack:\n    - { title: A, viz: table, from: a }\n    - { title: B, viz: table, from: b }\n";

/// Control: a hidden run a change reached re-runs the reached loader when
/// it is shown.
#[tokio::test]
async fn control_a_stale_hidden_run_re_runs_when_shown() {
    let (_dir, svc) = project().await;
    let runs = PageRuns::default();
    let (id, first) = runs.open(&svc, inline(TWO), "w").await.unwrap();
    assert_eq!(first.loaders["a"].error, None);
    assert_eq!(first.loaders["b"].error, None);
    assert!(!first.loaders["a"]
        .result
        .reads
        .datasets
        .contains(&"v_stream".to_string()));
    assert!(!first.loaders["b"]
        .result
        .reads
        .datasets
        .contains(&"v_dataset".to_string()));
    runs.set_visible(&svc, &id, false).await.unwrap();
    runs.changed(&svc, &["v_dataset".to_string()], &[]).await;
    assert!(runs.set_visible(&svc, &id, true).await.unwrap());
    let now = runs.get(&id).unwrap();
    assert_ne!(
        now.loaders["a"].result.rows, first.loaders["a"].result.rows,
        "shown again, `a` ran again"
    );
}

/// Probe: the same, with a change to another dataset arriving while the
/// show's re-run is in flight. `a` must still be run again.
#[tokio::test]
async fn a_change_during_the_show_re_run_keeps_the_missed_change() {
    let (_dir, svc) = project().await;
    let runs = PageRuns::default();
    let (id, first) = runs.open(&svc, inline(TWO), "w").await.unwrap();
    runs.set_visible(&svc, &id, false).await.unwrap();
    runs.changed(&svc, &["v_dataset".to_string()], &[]).await;
    let other = ["v_stream".to_string()];
    let (shown, _) = tokio::join!(
        runs.set_visible(&svc, &id, true),
        runs.changed(&svc, &other, &[]),
    );
    assert!(shown.unwrap());
    let now = runs.get(&id).unwrap();
    assert_ne!(
        now.loaders["b"].result.rows, first.loaders["b"].result.rows,
        "`b` ran again (the second change reached it)"
    );
    assert_ne!(
        now.loaders["a"].result.rows, first.loaders["a"].result.rows,
        "v_dataset changed while the run was hidden, but shown again it kept `a`'s old rows"
    );
}

/// A loader that failed is run again by any change: it is never carried over
/// as if a change that missed its (empty) reads left it as it was.
#[tokio::test]
async fn a_failed_loader_is_never_seeded_into_the_next_run() {
    let (_dir, svc) = project().await;
    let page = "title: T\nloaders:\n  bad: { sql: \"SELECT * FROM v_no_such_dataset\" }\n  good: { sql: \"SELECT count(*) AS n FROM v_dataset\" }\nview:\n  stack:\n    - { title: A, viz: table, from: bad }\n    - { title: B, viz: table, from: good }\n";
    let runs = PageRuns::default();
    let (id, first) = runs.open(&svc, inline(page), "w").await.unwrap();
    assert!(first.loaders["bad"].error.is_some());
    assert_eq!(first.loaders["good"].error, None);
    let run = runs.get(&id).unwrap();
    let seed = oxplow_app::pages::runner::unreached(&run, &["v_stream".to_string()], &[]);
    assert!(
        !seed.values().any(|l| l.error.is_some()),
        "a failed loader was carried over"
    );
    assert_eq!(seed.len(), 1, "the loader that worked is carried over");
}
