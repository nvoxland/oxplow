//! Extensions that turn themselves on (`enabled_when:`,
//! `.context/extensions-activation.md` "Turning on by itself").
//!
//! An extension no settings level switches, whose condition holds, is turned
//! on the way a person would: its `oxplow.extensions.<name>.enabled: true`
//! written at the local level (this machine: its OS, its checkout's files)
//! and logged, deployed when it runs from a source, and the person told in
//! Alerts when the project's files decided it. A switch set either way is the
//! person's and stays, so turning one off sticks.
//!
//! It runs before each start's first activation ([`at_start`]: the platform,
//! and the files the project has, as git's head and the last session's tree
//! say), so a pack's `build-output` rules hold before the first sweep; and on
//! each take ([`AutoEnable`], `extension.auto_enable`), whose new files still
//! in the tree can satisfy a `files:` condition. A file in a folder a shipped
//! extension marks build output (`node_modules`, `.venv`), on or off, is a tool's
//! output, not the project's: no evidence.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

use oxplow_config::layout::Layout;
use oxplow_domain::{DomainError, StoredEvent};

use crate::event_pump::AsyncEventConsumer;
use crate::extension::extensions::enabled_when::{self, EnabledWhen};
use crate::Services;

pub const AUTO_ENABLE: &str = "extension.auto_enable";

/// An extension no settings level switches, and when it turns itself on.
pub(crate) struct Unswitched {
    pub name: String,
    pub when: EnabledWhen,
}

/// Whether the shipped extension `name` is on here, or turns on at this
/// project's next start without asking anything of its files: switched on,
/// or unswitched with a condition this machine meets alone (`always`, a
/// platform). For a tool that reads a project oxplow hasn't started in.
pub fn on_or_turning_on(settings: &oxplow_config::ExtensionSettings, name: &str) -> bool {
    if crate::bundled_extensions::is_required(name) {
        return true;
    }
    if settings.is_switched(name) {
        return settings.is_enabled(name);
    }
    bundled_condition(name).is_some_and(|when| {
        !when.needs_files() && when.holds(enabled_when::host_platform(), |_| false)
    })
}

/// What turns itself on at this project's next start, as far as its git
/// head says of its files: for a tool that reads a project without starting
/// it (`extension status`).
pub async fn turning_on_at_start(
    layout: &Layout,
    settings: &oxplow_config::ExtensionSettings,
) -> Vec<String> {
    use oxplow_domain::vcs::Vcs as _;
    let project = layout.checkout();
    let platform = enabled_when::host_platform();
    let candidates: Vec<Unswitched> = unswitched(layout, settings)
        .into_iter()
        .filter(|u| u.when.platform_matches(platform))
        .collect();
    let paths = if candidates.iter().any(|u| u.when.needs_files()) {
        let git = crate::vcs::GitProvider::default();
        let files = match git.head(project).await.ok().and_then(|h| h.revision) {
            Some(head) => git
                .files_at(project, &head)
                .await
                .map(|files| files.into_keys().collect())
                .unwrap_or_default(),
            None => Vec::new(),
        };
        evidence(files)
    } else {
        Vec::new()
    };
    candidates
        .into_iter()
        .filter(|u| {
            u.when
                .holds(platform, |set| paths.iter().any(|p| set.is_match(p)))
        })
        .map(|u| u.name)
        .collect()
}

/// When the shipped extension `name` turns itself on, from its manifest.
pub(crate) fn bundled_condition(name: &str) -> Option<EnabledWhen> {
    let text = crate::bundled_extensions::find(name)?.file("extension.yaml")?;
    condition_of(text)
}

/// What any shipped extension marks build output (its `build-output` file
/// kinds), whether it is on or off: a tool's output, never evidence of what
/// the project is. (Committed `generated` code is: a binding in TypeScript is
/// TypeScript the project has.)
fn tool_output() -> &'static globset::GlobSet {
    static SET: std::sync::OnceLock<globset::GlobSet> = std::sync::OnceLock::new();
    SET.get_or_init(|| {
        let mut set = globset::GlobSetBuilder::new();
        for b in crate::bundled_extensions::BUNDLED {
            let Some(doc) = b
                .file("extension.yaml")
                .and_then(|m| serde_yaml::from_str::<serde_yaml::Value>(m).ok())
            else {
                continue;
            };
            let kinds = doc.get("file_kinds").and_then(|k| k.as_sequence()).cloned();
            for kind in kinds.unwrap_or_default() {
                if kind.get("kind").and_then(|k| k.as_str()) != Some("build-output") {
                    continue;
                }
                let globs = kind.get("globs").and_then(|g| g.as_sequence()).cloned();
                for glob in globs.unwrap_or_default() {
                    if let Some(g) = glob.as_str().and_then(|g| {
                        globset::GlobBuilder::new(g)
                            .literal_separator(true)
                            .build()
                            .ok()
                    }) {
                        set.add(g);
                    }
                }
            }
        }
        set.build().unwrap_or_else(|_| globset::GlobSet::empty())
    })
}

/// Of `paths`, those that are evidence of what the project is.
fn evidence(mut paths: Vec<String>) -> Vec<String> {
    let tools = tool_output();
    paths.retain(|p| !tools.is_match(p));
    paths
}

/// Whether `name`'s source in the project says when it turns itself on: a
/// removal of it must then leave a switch (off), or the next start turns it
/// on again.
pub(crate) fn declares_enabled_when(
    project: &Layout,
    settings: &oxplow_config::ExtensionSettings,
    name: &str,
) -> bool {
    std::fs::read_to_string(
        settings
            .source(project.checkout(), name)
            .join("extension.yaml"),
    )
    .ok()
    .and_then(|manifest| condition_of(&manifest))
    .is_some()
}

fn condition_of(manifest: &str) -> Option<EnabledWhen> {
    let doc: serde_yaml::Value = serde_yaml::from_str(manifest).ok()?;
    enabled_when::parse(doc.get("enabled_when")?).ok()
}

/// Every extension the project could run that no level switches and that
/// says when it turns on: the shipped ones (from their source, in a dev
/// build that runs it) and the project's own sources.
pub(crate) fn unswitched(
    project: &Layout,
    settings: &oxplow_config::ExtensionSettings,
) -> Vec<Unswitched> {
    let mut names: BTreeSet<String> = settings.sources.keys().cloned().collect();
    if let Ok(dir) = std::fs::read_dir(
        project
            .checkout()
            .join(oxplow_config::EXTENSION_SOURCES_DIR),
    ) {
        for entry in dir.flatten() {
            if entry.path().join("extension.yaml").is_file() {
                names.insert(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    names.extend(
        crate::bundled_extensions::BUNDLED
            .iter()
            .map(|b| b.name.to_string()),
    );
    names
        .into_iter()
        .filter(|name| {
            oxplow_domain::contribution::valid_extension_name(name)
                && !settings.is_switched(name)
                && !crate::bundled_extensions::is_required(name)
        })
        .filter_map(|name| {
            let shipped = crate::bundled_extensions::find(&name).is_some();
            let when = if shipped && !settings.from_source.contains(&name) {
                bundled_condition(&name)
            } else {
                let manifest = settings
                    .source(project.checkout(), &name)
                    .join("extension.yaml");
                condition_of(&std::fs::read_to_string(manifest).ok()?)
            }?;
            Some(Unswitched { name, when })
        })
        .collect()
}

/// The files the project has, as known before its first sweep, cheaply: its
/// git head's and the primary stream's tree from the last session (which
/// holds what git doesn't track), less tool output.
async fn project_paths(svc: &Services) -> Vec<String> {
    let project = &svc.layout.project_dir;
    let mut paths: BTreeSet<String> = BTreeSet::new();
    if let Some(head) = svc.vcs.head(project).await.ok().and_then(|h| h.revision) {
        if let Ok(files) = svc.vcs.files_at(project, &head).await {
            paths.extend(files.into_keys());
        }
    }
    if let Ok(primary) = svc.streams.ensure_primary().await {
        let stream = primary.id.value();
        if let Ok(rows) = svc
            .db
            .read(move |c| {
                let mut st = c
                    .prepare("SELECT path FROM recorded_file WHERE stream_id = ?1 AND present")
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = st
                    .query_map([stream], |r| r.get::<_, String>(0))
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
        {
            paths.extend(rows);
        }
    }
    evidence(paths.into_iter().collect())
}

/// Turn on, before a start's first activation, each unswitched extension
/// whose condition holds on this machine for the files the project has.
pub(crate) async fn at_start(svc: &Arc<Services>) -> Result<Vec<String>, DomainError> {
    let project = svc.layout.paths.clone();
    let settings = svc.extension_catalog.settings(&project);
    let platform = enabled_when::host_platform();
    let candidates: Vec<Unswitched> = unswitched(&project, &settings)
        .into_iter()
        .filter(|u| u.when.platform_matches(platform))
        .collect();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let paths = if candidates.iter().any(|u| u.when.needs_files()) {
        project_paths(svc).await
    } else {
        Vec::new()
    };
    let on: Vec<Unswitched> = candidates
        .into_iter()
        .filter(|u| {
            u.when
                .holds(platform, |set| paths.iter().any(|p| set.is_match(p)))
        })
        .collect();
    Ok(turn_on(svc, on).await)
}

/// Write their switches on, at the local level, logged; deploy one that
/// runs from a source and has no deployment (as Enable does); and tell the
/// person about those the project's files decided, and any whose deploy
/// didn't go through. Such a one keeps its switch: its page offers the
/// deploy, and a fix isn't met by a pass that tries again on every take.
/// One whose switch can't be written is logged and leaves the others.
/// Returns the names turned on that run.
async fn turn_on(svc: &Arc<Services>, on: Vec<Unswitched>) -> Vec<String> {
    // One write for every switch: each write changes the switches the
    // catalog's load is keyed by, so a write apiece loaded every extension
    // again for each. A name no switch can be written for is left out first.
    let (turned, invalid): (Vec<Unswitched>, Vec<Unswitched>) = on
        .into_iter()
        .partition(|u| crate::extension::extensions::is_valid_name(&u.name));
    for u in &invalid {
        tracing::warn!(extension = %u.name, "an extension whose name isn't valid can't turn itself on");
    }
    if turned.is_empty() {
        return Vec::new();
    }
    let written = crate::commands::settings_commands::write_logged(
        svc,
        &oxplow_domain::Actor::System,
        turned
            .iter()
            .map(|u| {
                (
                    format!("oxplow.extensions.{}.enabled", u.name),
                    Some(serde_json::json!(true)),
                )
            })
            .collect(),
        oxplow_config::settings::Level::Local,
        turned
            .iter()
            .map(|u| oxplow_config::core_settings::extension_definition(&u.name))
            .collect(),
    );
    if let Err(error) = written {
        tracing::warn!(%error, "turning extensions on by their enabled_when failed");
        return Vec::new();
    }
    if let Err(error) = svc.reload_config_from_disk() {
        tracing::warn!(%error, "reloading the config after turning extensions on failed");
    }
    tracing::info!(
        extensions = %turned.iter().map(|u| u.name.as_str()).collect::<Vec<_>>().join(", "),
        "turned on by their enabled_when"
    );
    // Those that run from a source and have no deployment go live in one
    // activation, as one change to what runs.
    let settings = svc.extension_catalog.settings(&svc.layout.paths);
    let live = svc.extension_catalog.live();
    let undeployed: Vec<String> = turned
        .iter()
        .filter(|u| {
            crate::bundled_extensions::shipped(&u.name, &settings).is_none()
                && !live.contains_key(&u.name)
        })
        .map(|u| u.name.clone())
        .collect();
    let mut failed: BTreeMap<String, String> = BTreeMap::new();
    if !undeployed.is_empty() {
        for (name, result) in
            crate::extension::extension_deploy::deploy_together(svc, &undeployed, false).await
        {
            if let Err(error) = result {
                tracing::warn!(%error, extension = %name, "deploying an extension that turned itself on failed");
                failed.insert(name, error.to_string());
            }
        }
    }
    // The person is told what the project's files decided: what is on
    // unless turned off, and what the machine's OS decides, are no news; one
    // that isn't running is.
    let told: Vec<&Unswitched> = turned
        .iter()
        .filter(|u| u.when.needs_files() || failed.contains_key(&u.name))
        .collect();
    if !told.is_empty() {
        if let Err(error) = tell(svc, &told, &failed).await {
            tracing::warn!(%error, "telling the person what turned itself on failed");
        }
    }
    turned
        .into_iter()
        .map(|u| u.name)
        .filter(|name| !failed.contains_key(name))
        .collect()
}

/// Tell the person what turned itself on, and which of it isn't running
/// (`failed`: its name and why).
async fn tell(
    svc: &Services,
    told: &[&Unswitched],
    failed: &BTreeMap<String, String>,
) -> Result<(), DomainError> {
    let Some(thread) = svc
        .db
        .read(|c| {
            c.query_row("SELECT id FROM threads ORDER BY id LIMIT 1", [], |r| {
                r.get::<_, i64>(0)
            })
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(oxplow_db::map_sql_err(e)),
            })
        })
        .await?
    else {
        return Ok(());
    };
    for u in told {
        let name = &u.name;
        let link = format!("[{name}](oxplow:oxplow/extension?name={name})");
        let why = u.when.reason();
        let message = match failed.get(name) {
            None => format!(
                "Turned on {link}: {why}. Turn it off on its page if this project doesn't want it."
            ),
            Some(error) => format!(
                "Switched on {link}: {why}. It isn't running: {error}. Deploy it or turn it off on its page."
            ),
        };
        svc.nudge_store
            .record(oxplow_db::NewAgentNudge {
                thread_id: oxplow_domain::ThreadId::new(thread).to_string(),
                kind: "oxplow/extension-turned-on".into(),
                message,
                trigger: None,
                turn_id: None,
                cause: Some(format!("enabled:{}", u.name)),
                audience: oxplow_db::Audience::Person,
            })
            .await?;
    }
    Ok(())
}

/// Register the consumer on `svc`'s pump.
pub fn register(svc: &Arc<Services>) {
    svc.event_pump.register_async(Arc::new(AutoEnable {
        services: Arc::downgrade(svc),
    }));
}

/// A take's new files can satisfy a `files:` condition: the extensions still
/// off and unswitched whose globs match one are turned on, and the next
/// generation runs them.
struct AutoEnable {
    services: Weak<Services>,
}

#[async_trait::async_trait]
impl AsyncEventConsumer for AutoEnable {
    fn name(&self) -> &'static str {
        AUTO_ENABLE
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
        let Some(snapshot) = payload["snapshot"].as_i64() else {
            return Ok(());
        };
        let project = svc.layout.paths.clone();
        let settings = svc.extension_catalog.settings(&project);
        let platform = enabled_when::host_platform();
        let candidates: Vec<Unswitched> = unswitched(&project, &settings)
            .into_iter()
            .filter(|u| u.when.needs_files() && u.when.platform_matches(platform))
            .collect();
        if candidates.is_empty() {
            return Ok(());
        }
        let paths: Vec<String> = svc
            .db
            .read(move |c| {
                let mut st = c
                    // The take's files still in the stream's tree: one written
                    // and gone since is no evidence.
                    .prepare(
                        "SELECT f.path FROM file_snapshot f
                           JOIN recorded_file t ON t.stream_id = f.stream_id AND t.path = f.path AND t.present
                          WHERE f.snapshot_id = ?1 AND f.storage <> 'deleted'",
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = st
                    .query_map([snapshot], |r| r.get::<_, String>(0))
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await?;
        let paths = evidence(paths);
        let on: Vec<Unswitched> = candidates
            .into_iter()
            .filter(|u| {
                u.when
                    .holds(platform, |set| paths.iter().any(|p| set.is_match(p)))
            })
            .collect();
        if on.is_empty() {
            return Ok(());
        }
        if !turn_on(&svc, on).await.is_empty() {
            svc.extension_activation.request();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use super::*;

    fn write(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn extension(root: &Path, name: &str, when: &str) {
        write(
            root,
            &format!(".oxplow/extensions/{name}/extension.yaml"),
            &format!(
                "manifest: 2\nname: {name}\nintent: {{ purpose: t, origin: null, examples: [] }}\nenabled_when: {when}\n"
            ),
        );
    }

    fn local_switch(root: &Path, name: &str) -> Option<bool> {
        let local = std::fs::read_to_string(
            oxplow_config::layout::Layout::in_checkout(root).local_settings(),
        )
        .ok()?;
        let doc: serde_yaml::Value = serde_yaml::from_str(&local).ok()?;
        doc.get(format!("oxplow.extensions.{name}.enabled"))?
            .as_bool()
    }

    /// Before the first activation, an unswitched extension whose files the
    /// project has (as git has them) turns on, by its local switch; one
    /// whose files it hasn't, one for another platform, and one the person
    /// switched off stay as they are. One that is `always` turns on too.
    #[tokio::test]
    async fn at_start_turns_on_what_its_condition_says() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        crate::test_fixtures::init_git_repo(root);
        write(root, "src/a.foo", "x");
        crate::test_fixtures::commit_all(root, "a foo file");
        extension(root, "foos", "{ files: ['**/*.foo'] }");
        extension(root, "bars", "{ files: ['**/*.bar'] }");
        extension(root, "kept-off", "{ files: ['**/*.foo'] }");
        extension(root, "everywhere", "always");
        let other = if enabled_when::host_platform() == "linux" {
            "macos"
        } else {
            "linux"
        };
        extension(root, "elsewhere", &format!("{{ platform: [{other}] }}"));
        write(
            root,
            ".oxplow/project.yaml",
            "oxplow.extensions.kept-off.enabled: false\n",
        );
        let _svc = crate::Services::in_memory(root).await.unwrap();
        assert_eq!(local_switch(root, "foos"), Some(true));
        assert_eq!(local_switch(root, "everywhere"), Some(true));
        assert_eq!(local_switch(root, "bars"), None);
        assert_eq!(local_switch(root, "elsewhere"), None);
        assert_eq!(
            local_switch(root, "kept-off"),
            None,
            "the person's switch stays"
        );
    }

    /// Every extension a start turns on is switched by one write, and those
    /// from a source go live in one deploy: each write or deploy changes what
    /// the catalog's load is keyed by, so one apiece loaded (and checked)
    /// every extension again for each — seconds of each start, and of every
    /// test's services.
    #[tokio::test]
    async fn the_switches_a_start_writes_load_the_catalog_once() {
        async fn loads_turning_on(names: &[&str]) -> usize {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            crate::test_fixtures::init_git_repo(root);
            for name in names {
                extension(root, name, "always");
            }
            let svc = crate::Services::in_memory(root).await.unwrap();
            for name in names {
                assert_eq!(local_switch(root, name), Some(true), "{name}");
            }
            svc.extension_catalog.loads()
        }
        let one = loads_turning_on(&["alpha"]).await;
        let four = loads_turning_on(&["alpha", "beta", "gamma", "delta"]).await;
        assert_eq!(four, one);
    }

    /// Evidence is what the project has now, and is its own: a file a take
    /// recorded but that is gone since (an old take read late), and a file
    /// in a folder a shipped extension marks build output (`node_modules`,
    /// though the TypeScript pack is off), turn nothing on.
    #[tokio::test]
    async fn a_gone_file_or_tool_output_is_no_evidence() {
        let f = crate::thread_checkpoint::tests::with_baseline().await;
        let svc = &f.svc;
        let root = svc.layout.project_dir.clone();
        extension(&root, "foos", "{ files: ['**/*.foo'] }");
        let stream = svc.streams.list_streams().await.unwrap()[0].id;
        let capture = svc.snapshot_captures.get(&stream).unwrap();
        let take = || async {
            capture.enqueue_startup_diff().await.unwrap();
            capture
                .request_snapshot(oxplow_domain::snapshot::SnapshotTrigger::Manual)
                .await
                .unwrap();
        };
        write(&root, "scratch/x.foo", "x");
        take().await;
        std::fs::remove_file(root.join("scratch/x.foo")).unwrap();
        take().await;
        write(&root, "web/node_modules/dep/vendored.foo", "x");
        take().await;
        // Registered now: it reads those takes as an upgrade would.
        register(svc);
        assert!(
            svc.event_pump
                .settle(&[AUTO_ENABLE], Duration::from_secs(5))
                .await
        );
        assert_eq!(local_switch(&root, "foos"), None);
    }

    /// A tool that reads a project oxplow hasn't started in counts what is
    /// `always` as on, and the person's switch either way as it says.
    #[test]
    fn what_turns_on_without_files_counts_as_on_before_a_start() {
        let none = oxplow_config::ExtensionSettings::default();
        assert!(on_or_turning_on(&none, "oxtask"));
        assert!(!on_or_turning_on(&none, "oxplow-rust"), "needs its files");
        let mut off = oxplow_config::ExtensionSettings::default();
        off.switches.insert("oxtask".into(), false);
        assert!(!on_or_turning_on(&off, "oxtask"));
    }

    /// A take that brings the first file a condition names turns that
    /// extension on, and the person is told why.
    #[tokio::test]
    async fn a_take_with_a_new_file_turns_its_extension_on() {
        let f = crate::thread_checkpoint::tests::with_baseline().await;
        let svc = &f.svc;
        register(svc);
        let root = svc.layout.project_dir.clone();
        extension(&root, "foos", "{ files: ['**/*.foo'] }");
        assert_eq!(local_switch(&root, "foos"), None);
        write(&root, "lib/first.foo", "x");
        let stream = svc.streams.list_streams().await.unwrap()[0].id;
        let capture = svc.snapshot_captures.get(&stream).unwrap();
        capture.enqueue_startup_diff().await.unwrap();
        capture
            .request_snapshot(oxplow_domain::snapshot::SnapshotTrigger::Manual)
            .await
            .unwrap();
        assert!(
            svc.event_pump
                .settle(&[AUTO_ENABLE], Duration::from_secs(5))
                .await
        );
        assert_eq!(local_switch(&root, "foos"), Some(true));
        let told = svc
            .db
            .read(|c| {
                c.query_row(
                    "SELECT message FROM agent_nudge WHERE kind = 'oxplow/extension-turned-on'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert!(told.contains("foos") && told.contains("**/*.foo"), "{told}");
    }

    /// One whose deploy didn't go through stays switched on (its page offers
    /// the deploy), and the person is told it isn't running and why, never
    /// that it was turned on.
    #[tokio::test]
    async fn one_that_would_not_deploy_is_told_as_not_running() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        let root = svc.layout.project_dir.clone();
        write(&root, "src/a.foo", "x");
        crate::test_fixtures::commit_all(&root, "a foo file");
        extension(&root, "foos", "{ files: ['**/*.foo'] }");
        let manifest = root.join(".oxplow/extensions/foos/extension.yaml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(&manifest, format!("{text}permissions: [everything]\n")).unwrap();
        svc.extension_catalog.changed();

        assert!(at_start(svc).await.unwrap().is_empty(), "it doesn't run");
        assert_eq!(local_switch(&root, "foos"), Some(true));
        let told: Vec<String> = svc
            .db
            .read(|c| {
                c.prepare(
                    "SELECT message FROM agent_nudge WHERE kind = 'oxplow/extension-turned-on'",
                )
                .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            !told[0].contains("Turned on")
                && told[0].contains("isn't running")
                && told[0].contains("everything"),
            "{told:?}"
        );
    }
}
