//! The domain settings actions (mark a file build output, choose a provider or
//! a replacement). Each writes registered keys through the one settings
//! write that `config.*` uses.

use crate::commands::ops::Op;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use oxplow_config::settings::Level;
use oxplow_config::OxplowConfig;
use oxplow_domain::{Actor, CommandError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::util::{parse, schema};
use super::{Handler, HandlerOutput};
use crate::events::EventBus;
use crate::OxplowEvent;

pub const LIST_KEYS: &str = "oxplow.config.list_keys";
pub const GET: &str = "oxplow.config.get";
pub const SET: &str = "oxplow.config.set";
pub const UNSET: &str = "oxplow.config.unset";

/// What the config commands act on.
#[derive(Clone)]
pub struct ConfigTarget {
    pub config: Arc<RwLock<OxplowConfig>>,
    pub global_dir: PathBuf,
    pub secrets: Arc<dyn oxplow_ai::secrets::SecretStore>,
    pub catalog: Option<Arc<crate::extension::extension_catalog::ExtensionCatalog>>,
    pub layout: oxplow_config::layout::Layout,
    pub events: EventBus,
    /// Settings to register beyond what the catalog declares: a caller that
    /// writes one the catalog doesn't list yet (an extension just written,
    /// not yet loaded).
    pub extra_definitions: Vec<oxplow_config::settings::SettingDefinition>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoInput {}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarkBuildOutputInput {
    /// What is build output, as a repo-relative glob (`site/out/**`,
    /// `**/dist/**`, `**/*.min.js`): `*` stays in a folder, `**` crosses
    /// folders.
    pub glob: String,
    /// Mark it build output (the default: not tracked, so out of snapshots,
    /// trees and the change views), or, `false`, take the mark off.
    #[serde(default = "mark")]
    pub build_output: bool,
}

fn mark() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChooseProviderInput {
    /// The capability (`snapshots`, `knowledge`, …).
    pub capability: String,
    /// The implementation to use; absent or blank: the default (the
    /// project's, for a personal choice).
    #[serde(default)]
    pub provider: Option<String>,
    /// `project` (the default: shared in `.oxplow/project.yaml`), `local`
    /// (just for this person, in this project) or `global` (this person's
    /// default for every project).
    #[serde(default = "project")]
    pub level: Level,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChooseReplacementInput {
    /// The core sub-component an extension replaces (`task.board`).
    pub target: String,
    /// Whose shows: an extension's name, or `oxplow` for oxplow's own.
    /// Leave it out for the default.
    #[serde(default)]
    pub whose: Option<String>,
}

fn project() -> Level {
    Level::Project
}

/// A domain action's starting value: the first set at `level` or below,
/// else the default. Editing a shared map must never copy a local override
/// into Git.
pub(super) fn inherited(
    store: &oxplow_config::settings::SettingsStore,
    key: &str,
    level: Level,
) -> Result<Option<Value>, CommandError> {
    let failed = |error: oxplow_config::settings::SettingsError| CommandError::Invalid {
        field: Some("/key".into()),
        message: error.to_string(),
    };
    let snapshot = store.snapshot().map_err(failed)?;
    for at in Level::PRECEDENCE.into_iter().skip_while(|at| *at != level) {
        if let Some(value) = snapshot.get(key, Some(at)).map_err(failed)?.value {
            return Ok(Some(value));
        }
    }
    Ok(store.definition(key).map_err(failed)?.default)
}

impl ConfigTarget {
    pub(crate) fn settings(&self) -> Result<oxplow_config::settings::SettingsStore, CommandError> {
        let extensions = self
            .catalog
            .as_ref()
            .map(|catalog| catalog.unpinned(self.layout.checkout(), "settings registry"));
        let store = crate::settings::store(
            &self.layout,
            &self.global_dir,
            self.secrets.clone(),
            extensions.as_deref().map(|v| v.as_slice()).unwrap_or(&[]),
        )
        .map_err(|e| CommandError::Failed {
            message: e.to_string(),
        })?;
        if !self.extra_definitions.is_empty() {
            let mut registry = store.registry.write().unwrap_or_else(|e| e.into_inner());
            for definition in &self.extra_definitions {
                if registry.get(&definition.key).is_none() {
                    registry
                        .register(definition.clone())
                        .map_err(|e| CommandError::Failed {
                            message: e.to_string(),
                        })?;
                }
            }
        }
        Ok(store)
    }
    pub(crate) fn refresh(&self) -> Result<(), CommandError> {
        let fresh =
            oxplow_config::load_project_config_with_global(&self.layout, Some(&self.global_dir))
                .map_err(|e| CommandError::Failed {
                    message: e.to_string(),
                })?;
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = fresh;
        self.events.emit(OxplowEvent::ConfigChanged);
        Ok(())
    }
}

pub(super) fn settings_handler(
    action: impl Fn(&Actor, Value) -> Result<HandlerOutput, CommandError> + Send + Sync + 'static,
) -> Handler {
    let action = Arc::new(action);
    Handler::External(Arc::new(move |invocation, input| {
        let action = action.clone();
        Box::pin(async move { action(invocation.actor(), input) })
    }))
}

/// The four `config.*` commands over `target`.
pub fn ops(target: ConfigTarget) -> Vec<Op> {
    let target_for_settings = target.clone();
    let mark_build_output = {
        let t = target.clone();
        Op::new(
            "config.write",
            "mark_build_output",
            schema::<MarkBuildOutputInput>(),
            true,
            settings_handler(move |actor, input| {
                let input: MarkBuildOutputInput = parse(input)?;
                let glob = input.glob.trim().trim_start_matches('/').to_string();
                if glob.is_empty() {
                    return Err(CommandError::Invalid {
                        field: Some("/glob".into()),
                        message: "name what is build output".into(),
                    });
                }
                let key = oxplow_config::core_settings::keys::FILES_KINDS;
                let settings = t.settings()?;
                // The level whose rules are in effect: the local one when it
                // sets the key (a project write would be hidden by it), else
                // the project's.
                let local = settings
                    .snapshot()
                    .and_then(|snapshot| snapshot.get(key, Some(Level::Local)))
                    .map_err(|error| CommandError::Invalid {
                        field: Some("/glob".into()),
                        message: error.to_string(),
                    })?
                    .value
                    .is_some();
                let level = if local { Level::Local } else { Level::Project };
                let mut kinds: Vec<Value> = inherited(&settings, key, level)?
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(|error| CommandError::Invalid {
                        field: Some("/glob".into()),
                        message: error.to_string(),
                    })?
                    .unwrap_or_default();
                let before = json!(kinds);
                let at = kinds.iter().position(|rule| {
                    rule["kind"] == "build-output" && rule["glob"] == glob.as_str()
                });
                match (input.build_output, at) {
                    (true, None) => kinds.push(json!({ "kind": "build-output", "glob": glob })),
                    (false, Some(i)) => {
                        kinds.remove(i);
                    }
                    // Already so: the same value, which changes nothing.
                    (true, Some(_)) | (false, None) => {}
                }
                super::settings_commands::write_edit(&t, actor, key, (before, json!(kinds)), level)
            }),
        )
    };
    let choose_provider = {
        let t = target.clone();
        Op::new(
            "config.write",
            "choose_provider",
            schema::<ChooseProviderInput>(),
            true,
            settings_handler(move |actor, input| {
                let input: ChooseProviderInput = parse(input)?;
                let capability = input.capability.trim().to_string();
                if capability.is_empty() {
                    return Err(CommandError::Invalid {
                        field: Some("/capability".into()),
                        message: "name a capability".into(),
                    });
                }
                if !oxplow_domain::capability::spec(&capability).is_some_and(|spec| spec.choosable)
                {
                    return Err(CommandError::Invalid {
                        field: Some("/capability".into()),
                        message: "name a choosable capability".into(),
                    });
                }
                let provider = input
                    .provider
                    .as_deref()
                    .map(str::trim)
                    .filter(|provider| !provider.is_empty());
                // Each capability is independent. Reset removes just this
                // scalar override and exposes its inherited choice.
                super::settings_commands::write_changes(
                    &t,
                    actor,
                    vec![(
                        oxplow_config::core_settings::active_provider_key(&capability),
                        provider.map(|provider| json!(provider)),
                    )],
                    input.level,
                )
            }),
        )
    };
    let choose_replacement = {
        let t = target;
        Op::new(
            "config.write",
            "choose_replacement",
            schema::<ChooseReplacementInput>(),
            true,
            settings_handler(move |actor, input| {
                let input: ChooseReplacementInput = parse(input)?;
                let target = input.target.trim().to_string();
                if target.is_empty() {
                    return Err(CommandError::Invalid {
                        field: Some("/target".into()),
                        message: "name the component".into(),
                    });
                }
                let mut chosen: serde_json::Map<String, Value> = inherited(
                    &t.settings()?,
                    oxplow_config::core_settings::keys::REPLACEMENTS,
                    Level::Project,
                )?
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
                let before = Value::Object(chosen.clone());
                match input
                    .whose
                    .as_deref()
                    .map(str::trim)
                    .filter(|w| !w.is_empty())
                {
                    Some(whose) => {
                        chosen.insert(target, Value::String(whose.to_string()));
                    }
                    None => {
                        chosen.remove(&target);
                    }
                }
                super::settings_commands::write_edit(
                    &t,
                    actor,
                    oxplow_config::core_settings::keys::REPLACEMENTS,
                    (before, Value::Object(chosen)),
                    Level::Project,
                )
            }),
        )
    };
    let mut ops = super::settings_commands::ops(target_for_settings);
    ops.extend([mark_build_output, choose_provider, choose_replacement]);
    ops
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{agent_policy::AgentPolicy, commands::CommandBus, event_pump::EventPump};
    use oxplow_db::{Database, SqliteEventLogStore};

    fn setup() -> (tempfile::TempDir, ConfigTarget, Arc<CommandBus>) {
        let dir = tempfile::tempdir().unwrap();
        let target = ConfigTarget {
            global_dir: dir.path().join("global"),
            secrets: Arc::new(oxplow_ai::secrets::MemorySecrets::default()),
            catalog: Some(Arc::new(
                crate::extension::extension_catalog::ExtensionCatalog::for_project(
                    &oxplow_config::layout::Layout::in_checkout(dir.path()),
                ),
            )),
            config: Arc::new(RwLock::new(
                oxplow_config::load_project_config_with_global(
                    &oxplow_config::layout::Layout::in_checkout(dir.path()),
                    None,
                )
                .unwrap(),
            )),
            layout: oxplow_config::layout::Layout::in_checkout(dir.path()),
            events: EventBus::new(),
            extra_definitions: Vec::new(),
        };
        let db = Database::in_memory();
        let log = SqliteEventLogStore::new(
            db.clone(),
            oxplow_domain::vocabulary::VocabularyHandle::core(),
        );
        let pump = Arc::new(EventPump::new(db.clone(), log.clone(), vec![]));
        let bus = Arc::new(CommandBus::new(db, log, Arc::new(AgentPolicy), pump));
        for op in ops(target.clone()) {
            bus.add_op(op).unwrap();
        }
        crate::extension::extension_commands::register_declared(&bus);
        (dir, target, bus)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn settings_levels_override_and_unset_reveals_inheritance() {
        let (dir, target, bus) = setup();
        let key = "oxplow.snapshots.retentionDays";
        for (level, value) in [("global", 20), ("project", 10), ("local", 3)] {
            bus.run(
                &Actor::Human,
                SET,
                json!({"key":key,"value":value,"level":level}),
                false,
            )
            .await
            .unwrap();
        }
        assert_eq!(target.config.read().unwrap().snapshot_retention_days, 3);
        let read = bus
            .run(&Actor::Human, GET, json!({"key":key}), false)
            .await
            .unwrap();
        assert_eq!(read.result["value"], 3);
        assert_eq!(read.result["origin"], "local");
        bus.run(
            &Actor::Human,
            UNSET,
            json!({"key":key,"level":"local"}),
            false,
        )
        .await
        .unwrap();
        assert_eq!(target.config.read().unwrap().snapshot_retention_days, 10);
        let project = std::fs::read_to_string(dir.path().join(".oxplow/project.yaml")).unwrap();
        assert!(project.contains("oxplow.snapshots.retentionDays: 10"));
        assert!(dir.path().join("global/global.yaml").exists());
        assert!(!dir.path().join(".oxplow/personal.yaml").exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn settings_require_a_level_and_reject_invalid_values_before_storage() {
        let (dir, target, bus) = setup();
        for input in [
            json!({"key":"oxplow.snapshots.retentionDays","value":5}),
            json!({"key":"snapshotRetentionDays","value":5,"level":"project"}),
            json!({"key":"oxplow.snapshots.retentionDays","value":"soon","level":"project"}),
            json!({"key":"oxplow.agents","value":[],"level":"project"}),
        ] {
            assert!(bus.run(&Actor::Human, SET, input, false).await.is_err());
        }
        assert!(!dir.path().join(".oxplow/project.yaml").exists());
        assert_eq!(target.config.read().unwrap().snapshot_retention_days, 7);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn higher_overrides_cannot_hide_invalid_shared_writes() {
        let (_dir, target, bus) = setup();
        let key = "oxplow.replacements";
        let store = target.settings().unwrap();
        store
            .set(key, json!({"task.board":"oxplow"}), Level::Local)
            .unwrap();
        target.refresh().unwrap();
        for (level, label) in [(Level::Project, "project"), (Level::Global, "global")] {
            // This object passes the registry's string-map schema; the
            // typed capability rules must reject it before any file change.
            assert!(bus
                .run(
                    &Actor::Human,
                    SET,
                    json!({"key":key,"value":{"unknown.target":"invalid"},"level":label}),
                    false
                )
                .await
                .is_err());
            assert!(store
                .snapshot()
                .and_then(|snapshot| snapshot.get(key, Some(level)))
                .unwrap()
                .value
                .is_none());
            // Convenience domain actions share the same preflight path.
            assert!(bus
                .run(
                    &Actor::Human,
                    "oxplow.replacement.choose",
                    json!({"target":"unknown.target","whose":"invalid"}),
                    false
                )
                .await
                .is_err());
            assert!(store
                .snapshot()
                .and_then(|snapshot| snapshot.get(key, Some(level)))
                .unwrap()
                .value
                .is_none());
        }
        assert_eq!(
            store
                .snapshot()
                .and_then(|snapshot| snapshot.get(key, Some(Level::Local)))
                .unwrap()
                .value,
            Some(json!({"task.board":"oxplow"}))
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn settings_whole_maps_replace_and_canonical_undo_restores_the_layer() {
        let (_, target, bus) = setup();
        let key = "oxplow.replacements";
        bus.run(
            &Actor::Human,
            SET,
            json!({"key":key,"value":{"task.board":"oxplow"},"level":"global"}),
            false,
        )
        .await
        .unwrap();
        let out = bus
            .run(
                &Actor::Human,
                SET,
                json!({"key":key,"value":{},"level":"local"}),
                false,
            )
            .await
            .unwrap();
        assert!(target.config.read().unwrap().replacements.is_empty());
        let inverse = out.inverse.unwrap();
        assert_eq!(inverse.input["level"], "local");
        bus.run(&Actor::Human, &inverse.name, inverse.input, false)
            .await
            .unwrap();
        assert!(target
            .config
            .read()
            .unwrap()
            .replacements
            .contains_key("task.board"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_write_that_would_expose_an_invalid_value_is_refused_before_the_file_changes() {
        let (dir, target, bus) = setup();
        let key = "oxplow.snapshots.retentionDays";
        std::fs::create_dir_all(dir.path().join(".oxplow")).unwrap();
        // A hand-edited shared value no setting accepts, hidden by a local one.
        std::fs::write(
            dir.path().join(".oxplow/project.yaml"),
            format!("{key}: soon\n"),
        )
        .unwrap();
        std::fs::write(dir.path().join(".oxplow/local.yaml"), format!("{key}: 3\n")).unwrap();
        target.refresh().unwrap();
        let local = std::fs::read_to_string(dir.path().join(".oxplow/local.yaml")).unwrap();
        let refused = bus
            .run(
                &Actor::Human,
                UNSET,
                json!({"key":key,"level":"local"}),
                false,
            )
            .await;
        assert!(
            matches!(refused, Err(ref e) if e.to_string().contains(key)),
            "{refused:?}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".oxplow/local.yaml")).unwrap(),
            local
        );
        assert_eq!(target.config.read().unwrap().snapshot_retention_days, 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn files_that_already_fail_to_load_can_be_repaired_one_key_at_a_time() {
        let (dir, _target, bus) = setup();
        std::fs::create_dir_all(dir.path().join(".oxplow")).unwrap();
        // Two hand-edited values no setting accepts.
        std::fs::write(
            dir.path().join(".oxplow/project.yaml"),
            "oxplow.snapshots.retentionDays: soon\noxplow.metrics.retentionDays: later\n",
        )
        .unwrap();
        let first = bus
            .run(
                &Actor::Human,
                SET,
                json!({"key":"oxplow.snapshots.retentionDays","value":5,"level":"project"}),
                false,
            )
            .await
            .unwrap();
        // Written; the project still doesn't load, and the answer says why.
        assert_eq!(first.result["changed"], true);
        assert_eq!(first.result["loads"], false);
        assert!(first.result["problem"]
            .as_str()
            .unwrap()
            .contains("oxplow.metrics.retentionDays"));
        let second = bus
            .run(
                &Actor::Human,
                SET,
                json!({"key":"oxplow.metrics.retentionDays","value":30,"level":"project"}),
                false,
            )
            .await
            .unwrap();
        assert_eq!(second.result["loads"], true);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_value_names_the_field_and_the_reason() {
        let (_dir, _target, bus) = setup();
        let refused = bus
            .run(
                &Actor::Human,
                SET,
                json!({"key":"oxplow.testing.testPaths","value":["dist", 7],"level":"project"}),
                false,
            )
            .await
            .unwrap_err();
        match refused {
            CommandError::Invalid { field, message } => {
                assert_eq!(field.as_deref(), Some("/value/1"));
                assert!(message.contains("`/1` must be a string"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn writing_the_stored_value_again_changes_nothing() {
        let (_dir, _target, bus) = setup();
        let set = json!({"key":"oxplow.snapshots.retentionDays","value":9,"level":"project"});
        let first = bus
            .run(&Actor::Human, SET, set.clone(), false)
            .await
            .unwrap();
        assert_eq!(first.result["changed"], true);
        let again = bus.run(&Actor::Human, SET, set, false).await.unwrap();
        assert_eq!(again.result["changed"], false);
        assert!(again.inverse.is_none());
        // A domain action answers the same way as the generic write.
        let mark = json!({"glob":"dist/**"});
        let first = bus
            .run(
                &Actor::Human,
                "oxplow.file.mark_build_output",
                mark.clone(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(first.result["level"], "project");
        let again = bus
            .run(&Actor::Human, "oxplow.file.mark_build_output", mark, false)
            .await
            .unwrap();
        assert_eq!(again.result["changed"], false);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_settings_share_the_api_without_plaintext_or_run_values() {
        let (dir, target, bus) = setup();
        bus.run(&Actor::Human, SET, json!({"key":"oxplow.ai.openai.baseUrl","value":"https://example.test/v1","level":"project"}), false).await.unwrap();
        let key = crate::ai_service::provider_key_setting("openai");
        let marker = "fixture-sensitive-token";
        let out = bus
            .run(
                &Actor::Human,
                SET,
                json!({"key":key,"value":marker,"level":"local"}),
                false,
            )
            .await
            .unwrap();
        assert!(out.inverse.is_none());
        let read = bus
            .run(&Actor::Human, GET, json!({"key":key}), false)
            .await
            .unwrap();
        assert_eq!(read.result["value"], json!(null));
        assert_eq!(read.result["isSet"], true);
        assert_eq!(read.result["origin"], "local");
        let secret = target
            .settings()
            .unwrap()
            .snapshot()
            .unwrap()
            .row(&key)
            .unwrap()
            .setting;
        assert!(secret.is_set && secret.value.is_none());
        for path in [
            dir.path().join(".oxplow/project.yaml"),
            dir.path().join(".oxplow/local.yaml"),
            dir.path().join("global/global.yaml"),
        ] {
            assert!(!std::fs::read_to_string(path)
                .unwrap_or_default()
                .contains(marker));
        }
        let command_runs = bus.db.read(|conn| {
            let mut stmt = conn.prepare("SELECT coalesce(input_json,'') || coalesce(result_json,'') || coalesce(inverse_json,'') FROM command_run").map_err(oxplow_db::map_sql_err)?;
            let rows = stmt.query_map([], |row| row.get::<_,String>(0)).map_err(oxplow_db::map_sql_err)?;
            rows.collect::<Result<Vec<_>,_>>().map_err(oxplow_db::map_sql_err)
        }).await.unwrap();
        assert!(command_runs.iter().all(|row| !row.contains(marker)));
        // Changing a destination cannot carry an existing token to that host.
        bus.run(&Actor::Human, SET, json!({"key":"oxplow.ai.openai.baseUrl","value":"https://other.test/v1","level":"project"}), false).await.unwrap();
        assert!(bus
            .run(&Actor::Human, GET, json!({"key":key}), false)
            .await
            .is_err());
        bus.run(
            &Actor::Human,
            SET,
            json!({"key":key,"value":"rotated-fixture-token","level":"local"}),
            false,
        )
        .await
        .unwrap();
        let rotated = bus
            .run(&Actor::Human, GET, json!({"key":key}), false)
            .await
            .unwrap();
        assert_eq!(rotated.result["isSet"], true);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn project_map_actions_do_not_copy_local_overrides() {
        let (_dir, target, bus) = setup();
        let store = target.settings().unwrap();
        let key = "oxplow.replacements";
        for (level, value) in [
            (Level::Global, json!({"task.board":"global_view"})),
            (Level::Project, json!({"task.list":"project_view"})),
            (Level::Local, json!({"task.detail":"local_view"})),
        ] {
            store.set(key, value, level).unwrap();
        }
        target.refresh().unwrap();
        assert_eq!(
            inherited(&store, key, Level::Global).unwrap(),
            Some(json!({"task.board":"global_view"}))
        );
        assert_eq!(
            inherited(&store, key, Level::Project).unwrap(),
            Some(json!({"task.list":"project_view"}))
        );
        assert_eq!(
            inherited(&store, key, Level::Local).unwrap(),
            Some(json!({"task.detail":"local_view"}))
        );
        bus.run(
            &Actor::Human,
            "oxplow.replacement.choose",
            json!({"target":"task.board","whose":"project_new"}),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            store
                .snapshot()
                .and_then(|snapshot| snapshot.get(key, Some(Level::Project)))
                .unwrap()
                .value,
            Some(json!({"task.list":"project_view","task.board":"project_new"}))
        );
        assert_eq!(
            store
                .snapshot()
                .and_then(|snapshot| snapshot.get(key, Some(Level::Local)))
                .unwrap()
                .value,
            Some(json!({"task.detail":"local_view"}))
        );
        // Clearing an inherited final entry masks it with an empty map.
        store.unset(key, Level::Project).unwrap();
        bus.run(
            &Actor::Human,
            "oxplow.replacement.choose",
            json!({"target":"task.board"}),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            store
                .snapshot()
                .and_then(|snapshot| snapshot.get(key, Some(Level::Project)))
                .unwrap()
                .value,
            Some(json!({}))
        );
    }

    /// Mark as Build Output writes the level whose `oxplow.files.kinds` is in
    /// effect: the project's (inherited rules copied there), or the local
    /// one when it sets the key, which would otherwise hide the mark.
    /// Unmarking takes only that rule off; other levels are untouched.
    #[tokio::test(flavor = "multi_thread")]
    async fn build_output_actions_change_the_effective_file_kinds() {
        let (_dir, target, bus) = setup();
        let store = target.settings().unwrap();
        let key = "oxplow.files.kinds";
        let at = |level| {
            store
                .snapshot()
                .and_then(|snapshot| snapshot.get(key, Some(level)))
                .unwrap()
                .value
        };
        let mark = |glob: &'static str, on: bool| {
            let bus = bus.clone();
            async move {
                bus.run(
                    &Actor::Human,
                    "oxplow.file.mark_build_output",
                    json!({"glob": glob, "build_output": on}),
                    false,
                )
                .await
                .unwrap();
            }
        };
        store
            .set(key, json!([{"kind": "ci", "glob": "ci/**"}]), Level::Global)
            .unwrap();
        target.refresh().unwrap();
        mark("dist/**", true).await;
        assert_eq!(
            at(Level::Project),
            Some(
                json!([{"kind": "ci", "glob": "ci/**"}, {"kind": "build-output", "glob": "dist/**"}])
            )
        );
        mark("dist/**", false).await;
        assert_eq!(
            at(Level::Project),
            Some(json!([{"kind": "ci", "glob": "ci/**"}]))
        );

        store
            .set(
                key,
                json!([{"kind": "build-output", "glob": "private/**"}]),
                Level::Local,
            )
            .unwrap();
        target.refresh().unwrap();
        mark("out/**", true).await;
        assert_eq!(
            at(Level::Local),
            Some(
                json!([{"kind": "build-output", "glob": "private/**"}, {"kind": "build-output", "glob": "out/**"}])
            ),
            "the local level is in effect"
        );
        assert_eq!(
            at(Level::Project),
            Some(json!([{"kind": "ci", "glob": "ci/**"}]))
        );
    }

    /// An undo takes back what its run changed in a list or a map, and
    /// keeps what was changed since.
    #[tokio::test(flavor = "multi_thread")]
    async fn undoing_one_mark_or_choice_keeps_the_later_ones() {
        let (_dir, target, bus) = setup();
        let at = |key: &str| {
            let store = target.settings().unwrap();
            let snapshot = store.snapshot().unwrap();
            snapshot.get(key, Some(Level::Project)).unwrap().value
        };
        let run = |name: &'static str, input: Value| {
            let bus = bus.clone();
            async move {
                let out = bus.run(&Actor::Human, name, input, false).await.unwrap();
                out.inverse.unwrap()
            }
        };
        let undo = |inverse: oxplow_domain::CommandCall| {
            let bus = bus.clone();
            async move {
                bus.run(&Actor::Human, &inverse.name, inverse.input, false)
                    .await
                    .unwrap()
            }
        };
        let kinds = "oxplow.files.kinds";
        let mark = "oxplow.file.mark_build_output";
        let rule = |glob: &str| json!({ "kind": "build-output", "glob": glob });

        let first = run(mark, json!({ "glob": "dist/**" })).await;
        run(mark, json!({ "glob": "site/**" })).await;
        undo(first).await;
        assert_eq!(at(kinds), Some(json!([rule("site/**")])));

        // With each taken back, whatever the order, nothing is set.
        let site = run(mark, json!({ "glob": "site/**", "build_output": false })).await;
        undo(site).await;
        let first = run(mark, json!({ "glob": "site/**", "build_output": false })).await;
        assert_eq!(at(kinds), Some(json!([])));
        undo(first).await;
        bus.run(
            &Actor::Human,
            "oxplow.config.unset",
            json!({ "key": kinds, "level": "project" }),
            false,
        )
        .await
        .unwrap();
        let first = run(mark, json!({ "glob": "dist/**" })).await;
        let second = run(mark, json!({ "glob": "site/**" })).await;
        undo(first).await;
        undo(second).await;
        assert_eq!(at(kinds), None);
        run(mark, json!({ "glob": "site/**" })).await;

        // Taken off and put back, a rule is where it was.
        run(mark, json!({ "glob": "z/**" })).await;
        let off = run(mark, json!({ "glob": "site/**", "build_output": false })).await;
        run(mark, json!({ "glob": "y/**" })).await;
        undo(off).await;
        assert_eq!(
            at(kinds),
            Some(json!([rule("site/**"), rule("z/**"), rule("y/**")]))
        );

        // With nothing changed since, the level is as it was: not set.
        let map = "oxplow.replacements";
        let choose = "oxplow.replacement.choose";
        let board = run(choose, json!({ "target": "task.board", "whose": "a" })).await;
        undo(board).await;
        assert_eq!(at(map), None);
        let board = run(choose, json!({ "target": "task.board", "whose": "a" })).await;
        run(choose, json!({ "target": "task.list", "whose": "b" })).await;
        undo(board).await;
        assert_eq!(at(map), Some(json!({ "task.list": "b" })));
    }

    #[tokio::test]
    async fn domain_settings_complete_external_writes_before_reporting_success() {
        let (dir, target, _) = setup();
        let run =
            oxplow_domain::run::RunContext::core(Actor::Human, oxplow_domain::run::Mode::External);
        let op = ops(target)
            .into_iter()
            .find(|op| op.name == "mark_build_output")
            .unwrap();
        let Handler::External(handler) = op.handler else {
            panic!("settings writes must run outside the database transaction")
        };
        let invocation = super::super::Invocation {
            run,
            idempotency_key: None,
            confirmed: true,
        };
        let first = handler(invocation.clone(), json!({"glob":"dist/**"}))
            .await
            .unwrap();
        assert!(first.after_commit.is_none());
        assert!(first.inverse.is_some());
        let path = dir.path().join(".oxplow/project.yaml");
        let before = std::fs::read_to_string(&path).unwrap();
        assert!(before.contains("oxplow.files.kinds:"));
        let second = handler(invocation, json!({"glob":"dist/**"}))
            .await
            .unwrap();
        assert_eq!(second.result["changed"], false);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }
}
