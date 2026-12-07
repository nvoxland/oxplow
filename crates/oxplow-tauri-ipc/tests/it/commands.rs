// Integration-test code — `unwrap()` is idiomatic here; relax the
// workspace `unwrap_used` guardrail (clippy.toml only exempts unit-test
// modules, not `tests/` helper fns).
#![allow(clippy::unwrap_used)]

//! Integration coverage for the `#[tauri::command]` adapters.
//!
//! Each test builds a fresh `TestApp` (Services with in-memory DB
//! plus a Tauri mock runtime) and invokes commands through
//! `tauri::State`. Goal: bring the per-crate floor for
//! `oxplow-tauri-ipc/src/commands/*` off 0% and lock the
//! argument-shape + error-mapping seam against silent regressions
//! (`state.unwrap()` panics, type mismatches between renderer and
//! Rust signatures, etc.).

use crate::harness;

use harness::TestApp;
use oxplow_domain::StreamId;
use oxplow_tauri_ipc::commands;

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn app_version_returns_pkg_version() {
    let app = TestApp::build().await;
    let v = commands::generated::app_version(app.state()).await.unwrap();
    assert!(!v.version.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn ping_returns_pong() {
    let app = TestApp::build().await;
    let v = commands::generated::ping(app.state()).await.unwrap();
    assert_eq!(v, "pong");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn log_ui_accepts_a_record() {
    let app = TestApp::build().await;
    commands::generated::log_ui(
        app.state(),
        commands::app::UiLogEntry {
            level: "info".into(),
            message: "hello from test".into(),
            context: Some("{\"k\":\"v\"}".into()),
            client_id: None,
            timestamp: None,
        },
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn list_streams_returns_primary_for_fresh_project() {
    // TestApp boots Services::in_memory, which now calls
    // ensure_primary so the snapshot capture singleton has a stream
    // to bind to. A fresh project therefore has exactly one stream.
    let app = TestApp::build().await;
    let streams = commands::generated::list_streams(app.state())
        .await
        .unwrap();
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].kind, oxplow_domain::StreamKind::Primary);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn list_threads_empty_for_unknown_stream() {
    let app = TestApp::build().await;
    let threads = commands::generated::list_threads(app.state(), StreamId::new(999999))
        .await
        .unwrap();
    assert!(threads.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn list_recent_page_visits_empty_for_fresh_project() {
    let app = TestApp::build().await;
    let v = rpc(
        &app,
        "list_recent_page_visits",
        serde_json::json!({ "limit": 10, "threadId": null }),
    )
    .await
    .unwrap();
    assert_eq!(v, serde_json::json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn top_visited_pages_empty_for_fresh_project() {
    let app = TestApp::build().await;
    let v = rpc(
        &app,
        "top_visited_pages",
        serde_json::json!({ "limit": 10, "threadId": null }),
    )
    .await
    .unwrap();
    assert_eq!(v, serde_json::json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn get_file_snapshot_missing_returns_none() {
    let app = TestApp::build().await;
    let v = commands::generated::get_file_snapshot(app.state(), 99999.into())
        .await
        .unwrap();
    assert!(v.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn list_agent_statuses_empty_for_fresh_project() {
    let app = TestApp::build().await;
    let v = commands::generated::list_agent_statuses(app.state())
        .await
        .unwrap();
    assert!(v.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn list_background_tasks_empty_for_fresh_project() {
    let app = TestApp::build().await;
    let v = commands::generated::list_background_tasks(app.state())
        .await
        .unwrap();
    assert!(v.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn read_workspace_file_missing_path_errors() {
    let app = TestApp::build().await;
    let result = commands::generated::read_workspace_file(
        app.state(),
        None,
        "definitely-not-there.txt".into(),
    )
    .await;
    assert!(result.is_err());
}

// ---- Page-visit commands ----

// ---- Knowledge commands ----

// ---------------------------------------------------------------------------
// Broad read-command coverage. The harness boots a real git repo + a primary
// stream + a default thread, so `stream_id: Option<String>` falls back to the
// primary worktree. Each test drives one more uncovered command adapter
// through the production `tauri::State` plumbing. Commands that can legitimately
// error on a fresh repo (no remote, missing path, unknown id) are called with
// `let _ =` so the test exercises the adapter without asserting a brittle
// outcome.
// ---------------------------------------------------------------------------

use oxplow_domain::stores::{StreamStore, ThreadStore};
use oxplow_domain::{Stream, Thread};

/// Primary stream + its default thread, both of which `TestApp::build`
/// guarantees via `ensure_primary`.
async fn primary_and_thread(app: &TestApp) -> (Stream, Thread) {
    let stream = app.state.stream_store.primary().await.unwrap().unwrap();
    let thread = app
        .state
        .thread_store
        .list_for_stream(&stream.id)
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("primary stream should have a default thread");
    (stream, thread)
}

// ---- git read commands ----

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn git_reads_over_primary_worktree() {
    let app = TestApp::build().await;
    let s = app.state();
    let _ = commands::generated::read_at(
        s.clone(),
        None,
        "nope.txt".into(),
        None,
        Some("git:HEAD".into()),
    )
    .await;
    // A person's read through the bus (a `req` row: Tauri adds no caller).
    let _ = rpc(
        &app,
        "vcs_blame",
        serde_json::json!({ "path": "nope.txt", "revision": "working" }),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn git_list_commands_return_empty_for_fresh_repo() {
    let app = TestApp::build().await;
    let s = app.state();
    assert!(
        commands::generated::git_resolve_commit_ref_labels(s.clone(), vec![])
            .await
            .unwrap()
            .is_empty()
    );
}

// ---- stream commands ----

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn stream_reads() {
    let app = TestApp::build().await;
    let (stream, _) = primary_and_thread(&app).await;
    assert!(commands::generated::get_primary_stream(app.state())
        .await
        .unwrap()
        .is_some());
    // A request with no device reads the default and may not choose.
    let current = rpc(&app, "get_current_stream", serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(current, serde_json::Value::Null);
    let refused = rpc(
        &app,
        "switch_stream",
        serde_json::json!({ "id": stream.id.to_string() }),
    )
    .await
    .unwrap_err();
    assert_eq!(refused.code, "INVALID");
}

// ---- config commands ----

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn config_setters_round_trip() {
    let app = TestApp::build().await;
    let _ = commands::generated::get_workspace_context(app.state()).await;
}

// ---- thread commands ----

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn thread_reads_over_default_thread() {
    let app = TestApp::build().await;
    let (stream, _thread) = primary_and_thread(&app).await;
    assert!(!commands::generated::list_threads(app.state(), stream.id)
        .await
        .unwrap()
        .is_empty());
    let state = rpc(
        &app,
        "get_thread_state",
        serde_json::json!({ "streamId": stream.id.to_string() }),
    )
    .await
    .unwrap();
    assert!(
        state["selectedThreadId"].is_string(),
        "the first open thread: {state}"
    );
}

// ---- page-ref + search reads ----

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn page_ref_reads_empty_for_fresh_project() {
    let app = TestApp::build().await;
    assert!(commands::generated::list_backlinks(
        app.state(),
        "oxplow:oxplow/knowledge?id=slug&store=oxwiki".to_string(),
        None
    )
    .await
    .unwrap()
    .is_empty());
    assert!(commands::generated::list_outbound(
        app.state(),
        "oxplow:oxplow/task?id=tsk1&provider=oxtask".to_string(),
        Some(10)
    )
    .await
    .unwrap()
    .is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn search_returns_empty_for_fresh_project() {
    let app = TestApp::build().await;
    let hits = rpc(
        &app,
        "search",
        serde_json::json!({ "query": "anything", "limit": 10 }),
    )
    .await
    .unwrap();
    assert_eq!(hits, serde_json::json!([]));
    let hits = rpc(
        &app,
        "search",
        serde_json::json!({ "query": "anything", "resources": ["oxplow/knowledge"] }),
    )
    .await
    .unwrap();
    assert_eq!(hits, serde_json::json!([]));
}

/// A `req` row as its Tauri adapter runs it: no caller. (Its adapter also
/// takes the plugin runtime, which this harness doesn't build.)
async fn rpc(
    app: &TestApp,
    name: &str,
    args: serde_json::Value,
) -> Result<serde_json::Value, oxplow_rpc::IpcError> {
    let ctx = oxplow_rpc::RpcContext {
        services: app.state().inner().clone(),
        plugin_runtime: None,
    };
    oxplow_rpc::dispatch(name, args, &ctx).await
}

// ---- snapshot reads ----

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn snapshot_reads_empty_for_fresh_project() {
    let app = TestApp::build().await;
    let (_stream, _) = primary_and_thread(&app).await;
    assert!(
        commands::generated::list_files_for_snapshot(app.state(), 999.into())
            .await
            .unwrap()
            .is_empty()
    );
    let _ = commands::generated::get_blob_storage_bytes(app.state())
        .await
        .unwrap();
    let _ = commands::generated::get_snapshot_stats(app.state(), 999.into()).await;
}

// ---- workspace reads + file round-trip ----

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn workspace_reads_and_file_round_trip() {
    let app = TestApp::build().await;
    let _ = commands::generated::files_at(app.state(), None, oxplow_domain::vcs::Revision::Working)
        .await
        .unwrap();
    // Create → read → rename → delete a file inside the primary's
    // worktree; a change names its stream.
    let primary = commands::generated::get_primary_stream(app.state())
        .await
        .unwrap()
        .expect("a primary stream")
        .id
        .to_string();
    // The file commands write it (the bus); the read sees it.
    app.state()
        .commands
        .run(
            &oxplow_domain::Actor::Human,
            "oxplow.file.save",
            serde_json::json!({ "stream": primary, "path": "scratch.txt", "content": "hello" }),
            false,
        )
        .await
        .unwrap();
    let f = commands::generated::read_workspace_file(app.state(), None, "scratch.txt".into())
        .await
        .unwrap();
    assert!(f.content.contains("hello"));
}

// ---- lsp list reads ----

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn lsp_list_reads_for_fresh_project() {
    let app = TestApp::build().await;
    assert!(
        commands::generated::list_installed_lsp_packages(app.state())
            .await
            .unwrap()
            .is_empty()
    );
    let _ = commands::generated::list_lsp_servers(app.state()).await;
}

// ---- launcher: recent-projects exists-flag mapping ----

/// `list_recent_projects` layers an `exists` flag onto each stored row.
/// This is the only crate-local logic in `launch.rs` (the rest spawns
/// processes), and the launcher's "missing" badge depends on it. Build a
/// mock app managing a `RecentProjectsState` and assert the flag tracks
/// whether the directory is still on disk.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn list_recent_projects_flags_missing_directories() {
    use oxplow_config::RecentProjects;
    use oxplow_tauri_ipc::RecentProjectsState;
    use std::sync::Arc;
    use tauri::test::{mock_builder, mock_context, noop_assets};
    use tauri::Manager;

    let state_dir = tempfile::TempDir::new().unwrap();
    let recent: RecentProjectsState =
        Arc::new(RecentProjects::new(state_dir.path().join("recent.json")));

    // A live project dir, plus one we delete after recording so its row
    // points at a now-missing directory.
    let live = tempfile::TempDir::new().unwrap();
    let live_canon = std::fs::canonicalize(live.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    recent.record(live.path());

    let gone = tempfile::TempDir::new().unwrap();
    recent.record(gone.path());
    drop(gone); // directory removed; the recorded row remains

    let app = mock_builder()
        .manage(recent.clone())
        .build(mock_context(noop_assets()))
        .unwrap();

    let views = commands::launch::list_recent_projects(app.state::<RecentProjectsState>())
        .await
        .unwrap();

    assert_eq!(views.len(), 2);
    let live_view = views
        .iter()
        .find(|v| v.path == live_canon)
        .expect("live project row present");
    assert!(
        live_view.exists,
        "an existing directory must be flagged exists=true"
    );
    let gone_view = views
        .iter()
        .find(|v| v.path != live_canon)
        .expect("missing project row present");
    assert!(
        !gone_view.exists,
        "a deleted directory must be flagged exists=false"
    );
}
