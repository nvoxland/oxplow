//! A collector's run holds no catalog generation while it goes on: an
//! activation never waits for it, and a change to (or the revocation of)
//! the collector's own extension stops it publishing under the old
//! declaration.

// These run collector scripts (`sync.sh`): Unix-only.
#![cfg(unix)]

use std::{os::unix::fs::PermissionsExt, path::Path, time::Duration};

use oxplow_domain::Actor;
use serde_json::json;

use crate::test_fixtures::{services_with_thread, ThreadFixture};

fn manifest(version: &str) -> String {
    let version = if version.is_empty() {
        String::new()
    } else {
        format!("version: {version}\n")
    };
    format!(
        "manifest: 2\nname: acme\n{version}intent:\n  purpose: p\npermissions: [process.run]\ncollectors:
  - id: sync
    runtime: exec
    entry: sync.sh
    entities:
      - {{ name: seen, key: k, columns: {{ k: text, v: text }} }}
"
    )
}

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// A program that says it started, waits to be released, then reports a row.
#[cfg(unix)]
async fn long_collector(fx: &ThreadFixture) {
    long_collector_at(fx, "1.0.0").await;
}

/// [`long_collector`] with the extension at `version` (none when empty).
#[cfg(unix)]
async fn long_collector_at(fx: &ThreadFixture, version: &str) {
    let root = fx.svc.layout.project_dir.clone();
    write(
        &root,
        ".oxplow/extensions/acme/extension.yaml",
        &manifest(version),
    );
    let started = root.join("started");
    let release = root.join("release");
    let sync = root.join(".oxplow/extensions/acme/sync.sh");
    write(
        &root,
        ".oxplow/extensions/acme/sync.sh",
        &format!(
            "#!/bin/sh\ntouch {}\nwhile [ ! -f {} ]; do sleep 0.05; done\necho '{{\"entities\":{{\"seen\":[{{\"k\":\"a\",\"v\":\"one\"}}]}}}}'\n",
            started.display(),
            release.display()
        ),
    );
    std::fs::set_permissions(&sync, std::fs::Permissions::from_mode(0o755)).unwrap();
    crate::test_fixtures::activate_with_problems(&fx.svc).await;
}

/// Start the collector through the bus, as a person would, and wait until
/// its program is running.
async fn start(
    fx: &ThreadFixture,
) -> tokio::task::JoinHandle<Result<oxplow_domain::CommandOutcome, oxplow_domain::CommandError>> {
    start_command(
        fx,
        "oxplow.collector.sync",
        json!({ "collector": "acme/sync" }),
    )
    .await
}

/// Run `command`, which runs the collector, and wait until the collector's
/// program is running.
async fn start_command(
    fx: &ThreadFixture,
    command: &'static str,
    input: serde_json::Value,
) -> tokio::task::JoinHandle<Result<oxplow_domain::CommandOutcome, oxplow_domain::CommandError>> {
    let svc = fx.svc.clone();
    let run =
        tokio::spawn(async move { svc.commands.run(&Actor::Human, command, input, false).await });
    let started = fx.svc.layout.project_dir.join("started");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !started.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the collector's program started");
    run
}

fn release(fx: &ThreadFixture) {
    std::fs::write(fx.svc.layout.project_dir.join("release"), "").unwrap();
}

async fn seen(fx: &ThreadFixture) -> serde_json::Value {
    serde_json::to_value(
        fx.svc
            .sql
            .query_sql("SELECT count(*) FROM v_acme_seen", vec![], None)
            .await
            .map(|out| out.rows)
            .unwrap_or_default(),
    )
    .unwrap()
}

/// An activation lands while a long collector (an External command) runs,
/// and the collector goes on to record its rows.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn an_activation_does_not_wait_for_a_running_collector() {
    let fx = services_with_thread().await;
    long_collector(&fx).await;
    let run = start(&fx).await;

    assert!(
        fx.svc.extension_activation.readers().is_empty(),
        "{:?}",
        fx.svc.extension_activation.readers()
    );
    write(
        &fx.svc.layout.project_dir,
        ".oxplow/extensions/other/extension.yaml",
        "manifest: 2\nname: other\nintent:\n  purpose: p\n",
    );
    // The collector stays held until `release`, so this only runs out if the
    // activation waits for it; a loaded machine just takes longer.
    tokio::time::timeout(
        Duration::from_secs(60),
        crate::test_fixtures::activate_with_problems(&fx.svc),
    )
    .await
    .expect("the activation doesn't wait for the collector");

    release(&fx);
    run.await.unwrap().expect("the collector finishes");
    assert_eq!(seen(&fx).await, json!([[1]]));
}

/// The collector's own extension changes while it runs: what it produced is
/// not published under the old declaration.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_collector_does_not_publish_across_a_change_to_its_extension() {
    let fx = services_with_thread().await;
    long_collector(&fx).await;
    let run = start(&fx).await;

    write(
        &fx.svc.layout.project_dir,
        ".oxplow/extensions/acme/extension.yaml",
        &manifest("1.0.1"),
    );
    crate::test_fixtures::activate_with_problems(&fx.svc).await;

    release(&fx);
    let error = run.await.unwrap().expect_err("the old run is refused");
    assert!(
        error.to_string().contains("changed or was revoked"),
        "{error}"
    );
    assert_eq!(seen(&fx).await, json!([[0]]));
}

/// A redeploy that keeps the version is still another deployment: the run
/// started under the old one doesn't publish under the new one.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_collector_does_not_publish_across_a_same_version_redeploy() {
    let fx = services_with_thread().await;
    long_collector(&fx).await;
    let run = start(&fx).await;

    write(
        &fx.svc.layout.project_dir,
        ".oxplow/extensions/acme/extension.yaml",
        &format!("{}# edited, same version\n", manifest("1.0.0")),
    );
    crate::test_fixtures::activate_with_problems(&fx.svc).await;

    release(&fx);
    let error = run.await.unwrap().expect_err("the old run is refused");
    assert!(
        error.to_string().contains("changed or was revoked"),
        "{error}"
    );
    assert_eq!(seen(&fx).await, json!([[0]]));
}

/// An extension with no version is pinned by its deployment too.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_collector_does_not_publish_across_an_unversioned_redeploy() {
    let fx = services_with_thread().await;
    long_collector_at(&fx, "").await;
    let run = start(&fx).await;

    write(
        &fx.svc.layout.project_dir,
        ".oxplow/extensions/acme/extension.yaml",
        &format!("{}# edited\n", manifest("")),
    );
    crate::test_fixtures::activate_with_problems(&fx.svc).await;

    release(&fx);
    let error = run.await.unwrap().expect_err("the old run is refused");
    assert!(
        error.to_string().contains("changed or was revoked"),
        "{error}"
    );
    assert_eq!(seen(&fx).await, json!([[0]]));
}

/// Disabling the collector's extension mid-run stops it publishing.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_collector_does_not_publish_after_its_extension_is_disabled() {
    let fx = services_with_thread().await;
    long_collector(&fx).await;
    let run = start(&fx).await;

    write(
        &fx.svc.layout.project_dir,
        ".oxplow/local.yaml",
        "oxplow.extensions.acme.enabled: false\n",
    );
    fx.svc.reload_config_from_disk().unwrap();
    crate::test_fixtures::activate_with_problems(&fx.svc).await;

    release(&fx);
    let error = run.await.unwrap().expect_err("the run is refused");
    assert!(
        error.to_string().contains("changed or was revoked"),
        "{error}"
    );
    assert_eq!(seen(&fx).await, json!([[0]]));
}

/// An effect's run belongs to its extension's version, not to a catalog
/// generation, and stops being valid when that extension is disabled.
#[tokio::test(flavor = "multi_thread")]
async fn an_effects_run_holds_no_generation_and_ends_with_its_extension() {
    let fx = services_with_thread().await;
    let root = fx.svc.layout.project_dir.clone();
    write(
        &root,
        ".oxplow/extensions/acme/extension.yaml",
        "manifest: 2\nname: acme\nversion: 1.0.0\nintent: { purpose: p, origin: null, examples: [] }\neffects:\n  - id: note\n    summary: s\n    on: [thread.closed]\n    entry: note.star\n",
    );
    write(
        &root,
        ".oxplow/extensions/acme/note.star",
        "def transform(x):\n    return {\"skip\": \"noted\"}\n",
    );
    crate::test_fixtures::activate(&fx.svc).await;
    let (ext, decl) = crate::effect_triggers::effects(&fx.svc)
        .into_iter()
        .next()
        .expect("the effect is declared");
    let event = {
        use oxplow_domain::events::schema::{ThreadClosed, ThreadClosedV1};
        let env = oxplow_domain::Envelope::typed::<ThreadClosed>(
            "human",
            &ThreadClosedV1 {
                thread: fx.thread.to_string(),
            },
        );
        let id = env.id.clone();
        fx.svc.event_log_store.append(env).await.unwrap();
        fx.svc.event_log_store.get(id).await.unwrap().unwrap()
    };
    let run = crate::run_context::for_effect(&fx.svc.extension_catalog, &root, &ext, &decl, &event);
    assert_eq!(run.contribution_ref().unwrap().generation, None);
    run.check_authority().expect("its extension is current");

    write(
        &root,
        ".oxplow/local.yaml",
        "oxplow.extensions.acme.enabled: false\n",
    );
    fx.svc.reload_config_from_disk().unwrap();
    let error = run
        .check_authority()
        .expect_err("its extension is disabled");
    assert!(error.contains("changed or was revoked"), "{error}");
}

/// Extension `namer`: its command renames a thread, one call inside
/// oxplow's records, so it can be a step of another run.
fn write_namer(root: &Path) {
    write(
        root,
        ".oxplow/extensions/namer/extension.yaml",
        "manifest: 2\nname: namer\nintent:\n  purpose: p\npermissions: [commands:oxplow.thread.*]\ncommands:\n  - name: thread.name\n    summary: Name the thread.\n    input_schema: { type: object, required: [thread], properties: { thread: { type: string } }, additionalProperties: false }\n    entry: name.star\n",
    );
    write(
        root,
        ".oxplow/extensions/namer/name.star",
        "def transform(x):\n    return {\"commands\": [{\"name\": \"oxplow.thread.rename\", \"input\": {\"thread\": x[\"input\"][\"thread\"], \"title\": \"named\"}}]}\n",
    );
}

/// Start a run of two steps, the collector (a step outside oxplow) then
/// `namer`'s command, and wait until the collector's program is running.
async fn start_steps(
    fx: &ThreadFixture,
) -> tokio::task::JoinHandle<Result<oxplow_domain::CommandOutcome, oxplow_domain::CommandError>> {
    write_namer(&fx.svc.layout.project_dir);
    long_collector(fx).await;
    start_command(
        fx,
        "oxplow.command.sequence",
        json!({ "calls": [
            { "name": "oxplow.collector.sync", "input": { "collector": "acme/sync" } },
            { "name": "namer.thread.name", "input": { "thread": fx.thread.to_string() } },
        ] }),
    )
    .await
}

async fn title(fx: &ThreadFixture) -> String {
    use oxplow_domain::stores::ThreadStore as _;
    let thread = fx.svc.thread_store.get(&fx.thread).await.unwrap();
    thread.unwrap().title
}

/// A run of several steps holds no generation while a step outside oxplow
/// goes on, in none of its steps (a nested composite's calls included): an
/// activation lands meanwhile, and the steps after it still run.
#[tokio::test(flavor = "multi_thread")]
async fn an_activation_does_not_wait_for_a_runs_outside_step() {
    let fx = services_with_thread().await;
    let run = start_steps(&fx).await;
    assert!(
        fx.svc.extension_activation.readers().is_empty(),
        "{:?}",
        fx.svc.extension_activation.readers()
    );
    write(
        &fx.svc.layout.project_dir,
        ".oxplow/extensions/other/extension.yaml",
        "manifest: 2\nname: other\nintent:\n  purpose: p\n",
    );
    tokio::time::timeout(
        Duration::from_secs(60),
        crate::test_fixtures::activate_with_problems(&fx.svc),
    )
    .await
    .expect("the activation doesn't wait for the step");

    release(&fx);
    let out = run.await.unwrap().expect("both steps land");
    assert_eq!(out.result["children"].as_array().unwrap().len(), 2);
    assert_eq!(seen(&fx).await, json!([[1]]));
    assert_eq!(title(&fx).await, "named");
}

/// A step whose extension is disabled while an earlier step runs is
/// refused: the step before it stands, and the run says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_whose_extension_went_meanwhile_is_refused() {
    let fx = services_with_thread().await;
    let run = start_steps(&fx).await;
    let before = title(&fx).await;
    write(
        &fx.svc.layout.project_dir,
        ".oxplow/local.yaml",
        "oxplow.extensions.acme.enabled: true\noxplow.extensions.namer.enabled: false\n",
    );
    fx.svc.reload_config_from_disk().unwrap();
    tokio::time::timeout(
        Duration::from_secs(60),
        crate::test_fixtures::activate_with_problems(&fx.svc),
    )
    .await
    .expect("the activation doesn't wait for the step");

    release(&fx);
    let error = run
        .await
        .unwrap()
        .expect_err("the second step is refused")
        .to_string();
    assert!(error.contains("they stand"), "{error}");
    assert!(error.contains("disabled"), "{error}");
    assert_eq!(seen(&fx).await, json!([[1]]));
    assert_eq!(title(&fx).await, before);
}
