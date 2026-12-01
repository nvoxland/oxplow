//! Extensions that turn themselves on (`enabled_when:`,
//! `.context/extensions-activation.md` "Turning on by itself").
//!
//! An extension no settings level switches, whose condition holds, is turned
//! on the way a person would: its `oxplow.extensions.<name>.enabled: true`
//! written at the local level (this machine: its OS, its checkout's files),
//! logged and undoable, and the person told in Alerts. A switch set either way
//! is the person's and stays, so turning one off sticks.
//!
//! It runs before each start's first activation ([`at_start`]: the platform,
//! and the files the project has, as git and the last session's tree say),
//! so a pack's `generated` rules hold before the first sweep; and on each
//! take ([`AutoEnable`], `extension.auto_enable`), whose new files can
//! satisfy a `files:` condition.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Weak};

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
    if settings.is_switched(name) {
        return settings.is_enabled(name);
    }
    bundled_condition(name).is_some_and(|when| {
        !when.needs_files() && when.holds(enabled_when::host_platform(), |_| false)
    })
}

/// When the shipped extension `name` turns itself on, from its manifest.
pub(crate) fn bundled_condition(name: &str) -> Option<EnabledWhen> {
    let text = crate::bundled_extensions::find(name)?.file("extension.yaml")?;
    condition_of(text)
}

fn condition_of(manifest: &str) -> Option<EnabledWhen> {
    let doc: serde_yaml::Value = serde_yaml::from_str(manifest).ok()?;
    enabled_when::parse(doc.get("enabled_when")?).ok()
}

/// Every extension the project could run that no level switches and that
/// says when it turns on: the shipped ones (from their source, in a dev
/// build that runs it) and the project's own sources.
pub(crate) fn unswitched(
    project: &Path,
    settings: &oxplow_config::ExtensionSettings,
) -> Vec<Unswitched> {
    let mut names: BTreeSet<String> = settings.sources.keys().cloned().collect();
    if let Ok(dir) = std::fs::read_dir(project.join(oxplow_config::EXTENSION_SOURCES_DIR)) {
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
        .filter(|name| !settings.is_switched(name) && !crate::bundled_extensions::is_required(name))
        .filter_map(|name| {
            let shipped = crate::bundled_extensions::find(&name).is_some();
            let when = if shipped && !settings.from_source.contains(&name) {
                bundled_condition(&name)
            } else {
                let manifest = settings.source(project, &name).join("extension.yaml");
                condition_of(&std::fs::read_to_string(manifest).ok()?)
            }?;
            Some(Unswitched { name, when })
        })
        .collect()
}

/// The files the project has, as known before its first sweep: git's (its
/// head's, and what its status reports) and the primary stream's tree from
/// the last session.
async fn project_paths(svc: &Services) -> Vec<String> {
    let project = &svc.layout.project_dir;
    let mut paths: BTreeSet<String> = BTreeSet::new();
    if let Some(head) = svc.vcs.head(project).await.ok().and_then(|h| h.revision) {
        if let Ok(files) = svc.vcs.files_at(project, &head).await {
            paths.extend(files.into_keys());
        }
    }
    if let Ok(status) = svc.vcs.status(project).await {
        paths.extend(status.entries.into_iter().map(|e| e.path));
    }
    if let Ok(primary) = svc.streams.ensure_primary().await {
        let stream = primary.id.value();
        if let Ok(rows) = svc
            .db
            .read(move |c| {
                let mut st = c
                    .prepare("SELECT path FROM stream_file WHERE stream_id = ?1 AND present")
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
    paths.into_iter().collect()
}

/// Turn on, before a start's first activation, each unswitched extension
/// whose condition holds on this machine for the files the project has.
pub(crate) async fn at_start(svc: &Services) -> Result<Vec<String>, DomainError> {
    let project = svc.layout.project_dir.clone();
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
    turn_on(svc, &on).await?;
    Ok(on.into_iter().map(|u| u.name).collect())
}

/// Write each one's switch on, at the local level, in one logged change, and
/// tell the person about those a condition turned on.
async fn turn_on(svc: &Services, on: &[Unswitched]) -> Result<(), DomainError> {
    if on.is_empty() {
        return Ok(());
    }
    let changes = on
        .iter()
        .map(|u| {
            (
                format!("oxplow.extensions.{}.enabled", u.name),
                Some(serde_json::json!(true)),
            )
        })
        .collect();
    let definitions = on
        .iter()
        .map(|u| oxplow_config::core_settings::extension_definition(&u.name))
        .collect();
    crate::commands::settings_commands::write_logged(
        svc,
        &oxplow_domain::Actor::System,
        changes,
        oxplow_config::settings::Level::Local,
        definitions,
    )
    .map_err(|e| DomainError::Storage(e.to_string()))?;
    svc.reload_config_from_disk()
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    tracing::info!(
        extensions = %on.iter().map(|u| u.name.as_str()).collect::<Vec<_>>().join(", "),
        "turned on by their enabled_when"
    );
    // The person is told what the project's files decided: what is on
    // unless turned off, and what the machine's OS decides, are no news.
    let told: Vec<&Unswitched> = on.iter().filter(|u| u.when.needs_files()).collect();
    if told.is_empty() {
        return Ok(());
    }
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
        svc.nudge_store
            .record(oxplow_db::NewAgentNudge {
                thread_id: oxplow_domain::ThreadId::new(thread).to_string(),
                kind: "oxplow/extension-turned-on".into(),
                message: format!(
                    "Turned on [{name}](oxplow:oxplow/extension?name={name}): {why}. Turn it off on its page if this project doesn't want it.",
                    name = u.name,
                    why = u.when.reason()
                ),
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
        let project = svc.layout.project_dir.clone();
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
                    .prepare(
                        "SELECT path FROM file_snapshot WHERE snapshot_id = ?1 AND storage <> 'deleted'",
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = st
                    .query_map([snapshot], |r| r.get::<_, String>(0))
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await?;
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
        turn_on(&svc, &on).await?;
        svc.extension_activation.request();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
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
        let local = std::fs::read_to_string(oxplow_config::local_config_path(root)).ok()?;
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
}
