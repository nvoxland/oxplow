//! What deploying, rolling back, enabling and removing an extension leaves
//! running, through the same functions the commands call.
#![allow(clippy::unwrap_used)]
#![allow(dead_code)]

use std::path::Path;
use std::sync::Arc;

use oxplow_app::extension::extension_deploy::{
    deploy, new_dashboard, remove, rollback, set_enabled, DeployError,
};
use oxplow_app::extension::extension_store;

fn git_init(dir: &Path) {
    let mut options = git2::RepositoryInitOptions::new();
    options.initial_head("main");
    let repo = git2::Repository::init_opts(dir, &options).unwrap();
    let mut config = repo.config().unwrap();
    config.set_str("user.name", "test").unwrap();
    config.set_str("user.email", "test@example.com").unwrap();
    let sig = repo.signature().unwrap();
    let tree_id = repo.index().unwrap().write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
}

async fn project() -> (tempfile::TempDir, Arc<oxplow_app::Services>) {
    let dir = tempfile::tempdir().unwrap();
    git_init(dir.path());
    let svc = oxplow_app::Services::in_memory(dir.path()).await.unwrap();
    (dir, svc)
}

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const PLAIN: &str = "manifest: 2\nname: acme\nintent:\n  purpose: test\n";

/// `acme`'s source: `manifest`, one page titled `title`.
fn source(root: &Path, manifest: &str, title: &str) {
    let dir = root.join(".oxplow/extensions/acme");
    write(&dir, "extension.yaml", manifest);
    write(
        &dir,
        "pages/one.yaml",
        &format!(
            "title: {title}\nloaders:\n  n: {{ sql: \"SELECT 1 AS n\" }}\nview: {{ viz: number, from: n }}\n"
        ),
    );
}

fn page_title(svc: &oxplow_app::Services) -> Option<String> {
    svc.extension_catalog
        .find_page(&svc.layout.project_dir, "acme/one")
        .ok()
        .map(|p| p.title)
}

fn runs(svc: &oxplow_app::Services, name: &str) -> bool {
    svc.extension_catalog
        .unpinned(&svc.layout.project_dir, "a test reads the catalog")
        .iter()
        .any(|e| e.name == name && e.enabled)
}

/// 2. Rollback with no `to` goes to the version that ran before, not to a
/// deployment that was recorded but never went live.
#[tokio::test(flavor = "multi_thread")]
async fn rollback_goes_to_the_version_that_ran_before() {
    let (_dir, svc) = project().await;
    let root = svc.layout.project_dir.clone();
    source(&root, PLAIN, "One");
    deploy(&svc, "acme", true).await.unwrap();
    // A version that loads but doesn't activate: recorded, held, never live.
    source(
        &root,
        &format!("{PLAIN}datasets:\n  - {{ name: items, version: 1, description: Items., fields: [{{ name: name, type: TEXT, doc: A name. }}] }}\n"),
        "Two",
    );
    write(
        &root,
        ".oxplow/extensions/acme/datasets/items.sql",
        "SELECT nope FROM no_such_table",
    );
    let held = deploy(&svc, "acme", true).await;
    assert!(held.is_err(), "the broken version went live: {held:?}");
    assert_eq!(page_title(&svc).as_deref(), Some("One"));
    std::fs::remove_dir_all(root.join(".oxplow/extensions/acme/datasets")).unwrap();
    source(&root, PLAIN, "Three");
    deploy(&svc, "acme", true).await.unwrap();
    assert_eq!(page_title(&svc).as_deref(), Some("Three"));
    let back = rollback(&svc, "acme", None, true).await;
    assert!(
        back.is_ok() && page_title(&svc).as_deref() == Some("One"),
        "rollback: {:?}; the page is now {:?}",
        back.map(|d| d.hash).map_err(|e| e.to_string()),
        page_title(&svc)
    );
}

/// 7. Deploying an earlier version's source again, then rolling back,
/// returns to the version that ran before it.
#[tokio::test(flavor = "multi_thread")]
async fn rollback_after_redeploying_an_earlier_source_goes_back_one() {
    let (_dir, svc) = project().await;
    let root = svc.layout.project_dir.clone();
    source(&root, PLAIN, "One");
    deploy(&svc, "acme", true).await.unwrap();
    source(&root, PLAIN, "Two");
    deploy(&svc, "acme", true).await.unwrap();
    source(&root, PLAIN, "One");
    deploy(&svc, "acme", true).await.unwrap();
    assert_eq!(page_title(&svc).as_deref(), Some("One"));
    let back = rollback(&svc, "acme", None, true).await;
    assert!(
        back.is_ok() && page_title(&svc).as_deref() == Some("Two"),
        "rollback: {:?}; the page is now {:?}",
        back.map(|d| d.hash).map_err(|e| e.to_string()),
        page_title(&svc)
    );
}
/// 3. A deploy of an extension that is off, source unchanged, confirmed:
/// it says done, so the extension runs when it returns.
#[tokio::test(flavor = "multi_thread")]
async fn a_confirmed_deploy_of_an_off_extension_returns_with_it_running() {
    let (_dir, svc) = project().await;
    let root = svc.layout.project_dir.clone();
    source(&root, PLAIN, "One");
    deploy(&svc, "acme", true).await.unwrap();
    set_enabled(&svc, "acme", false, false).await.unwrap();
    assert!(!runs(&svc, "acme"));
    let done = deploy(&svc, "acme", true).await.unwrap();
    let at_once = runs(&svc, "acme");
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let later = runs(&svc, "acme");
    assert!(
        at_once,
        "deploy returned {done:?}; running at once: {at_once}, 1.5 s later: {later}; page: {:?}",
        page_title(&svc)
    );
}

/// 4. Turning on an extension whose deployment doesn't activate says so,
/// as a deploy or a rollback does.
#[tokio::test(flavor = "multi_thread")]
async fn enabling_an_extension_that_is_held_is_an_error() {
    let (_dir, svc) = project().await;
    let root = svc.layout.project_dir.clone();
    source(&root, PLAIN, "One");
    let first = deploy(&svc, "acme", true).await.unwrap();
    set_enabled(&svc, "acme", false, false).await.unwrap();
    // Its deployment stops activating while it is off (here: its folder
    // is gone from the store; a core upgrade or a changed dependency does
    // the same).
    std::fs::remove_dir_all(extension_store::deployment_dir(
        &oxplow_config::layout::Layout::in_checkout(&root),
        "acme",
        &first.hash,
    ))
    .unwrap();
    let enabled = set_enabled(&svc, "acme", true, true).await;
    assert!(
        enabled.is_err() || runs(&svc, "acme"),
        "enable said {:?} but `acme` doesn't run; problems: {:?}",
        enabled.map_err(|e| e.to_string()),
        svc.extension_activation
            .problems()
            .get("acme")
            .map(|why| why.iter().map(|d| d.message.clone()).collect::<Vec<_>>())
    );
}
/// 5. A new dashboard in an extension whose deploy asks first: the
/// person's confirmed call makes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_dashboard_that_asked_first_is_made_once_confirmed() {
    let (_dir, svc) = project().await;
    new_dashboard(&svc, "my-pages", "Team", &[], true)
        .await
        .unwrap();
    set_enabled(&svc, "my-pages", false, false).await.unwrap();
    let asked = new_dashboard(&svc, "my-pages", "Second", &[], false).await;
    assert!(
        matches!(asked, Err(DeployError::NeedsApproval { .. })),
        "{asked:?}"
    );
    let confirmed = new_dashboard(&svc, "my-pages", "Second", &[], true).await;
    assert!(
        confirmed.is_ok(),
        "the confirmed call: {}",
        confirmed.err().map(|e| e.to_string()).unwrap_or_default()
    );
}
/// 6. An extension that turns itself on, removed by a person, stays
/// removed at the next start.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_self_enabling_extension_stays_removed() {
    let dir = tempfile::tempdir().unwrap();
    git_init(dir.path());
    source(dir.path(), &format!("{PLAIN}enabled_when: always\n"), "One");
    let svc = oxplow_app::Services::in_memory(dir.path()).await.unwrap();
    assert!(runs(&svc, "acme"), "it turned itself on at the start");
    remove(&svc, "acme").await.unwrap();
    assert!(!runs(&svc, "acme"));
    drop(svc);
    let again = oxplow_app::Services::in_memory(dir.path()).await.unwrap();
    assert!(
        !runs(&again, "acme"),
        "the next start turned the removed extension on and deployed it again"
    );
}

/// A migration that fails on the extension's own store holds the deploy,
/// with the migration's name, instead of going live and failing at the
/// first use.
#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_whose_migration_fails_is_refused() {
    let (_dir, svc) = project().await;
    let root = svc.layout.project_dir.clone();
    source(
        &root,
        &format!("{PLAIN}storage: {{ sqlite: true }}\n"),
        "One",
    );
    write(
        &root,
        ".oxplow/extensions/acme/storage/migrations/V1__bad.sql",
        "CREATE TABLE t (id INTEGER PRIMARY KEY",
    );
    let refused = deploy(&svc, "acme", true).await;
    let why = refused
        .as_ref()
        .err()
        .map(ToString::to_string)
        .unwrap_or_default();
    assert!(why.contains("V1__bad.sql"), "{refused:?}");
    assert!(!runs(&svc, "acme"));
}

/// A deploy that fails after it turned the extension on turns it off again,
/// whichever step failed (here: recording the deployment).
#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_that_fails_late_leaves_the_switch_as_it_was() {
    let (_dir, svc) = project().await;
    let root = svc.layout.project_dir.clone();
    source(&root, PLAIN, "One");
    svc.db
        .transaction(|tx| {
            tx.execute("DROP TABLE extension_deployment", [])
                .map(|_| ())
                .map_err(|e| oxplow_domain::DomainError::Storage(e.to_string()))
        })
        .await
        .unwrap();
    assert!(deploy(&svc, "acme", true).await.is_err());
    let settings = svc
        .extension_catalog
        .settings(&oxplow_config::layout::Layout::in_checkout(&root));
    assert!(
        !settings.is_enabled("acme"),
        "the failed deploy left `acme` switched on"
    );
}

/// What an undeployed extension waits on is read from its source as it is
/// now, not as it was when the listing was last built.
#[tokio::test(flavor = "multi_thread")]
async fn the_pending_of_an_undeployed_extension_follows_its_source() {
    let (_dir, svc) = project().await;
    let root = svc.layout.project_dir.clone();
    let pending = |svc: &oxplow_app::Services| {
        svc.extension_catalog
            .snapshot(&svc.layout.project_dir)
            .extensions()
            .iter()
            .find(|e| e.name == "acme")
            .map(|e| e.pending.clone())
    };
    source(&root, PLAIN, "One");
    write(
        &root,
        ".oxplow/local.yaml",
        "oxplow.extensions.acme.enabled: true\n",
    );
    svc.reload_config_from_disk().unwrap();
    assert_eq!(pending(&svc), Some(Vec::new()));
    source(&root, &format!("{PLAIN}permissions: [ai.compute]\n"), "One");
    assert_eq!(
        pending(&svc),
        Some(vec![
            "ai — may call your AI provider with your key".to_string()
        ])
    );
}
