//! Reactions to `config.changed` (`.context/commands.md`): a config key
//! whose new value has to reach something running. Driven by the event
//! log, so a change made by anyone — the person's Settings page, an
//! agent's `oxplow.config.set`, an undo — takes effect the same way.
//!
//! A config command writes the file and swaps the in-memory config
//! before it returns its events, so a reactor that reads the whole config
//! (a reconcile, a reseed) sees the change.
//!
//! These are how config reaches the backend (P7.B6): nothing there
//! listens to the in-memory `ConfigChanged`, which is the renderer's.

use oxplow_domain::events::schema::ConfigChangedV3;
use oxplow_domain::{DomainError, StoredEvent};
use std::sync::{Arc, Weak};

use crate::event_pump::AsyncEventConsumer;
use crate::snapshot_capture_registry::SnapshotCaptureRegistry;

pub const WORKSPACE_FILTER: &str = "config.workspace_filter";
/// `extensions` (which are on): the catalog's change signal.
pub const EXTENSIONS: &str = "config.extensions";
/// `extensionInstances`, `activeProviders`: the provider registry reconciles.
pub const PROVIDERS: &str = "config.providers";
/// Any key: the metric catalog reseeds (`measures`, `metrics`,
/// `dimensions`, `collectors`, the retention and visibility keys).
pub const METRICS: &str = "config.metrics";
/// `oxplow.files.kinds` changed: the project's file-kind rules are restated.
pub const FILE_KINDS: &str = "config.file_kinds";
/// `scripts` changed: the script workers take the new bounds.
pub const SCRIPTS: &str = "config.scripts";

type Act = Box<
    dyn Fn(Arc<crate::Services>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// A reaction to some config keys (`keys`; empty: every key).
pub struct KeyReactor {
    name: &'static str,
    keys: &'static [&'static str],
    svc: Weak<crate::Services>,
    act: Act,
}

#[async_trait::async_trait]
impl AsyncEventConsumer for KeyReactor {
    fn name(&self) -> &'static str {
        self.name
    }

    fn handles(&self, event_type: &str) -> bool {
        event_type == "config.changed"
    }

    async fn handle(&self, event: &StoredEvent) -> Result<(), DomainError> {
        let change: ConfigChangedV3 = serde_json::from_value(event.envelope.payload.clone())
            .map_err(|e| DomainError::Invalid(format!("config.changed: {e}")))?;
        if self.name == PROVIDERS {
            if let Some((namespace, rest)) = change.key.split_once(".providerCredentials.") {
                let Some((instance, _)) = rest.split_once('.') else {
                    return Ok(());
                };
                if let (Some(svc), Ok(bytes)) = (self.svc.upgrade(), hex::decode(instance)) {
                    if let Ok(instance) = String::from_utf8(bytes) {
                        let instance = format!("{namespace}/{instance}");
                        if change.layer == oxplow_domain::settings::Level::Global {
                            oxplow_config::CredentialGenerations::bump(
                                &svc.global_config_dir,
                                &instance,
                            )
                            .map_err(|e| DomainError::Storage(e.to_string()))?;
                        }
                        svc.providers.credential_changed(&instance).await;
                    }
                }
                return Ok(());
            }
        }
        if !self.keys.is_empty()
            && !self.keys.iter().any(|key| {
                change.key == *key
                    || key
                        .strip_suffix(".*")
                        .is_some_and(|prefix| change.key.starts_with(&format!("{prefix}.")))
            })
        {
            return Ok(());
        }
        let Some(svc) = self.svc.upgrade() else {
            return Ok(());
        };
        (self.act)(svc).await;
        Ok(())
    }
}

/// The process's script workers take `config`'s `scripts:` bounds, for the
/// runs that start from now.
pub fn apply_script_limits(config: &oxplow_config::OxplowConfig) {
    oxplow_script::workers::shared().set_limits(oxplow_script::workers::Limits {
        max_concurrent: config.scripts.max_concurrent,
        memory_bytes: config.scripts.memory_bytes,
    });
}

/// What every `config.changed` reactor does, once: for a config the files
/// changed without a command (a reload from disk), where no event said which
/// key moved. Each is idempotent.
pub async fn reapply(svc: &Arc<crate::Services>) {
    svc.extension_catalog.changed();
    svc.extension_activation.request();
    if let Err(error) = restate_file_kinds(svc).await {
        tracing::warn!(%error, "restating the project's file kinds failed");
    }
    svc.metrics.reseed().await;
}

/// Register the reactors that need the whole of `Services`.
pub fn register(state: &Arc<crate::Services>) {
    let svc = Arc::downgrade(state);
    let reactor = |name, keys, act: Act| {
        Arc::new(KeyReactor {
            name,
            keys,
            svc: svc.clone(),
            act,
        })
    };
    state.event_pump.register_async(reactor(
        EXTENSIONS,
        &["oxplow.extensions.*", "oxplow.extensionSources"],
        Box::new(|svc| Box::pin(async move { svc.extension_catalog.changed() })),
    ));
    state.event_pump.register_async(reactor(
        PROVIDERS,
        &["oxplow.extensionInstances", "oxplow.activeProviders.*"],
        Box::new(|svc| Box::pin(async move { svc.extension_activation.request() })),
    ));
    state.event_pump.register_async(reactor(
        SCRIPTS,
        &["oxplow.scripts.maxConcurrent", "oxplow.scripts.memoryMb"],
        Box::new(|svc| {
            Box::pin(async move {
                apply_script_limits(&crate::config_service::read_config(&svc.config))
            })
        }),
    ));
    state.event_pump.register_async(reactor(
        FILE_KINDS,
        &["oxplow.files.kinds"],
        Box::new(|svc| {
            Box::pin(async move {
                if let Err(error) = restate_file_kinds(&svc).await {
                    tracing::warn!(%error, "restating the project's file kinds failed");
                }
            })
        }),
    ));
    // The rules as the config stands at boot.
    let boot = state.clone();
    tokio::spawn(async move {
        if let Err(error) = restate_file_kinds(&boot).await {
            tracing::warn!(%error, "restating the project's file kinds failed");
        }
    });
    state.event_pump.register_async(reactor(
        METRICS,
        &[],
        Box::new(|svc| Box::pin(async move { svc.metrics.reseed().await })),
    ));
}

/// Restate the project's own file-kind rules (`v_file_kind_rule`, extension
/// `project-settings`) from `oxplow.files.kinds` as the config stands.
pub async fn restate_file_kinds(svc: &crate::Services) -> Result<(), DomainError> {
    let rows: Vec<oxplow_db::model_store::FileKindRuleRow> =
        crate::config_service::read_config(&svc.config)
            .files
            .kinds
            .into_iter()
            .map(|rule| {
                (
                    rule.kind,
                    rule.glob,
                    rule.label,
                    oxplow_db::model_store::PROJECT_FILE_KINDS.to_string(),
                    false,
                )
            })
            .collect();
    svc.db
        .transaction(move |tx| oxplow_db::model_store::replace_file_kind_rules_tx(tx, true, &rows))
        .await?;
    // A project rule for `generated` or `vendored` changes what a corpus leaves out.
    crate::extension::language_set::refresh_excluded(svc).await;
    Ok(())
}

/// `generated` changed: the snapshot captures take the new filter, so an
/// include/exclude change applies without a restart.
pub struct WorkspaceFilterConsumer {
    pub captures: SnapshotCaptureRegistry,
    pub config: Arc<std::sync::RwLock<oxplow_config::OxplowConfig>>,
}

#[async_trait::async_trait]
impl AsyncEventConsumer for WorkspaceFilterConsumer {
    fn name(&self) -> &'static str {
        WORKSPACE_FILTER
    }

    fn handles(&self, event_type: &str) -> bool {
        event_type == "config.changed"
    }

    async fn handle(&self, event: &StoredEvent) -> Result<(), DomainError> {
        let change: ConfigChangedV3 = serde_json::from_value(event.envelope.payload.clone())
            .map_err(|e| DomainError::Invalid(format!("config.changed: {e}")))?;
        if !change.key.starts_with("oxplow.generated.") {
            return Ok(());
        }
        // Apply this leaf to the latest projection; sibling leaves retain
        // their effective values even if the event precedes the config swap.
        let mut generated = crate::config_service::read_config(&self.config).generated;
        match change.key.as_str() {
            _ if change.after.is_null() => {} // Unset inherits the already-resolved projection.
            "oxplow.generated.include" => {
                generated.include = serde_json::from_value(change.after)
                    .map_err(|e| DomainError::Invalid(format!("config.changed generated: {e}")))?
            }
            "oxplow.generated.exclude" => {
                generated.exclude = serde_json::from_value(change.after)
                    .map_err(|e| DomainError::Invalid(format!("config.changed generated: {e}")))?
            }
            _ => return Ok(()),
        }
        self.captures.set_generated(&generated);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use oxplow_domain::{Actor, StreamId, ThreadId};
    use serde_json::json;

    use super::*;

    fn ignores(svc: &crate::Services, path: &str) -> bool {
        svc.snapshot_captures
            .primary()
            .unwrap()
            .workspace_filter()
            .ignore(Path::new(path), false)
    }

    /// The script limits edited on disk (a `git pull` of the project file)
    /// are applied by the reload, as `config.changed` applies them: no
    /// command logged one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reload_from_disk_applies_the_script_limits() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        register(svc);
        let before = oxplow_script::workers::shared().limits().max_concurrent;
        let wanted = if before == 3 { 4 } else { 3 };
        let path = oxplow_config::config_path(&svc.layout.project_dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("oxplow.scripts.maxConcurrent: {wanted}\n")).unwrap();
        svc.reload_config_from_disk().unwrap();
        assert_eq!(
            oxplow_script::workers::shared().limits().max_concurrent,
            wanted
        );
        oxplow_script::workers::shared().set_limits(oxplow_script::workers::Limits {
            max_concurrent: before,
            ..oxplow_script::workers::shared().limits()
        });
    }

    /// `oxplow.files.kinds` edited on disk (a `git pull` of the project
    /// file) is restated when the file is reloaded: no command logged a
    /// `config.changed` for it.
    #[tokio::test]
    async fn file_kinds_edited_on_disk_are_restated_on_reload() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        let path = oxplow_config::config_path(&svc.layout.project_dir);
        let mut text = std::fs::read_to_string(&path).unwrap_or_default();
        text.push_str("oxplow.files.kinds:\n  - { kind: generated, glob: 'pulled/**' }\n");
        std::fs::write(&path, text).unwrap();
        svc.reload_config_from_disk().unwrap();
        let mut found = json!([]);
        for _ in 0..100 {
            let out = svc
                .sql
                .query_sql(
                    "SELECT kind, glob FROM v_file_kind_rule WHERE extension = 'project-settings'",
                    vec![],
                    None,
                )
                .await
                .unwrap();
            found = serde_json::to_value(out.rows).unwrap();
            if found != json!([]) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(found, json!([["generated", "pulled/**"]]));
        assert!(svc.languages.current().is_excluded("pulled/a.rs"));
    }

    /// A file kind an extension marks `ignored` is out of every filter (no
    /// watch, snapshot or tree has it) and says so in `v_file_kind_rule`;
    /// when the extension stops declaring it, it is back.
    #[tokio::test]
    async fn a_file_kind_an_extension_marks_ignored_is_out_of_the_filter() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        register(svc);
        let dir = svc.layout.project_dir.join(".oxplow/extensions/mine");
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = |kinds: &str| {
            format!("manifest: 2\nname: mine\nintent: {{ purpose: t, origin: null, examples: [] }}\nfile_kinds:\n{kinds}")
        };
        std::fs::write(
            dir.join("extension.yaml"),
            manifest("  - { kind: generated, globs: ['out/**'], ignored: true }\n  - { kind: ci, globs: ['ci/**'] }\n"),
        )
        .unwrap();
        let problems = crate::test_fixtures::activate_with_problems(svc).await;
        assert!(problems.is_empty(), "{problems:?}");
        let out = svc
            .sql
            .query_sql(
                "SELECT kind, glob, ignored FROM v_file_kind_rule WHERE extension = 'mine' ORDER BY glob",
                vec![],
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(out.rows).unwrap(),
            json!([["ci", "ci/**", 0], ["generated", "out/**", 1]])
        );
        let filter = svc.trees.filter(&svc.layout.project_dir);
        assert!(filter.ignore(std::path::Path::new("out/a.js"), false));
        assert!(
            !filter.ignore(std::path::Path::new("ci/a.yml"), false),
            "not marked"
        );

        std::fs::write(
            dir.join("extension.yaml"),
            manifest("  - { kind: generated, globs: ['out/**'] }\n"),
        )
        .unwrap();
        let problems = crate::test_fixtures::activate_with_problems(svc).await;
        assert!(problems.is_empty(), "{problems:?}");
        assert!(!filter.ignore(std::path::Path::new("out/a.js"), false));
    }

    /// `v_file_kind_rule` lists the foundation's kinds, an enabled
    /// extension's `file_kinds:` and the project's `oxplow.files.kinds`;
    /// a disabled extension's go, and a changed setting is restated.
    #[tokio::test]
    async fn file_kind_rules_follow_extensions_and_the_project_setting() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        register(svc);
        let dir = svc.layout.project_dir.join(".oxplow/extensions/mine");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("extension.yaml"),
            "manifest: 2\nname: mine\nintent: { purpose: t, origin: null, examples: [] }\nfile_kinds:\n  - { kind: house-rules, globs: ['docs/rules/**', 'RULES.md'], label: House rules }\n",
        )
        .unwrap();
        let problems = crate::test_fixtures::activate_with_problems(svc).await;
        assert!(problems.is_empty(), "{problems:?}");
        let rules = |filter: &'static str| async move {
            let out = svc
                .sql
                .query_sql(
                    &format!("SELECT kind, glob, label, extension FROM v_file_kind_rule WHERE {filter} ORDER BY glob"),
                    vec![],
                    None,
                )
                .await
                .unwrap();
            serde_json::to_value(out.rows).unwrap()
        };
        assert_eq!(
            rules("extension = 'mine'").await,
            json!([
                ["house-rules", "RULES.md", "House rules", "mine"],
                ["house-rules", "docs/rules/**", "House rules", "mine"]
            ])
        );
        assert_eq!(
            rules("kind = 'ci' AND glob_match(glob, '.github/workflows/test.yml')").await,
            json!([["ci", ".github/workflows/**", "CI", "oxplow-foundation"]])
        );

        let agent = Actor::Agent {
            session_id: None,
            thread_id: Some(ThreadId::new(1)),
            stream_id: Some(StreamId::new(1)),
        };
        svc.commands
            .run(
                &agent,
                "oxplow.config.set",
                json!({ "key": "oxplow.files.kinds", "value": [{"kind": "generated", "glob": "gen/**"}, {"kind": "lockfile", "glob": "locks/**"}], "level": "project" }),
                false,
            )
            .await
            .unwrap();
        assert!(
            svc.event_pump
                .settle(&[FILE_KINDS], Duration::from_secs(5))
                .await
        );
        assert_eq!(
            rules("extension = 'project-settings'").await,
            json!([
                ["generated", "gen/**", null, "project-settings"],
                ["lockfile", "locks/**", null, "project-settings"]
            ])
        );
        // The corpus leaves out what the file kinds say is generated or
        // vendored: the foundation's rules and the project's own.
        let languages = svc.languages.current();
        assert!(languages.is_excluded("gen/out.rs"), "the project's rule");
        assert!(
            languages.is_excluded("src/generated/a.rs"),
            "the foundation's"
        );
        assert!(languages.is_excluded("vendor/lib/a.go"));
        assert!(
            languages.is_excluded("locks/pins.rs"),
            "a lockfile rule leaves a file out too"
        );
        assert!(!languages.is_excluded("src/main.rs"));

        svc.commands
            .run(
                &Actor::Human,
                "oxplow.extension.disable",
                json!({ "name": "mine" }),
                true,
            )
            .await
            .unwrap();
        assert_eq!(rules("extension = 'mine'").await, json!([]));
        assert_eq!(
            rules("extension = 'project-settings'")
                .await
                .as_array()
                .map(Vec::len),
            Some(2),
            "an activation leaves the project's own rows"
        );
    }

    /// an agent's `oxplow.config.set` on `generated` (not only the
    /// Settings page) reaches the snapshot captures; unsetting it lifts
    /// the exclusion again.
    #[tokio::test]
    async fn a_generated_change_reaches_the_captures() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        let agent = Actor::Agent {
            session_id: None,
            thread_id: Some(ThreadId::new(1)),
            stream_id: Some(StreamId::new(1)),
        };
        assert!(!ignores(svc, "out/bundle.js"));
        svc.commands
            .run(
                &agent,
                "oxplow.config.set",
                json!({ "key": "oxplow.generated.exclude", "value": ["out"], "level": "project" }),
                false,
            )
            .await
            .unwrap();
        assert!(
            svc.event_pump
                .settle(&[WORKSPACE_FILTER], Duration::from_secs(5))
                .await
        );
        assert!(ignores(svc, "out/bundle.js"));
        svc.commands
            .run(
                &agent,
                "oxplow.config.unset",
                json!({ "key": "oxplow.generated.exclude", "level": "project" }),
                false,
            )
            .await
            .unwrap();
        assert!(
            svc.event_pump
                .settle(&[WORKSPACE_FILTER], Duration::from_secs(5))
                .await
        );
        assert!(!ignores(svc, "out/bundle.js"));
    }

    /// P7.B6: a config change reaches the metric catalog through the pump
    /// (`config.metrics` on `config.changed`), not the in-memory bus.
    #[tokio::test]
    async fn a_metrics_change_reseeds_the_catalog_through_the_pump() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        // The project's own extension defines the metric, off by default.
        let ext = svc
            .layout
            .project_dir
            .join(".oxplow/extensions/oxplow-custom");
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(
            ext.join("extension.yaml"),
            "manifest: 2\nname: oxplow-custom\nintent:\n  purpose: test\nmetrics:\n  - { key: work.ready_now, entity: v_thread, where: \"closed_at IS NULL\", default: off }\n",
        )
        .unwrap();
        crate::test_fixtures::activate(&f.svc).await;
        let enabled = || async {
            svc.metrics
                .catalog()
                .await
                .into_iter()
                .find(|e| e.key == "work.ready_now")
                .expect("listed")
                .enabled
        };
        assert!(!enabled().await);
        crate::config_reactors::register(&svc_arc(&f));
        svc.commands
            .run(
                &Actor::Human,
                "oxplow.config.set",
                json!({ "key": "oxplow.metrics", "value": [{ "use": "work.ready_now" }], "level": "project" }),
                false,
            )
            .await
            .unwrap();
        assert!(
            svc.event_pump
                .settle(&[METRICS], Duration::from_secs(5))
                .await
        );
        // The reactor asked for a generation; the owner activates it.
        crate::test_fixtures::activate(&f.svc).await;
        assert!(enabled().await);
    }

    #[tokio::test]
    async fn extension_switches_use_the_hosts_global_directory_and_normal_precedence() {
        let f = crate::test_fixtures::services_with_thread().await;
        let key = "oxplow.extensions.oxwiki.enabled";
        for (level, enabled) in [("global", false), ("project", true), ("local", false)] {
            f.svc
                .commands
                .run(
                    &Actor::Human,
                    "oxplow.config.set",
                    json!({"key":key,"level":level,"value":enabled}),
                    false,
                )
                .await
                .unwrap();
            assert_eq!(
                f.svc
                    .extension_catalog
                    .settings(&f.svc.layout.project_dir)
                    .is_enabled("oxwiki"),
                enabled
            );
        }
        for (level, expected) in [("local", true), ("project", false)] {
            f.svc
                .commands
                .run(
                    &Actor::Human,
                    "oxplow.config.unset",
                    json!({"key":key,"level":level}),
                    false,
                )
                .await
                .unwrap();
            assert_eq!(
                f.svc
                    .extension_catalog
                    .settings(&f.svc.layout.project_dir)
                    .is_enabled("oxwiki"),
                expected
            );
        }
    }

    /// P7.B6: turning an extension off reaches whatever follows the
    /// extensions through the catalog's change signal.
    #[tokio::test]
    async fn an_extensions_change_signals_the_catalog() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        crate::config_reactors::register(&svc_arc(&f));
        let mut changes = svc.extension_catalog.changes();
        svc.commands
            .run(
                &Actor::Human,
                "oxplow.config.set",
                json!({ "key": "oxplow.extensions.oxwiki.enabled", "value": false, "level": "project" }),
                true,
            )
            .await
            .unwrap();
        assert!(
            svc.event_pump
                .settle(&[EXTENSIONS], Duration::from_secs(5))
                .await
        );
        assert!(changes.try_recv().is_ok());
    }

    fn svc_arc(f: &crate::test_fixtures::ThreadFixture) -> Arc<crate::Services> {
        f.svc.clone()
    }
}
