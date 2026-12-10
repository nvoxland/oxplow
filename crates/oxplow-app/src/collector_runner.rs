//! Running collectors (P7.B3): exec, coercion, storage, the run's record.
//!
//! An `exec` collector is a program an extension ships. It runs from its
//! extension's deployment, under the `process` permission the person
//! approved when they deployed it (`.context/extensions-permissions.md`
//! "Permissions"), and reaches only the hosts and secrets its
//! permissions name. The entry runs with a scrubbed
//! environment (PATH, HOME, the declared `env` names, its declared
//! `credentials` from the keychain, OXPLOW_* context) and must print `{"entities": {"<name>": [ {col: value, …}, … ]}}`.
//!
//! A `starlark` / `jaq` collector is *derived*: its script gets the rows of
//! its read-only SQL `input` as `{"rows": [...]}` and returns the same
//! shape, in the collector sandbox (no files, network, env or secrets);
//! one that asks a model needs the `ai` permission.
//!
//! With `sync: upsert` the output may also carry
//! `"deleted": {"<name>": [key, …]}`; rows update by key and an entity the
//! run doesn't mention is left alone.
//!
//! A run commits its rows, its `collector_run` row and its
//! `collector.synced@1` event in one transaction; a failed run records
//! the failure the same way. See `.context/semantic-layer.md` →
//! "Collectors".

use oxplow_domain::events::EventView;
use oxplow_domain::grant::{Decision, Need};
use oxplow_domain::run::{Budget, Mode, RunContext};
use oxplow_domain::vocabulary::VocabularyHandle;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use oxplow_ai::secrets::SecretStore;
use oxplow_config::collectors::{
    CollectorRuntime, CollectorSpec, CollectorSync, ColumnType, EntityDecl, Trigger,
};
use oxplow_db::{
    CollectorObservation, CollectorRun, EntityTable, EntityWrite, SqlCell, SqliteCollectorStore,
    StoredType,
};
use oxplow_domain::events::schema::{CollectorSynced, CollectorSyncedV2};
use oxplow_domain::{DomainError, Envelope, StoredEvent};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How long a collector may run.
pub const COLLECTOR_TIMEOUT: Duration = Duration::from_secs(120);
/// Largest stdout a collector may produce.
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;

/// Outcome of one run, as reported to the UI / agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CollectorRunReport {
    pub owner: String,
    pub id: String,
    /// An entity collector's rows per entity after the run.
    #[specta(type = BTreeMap<String, oxplow_domain::JsNumber>)]
    pub row_counts: BTreeMap<String, i64>,
    /// A fact collector's facts recorded.
    #[specta(type = oxplow_domain::JsNumber)]
    pub facts: i64,
    /// What a run skipped and why: shared-model rows it quarantined, each
    /// naming the row and column.
    #[serde(default)]
    pub problems: Vec<String>,
}

/// A declared collector with its last run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CollectorListing {
    /// The extension that declares it.
    pub owner: String,
    pub spec: CollectorSpec,
    pub run: Option<CollectorRun>,
    /// Whether this OS enforces the collector's `network` list.
    pub network_enforced: bool,
    /// Each declared credential and whether it has a value (never the value).
    pub credentials: Vec<CredentialStatus>,
    /// Why failures disabled it on this machine, when they did (P7.C2).
    pub disabled: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CredentialStatus {
    pub name: String,
    pub set: bool,
}

/// Where collectors live and what running them needs.
pub struct Collectors<'a> {
    /// The worktree whose `.oxplow/extensions/` declares them.
    pub root: &'a Path,
    /// This project's key ([`project_key`]): credentials are scoped by it.
    pub project: String,
    pub store: &'a SqliteCollectorStore,
    /// What a run commits its rows, run state and event through.
    pub db: oxplow_db::Database,
    pub vocabulary: VocabularyHandle,
    /// Where credential values are kept (the OS keychain in the app).
    pub secrets: Arc<dyn SecretStore>,
    pub global: &'a Path,
    /// What a derived collector's `input` is read through.
    pub layer: crate::sql_gateway::SqlGateway,
    /// The loaded-extensions cache (`Services.extension_catalog`).
    pub catalog: &'a Arc<crate::extension::extension_catalog::ExtensionCatalog>,
    /// What a derived collector's `ai_*` builtins ask (recorded computations).
    pub ai: std::sync::Arc<crate::ai_compute::AiCompute>,
    /// Where a script that reads the tree (`tree.read`) reads it; `None`
    /// in tests that read none.
    pub trees: Option<std::sync::Arc<dyn crate::services::TreeSource>>,
    /// Where `change_diff` (`tree.read`) reads a change's lines; `None`
    /// in tests that read none.
    pub changes: Option<std::sync::Arc<dyn oxplow_script::ChangeDiffSource>>,
    /// The shared models a run's `models` / `fields` output writes.
    pub models: crate::models::Models,
    /// What a script's parsing builtins parse with.
    pub languages: crate::extension::language_set::LanguagesHandle,
}

/// The worktree whose `.oxplow/extensions/` declares the collectors: the
/// primary one.
pub async fn primary_root(worktrees: &crate::worktrees::WorktreeRouter) -> PathBuf {
    worktrees.resolve(None).await.into_local_path()
}

/// What listing the declared collectors reads: the catalog, the stored
/// runs and the keychain (whether a credential is set, never its value).
pub struct Listing<'a> {
    pub root: &'a Path,
    pub project: &'a str,
    pub store: &'a SqliteCollectorStore,
    pub db: oxplow_db::Database,
    pub vocabulary: VocabularyHandle,
    pub secrets: Arc<dyn SecretStore>,
    pub global: &'a Path,
    pub catalog: &'a Arc<crate::extension::extension_catalog::ExtensionCatalog>,
}

impl Collectors<'_> {
    /// The part of these a listing reads.
    pub fn listing(&self) -> Listing<'_> {
        Listing {
            root: self.root,
            project: &self.project,
            store: self.store,
            db: self.db.clone(),
            vocabulary: self.vocabulary.clone(),
            secrets: self.secrets.clone(),
            global: self.global,
            catalog: self.catalog,
        }
    }
}

impl<'a> Collectors<'a> {
    pub fn of(svc: &'a crate::Services, root: &'a Path) -> Self {
        Collectors {
            root,
            project: project_key(&svc.layout.project_dir),
            store: &svc.collector_store,
            db: svc.db.clone(),
            vocabulary: svc.event_log_store.vocabulary().clone(),
            secrets: svc.secrets.clone(),
            global: &svc.global_config_dir,
            layer: svc.sql.clone(),
            catalog: &svc.extension_catalog,
            ai: svc.ai_compute.clone(),
            trees: Some(crate::revision_tree::RevisionTrees::new(
                std::sync::Arc::new(svc.metrics.clone()),
                svc.trees.clone(),
                svc.worktrees.clone(),
            )),
            changes: Some(svc.change_diffs.clone()),
            models: svc.models.clone(),
            languages: svc.languages.clone(),
        }
    }
}

/// A short stable key for a project (its canonical path, hashed): what
/// credentials are scoped by, so a same-named extension in another repo
/// can't read this one's. Every worktree of the project shares it.
pub fn project_key(project_dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    let canon = project_dir
        .canonicalize()
        .unwrap_or_else(|_| project_dir.to_path_buf());
    hex::encode(Sha256::digest(canon.to_string_lossy().as_bytes()))[..16].to_string()
}

/// Keychain account for an extension's credential. Scoped by project and
/// extension, so neither another repo nor another extension can read it by
/// declaring the same name.
/// The keychain account of a provider instance's credential `name`: an
/// instance's own, so two instances of one provider (two workspaces) hold
/// two keys. `scope` is the project's key for a project's instance, or
/// `global` for the person's (one value for every project).
pub fn instance_credential_account(
    scope: &str,
    extension: &str,
    instance_id: &str,
    name: &str,
) -> String {
    format!("instance:{scope}:{extension}/{instance_id}:{name}")
}

/// Read the same registered secret used by generic config.get/set/unset.
pub(crate) fn credential_value(
    ctx: &Collectors<'_>,
    namespace: &str,
    name: &str,
) -> Result<Option<String>, DomainError> {
    let extensions = ctx
        .catalog
        .unpinned(ctx.root, "collector credential settings");
    let project = &ctx.catalog.project_of(ctx.root);
    let store = crate::settings::store(project, ctx.global, ctx.secrets.clone(), &extensions)
        .map_err(|_| DomainError::Storage("collector settings unavailable".into()))?;
    let key = crate::extension::extension_settings::credential_key(namespace, name);
    let setting = store
        .snapshot()
        .and_then(|snapshot| snapshot.get(&key, None))
        .map_err(|_| DomainError::Storage("collector credential unavailable".into()))?;
    setting
        .value
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| DomainError::Storage("invalid collector credential".into()))
        })
        .transpose()
}

pub(crate) fn credential_is_set(
    ctx: &Collectors<'_>,
    namespace: &str,
    name: &str,
) -> Result<bool, DomainError> {
    let extensions = ctx
        .catalog
        .unpinned(ctx.root, "collector credential presence");
    let store = crate::settings::store(
        &ctx.catalog.project_of(ctx.root),
        ctx.global,
        ctx.secrets.clone(),
        &extensions,
    )
    .map_err(|_| DomainError::Storage("collector settings unavailable".into()))?;
    let key = crate::extension::extension_settings::credential_key(namespace, name);
    store
        .snapshot()
        .and_then(|snapshot| snapshot.inspect(&key, None))
        .map(|setting| setting.is_set)
        .map_err(|_| DomainError::Storage("collector credential unavailable".into()))
}

/// Set (or with `None`, clear) a credential some collector of `extension`
/// declares (a provider's are its instances':
/// `ProviderRegistry::set_credential`). For the person, from the UI;
/// agents can't reach this.
pub fn set_credential(
    ctx: &Collectors<'_>,
    namespace: &str,
    name: &str,
    value: Option<&str>,
) -> Result<(), DomainError> {
    // Credentials are the namespace's: any of its extensions' collectors
    // may declare one.
    let extensions = ctx.catalog.unpinned(
        ctx.root,
        "a collector is found on its declaration; its run pins",
    );
    let in_namespace: Vec<_> = extensions
        .iter()
        .filter(|e| e.namespace == namespace)
        .collect();
    if in_namespace.is_empty() {
        return Err(DomainError::NotFound);
    }
    let declared = in_namespace
        .iter()
        .flat_map(|e| e.collectors.iter())
        .flat_map(|s| s.credentials.iter())
        .any(|c| c == name);
    if !declared {
        return Err(DomainError::Invalid(format!(
            "no collector in `{namespace}` declares a credential named `{name}`"
        )));
    }
    let project = &ctx.catalog.project_of(ctx.root);
    let store = crate::settings::store(project, ctx.global, ctx.secrets.clone(), &extensions)
        .map_err(|_| DomainError::Storage("collector settings unavailable".into()))?;
    let key = crate::extension::extension_settings::credential_key(namespace, name);
    let level = oxplow_config::settings::Level::Local;
    match value.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => store.set(&key, serde_json::json!(value), level),
        None => store.unset(&key, level),
    }
    .map_err(|_| DomainError::Storage("collector credential could not be saved".into()))
}

/// Every declared collector under `root`, with its last run.
pub async fn list_collectors(ctx: &Collectors<'_>) -> Result<Vec<CollectorListing>, DomainError> {
    list_with(&ctx.listing()).await
}

/// [`list_collectors`] over just what a listing reads.
pub async fn list_with(ctx: &Listing<'_>) -> Result<Vec<CollectorListing>, DomainError> {
    let runs = ctx.store.list_runs().await?;
    let health =
        crate::contribution_health::ContributionHealth::new(ctx.db.clone(), ctx.vocabulary.clone());
    let mut out = Vec::new();
    let extensions = ctx.catalog.unpinned(ctx.root, "collector listing settings");
    let settings = crate::settings::store(
        &ctx.catalog.project_of(ctx.root),
        ctx.global,
        ctx.secrets.clone(),
        &extensions,
    )
    .map_err(|_| DomainError::Storage("collector settings unavailable".into()))?
    // A settings file that can't be read hides only the credentials' state.
    .snapshot()
    .ok();
    for ext in extensions.iter().cloned() {
        for spec in ext.collectors.clone() {
            let run = runs
                .iter()
                .find(|r| r.owner == ext.name && r.id == spec.id)
                .cloned();
            let credentials = spec
                .credentials
                .iter()
                .map(|name| CredentialStatus {
                    name: name.clone(),
                    set: settings.as_ref().is_some_and(|settings| {
                        settings
                            .inspect(
                                &crate::extension::extension_settings::credential_key(
                                    &ext.namespace,
                                    name,
                                ),
                                None,
                            )
                            .is_ok_and(|setting| setting.is_set)
                    }),
                })
                .collect();
            let disabled = health
                .disabled_reason(&contribution_key(&ext.namespace, &spec.id))
                .await?;
            out.push(CollectorListing {
                owner: ext.namespace.clone(),
                disabled,
                spec,
                run,
                network_enforced: crate::net_sandbox::enforced(),
                credentials,
            });
        }
    }
    Ok(out)
}

/// Collectors the scheduler should run now: not disabled
/// `every` collectors that never ran or last ran at least their interval
/// before `now_ms`.
pub fn due_collectors(listings: &[CollectorListing], now_ms: i64) -> Vec<(String, String)> {
    listings
        .iter()
        .filter(|l| {
            scheduled_every_ms(l)
                .is_some_and(|every| last_run_ms(l).is_none_or(|last| now_ms - last >= every))
        })
        .map(|l| (l.owner.clone(), l.spec.id.clone()))
        .collect()
}

/// Its interval, when the schedule runs it: not disabled, `every:`.
fn scheduled_every_ms(l: &CollectorListing) -> Option<i64> {
    match l.spec.trigger {
        Trigger::Every { minutes } if l.disabled.is_none() => Some(i64::from(minutes) * 60_000),
        _ => None,
    }
}

fn last_run_ms(l: &CollectorListing) -> Option<i64> {
    l.run.as_ref().and_then(|s| {
        oxplow_domain::Timestamp::parse(&s.last_run_at)
            .ok()
            .map(|t| t.unix_ms())
    })
}

/// Run every due collector (see [`due_collectors`]) from the primary
/// worktree, each as the `oxplow.collector.sync` command run by the system — so a
/// scheduled run is audited and logs `command.executed` like one from the
/// UI, a page action or MCP. Unapproved collectors never run here: the
/// command refuses them. Returns what it ran; a failed run
/// is logged and the rest still run.
pub async fn run_due_collectors(state: &crate::Services) -> Vec<(String, String)> {
    // No pin: each run is a command, and holds a generation only for what
    // it reads.

    let root = state.worktrees.resolve(None).await.into_local_path();
    let Ok(listings) = list_collectors(&Collectors::of(state, &root)).await else {
        return vec![];
    };
    let now = oxplow_domain::Timestamp::now().unix_ms();
    let due = due_collectors(&listings, now);
    // When each is next due, so one that misses its run reads unfresh.
    let plans = listings
        .iter()
        .map(|l| {
            let due = scheduled_every_ms(l)
                .map(|every| crate::contribution_health::next_due_ms(last_run_ms(l), every, now));
            (contribution_key(&l.owner, &l.spec.id), due)
        })
        .collect();
    let health = crate::contribution_health::ContributionHealth::new(
        state.db.clone(),
        state.vocabulary.clone(),
    );
    if let Err(e) = health.set_next_due(plans).await {
        tracing::warn!(error = ?e, "recording the collectors' next due times failed");
    }
    for (owner, id) in &due {
        let input = serde_json::json!({
            "collector": format!("{owner}/{id}"),
        });
        if let Err(e) = state
            .commands
            .run(&oxplow_domain::Actor::System, SYNC, input, false)
            .await
        {
            tracing::warn!(%owner, %id, error = ?e, "scheduled collector run failed");
        }
    }
    due
}

/// Background loop: once a minute, [`run_due_collectors`].
pub fn spawn_scheduler(state: &std::sync::Arc<crate::Services>) {
    // The first waits 30 s, to stay out of boot's way.
    state.spawn_every(
        Duration::from_secs(30),
        Duration::from_secs(60),
        |state| async move {
            run_due_collectors(&state).await;
        },
    );
}

/// A program or script collector's entry (`parse_collectors` requires one
/// for every runtime but `read`, which never gets here).
fn entry_of(spec: &CollectorSpec) -> &str {
    spec.entry.as_deref().unwrap_or_default()
}

/// How an exec collector may reach the network.
#[derive(Debug, Clone)]
pub enum Egress {
    /// Unrestricted: an OS without enforcement, and tests of exec itself.
    Open,
    /// Under `sandbox-exec`, out only through the egress proxy these
    /// variables point at (see `net_sandbox`).
    Sandboxed { proxy_env: Vec<(String, String)> },
}

/// What a collector run returns: rows per entity, and (with `sync: upsert`)
/// the keys to remove per entity.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptOutput {
    #[serde(default)]
    pub entities: BTreeMap<String, Vec<serde_json::Value>>,
    #[serde(default)]
    pub deleted: BTreeMap<String, Vec<serde_json::Value>>,
    /// Events of its extension's own declared types to log with the run
    /// (P9.D2): an observation worth reacting to ("a pull request
    /// merged"), not a way to act — see [`plan_events`].
    #[serde(default)]
    pub events: Vec<crate::extension::extension_commands::ComposedEvent>,
    /// Writes to shared models its extension fills (`.context/models.md`
    /// "The output"), applied with its rows.
    #[serde(default)]
    pub models: Vec<crate::models::ModelOutput>,
    /// Its extension's fields on items of a shared model.
    #[serde(default)]
    pub fields: Vec<crate::models::FieldsOutput>,
    /// The checkpoint the next run gets as `cursor`.
    #[serde(default)]
    pub cursor: Option<serde_json::Value>,
    /// What the script skipped and why (a file it couldn't read): reported
    /// with the run beside the rows the models quarantined.
    #[serde(default)]
    pub problems: Vec<String>,
}

impl ScriptOutput {
    /// Parse and check against the declaration: only declared entities,
    /// and tombstones only for an upsert collector.
    fn parse(spec: &CollectorSpec, value: serde_json::Value) -> Result<Self, String> {
        let out: ScriptOutput = serde_json::from_value(value).map_err(|e| {
            format!(
                "collector `{}` must return JSON like {{\"entities\": {{\"<name>\": [...]}}}}: {e}",
                spec.id
            )
        })?;
        if let Some(unknown) = out
            .entities
            .keys()
            .chain(out.deleted.keys())
            .find(|k| !spec.entities.iter().any(|e| &e.name == *k))
        {
            return Err(format!(
                "collector `{}` returned undeclared entity `{unknown}`",
                spec.id
            ));
        }
        if !out.deleted.is_empty() && spec.sync != CollectorSync::Upsert {
            return Err(format!(
                "collector `{}` returned `deleted`, which needs `sync: upsert`",
                spec.id
            ));
        }
        Ok(out)
    }
}

/// Run the entry and return its raw rows per entity.
pub fn exec_collector(
    ext_dir: &Path,
    spec: &CollectorSpec,
    host_env: &dyn Fn(&str) -> Option<String>,
    credentials: &BTreeMap<String, String>,
    run: &RunContext,
    egress: &Egress,
    input: &serde_json::Value,
) -> Result<ScriptOutput, String> {
    run.check_authority()?;
    let bytes = serde_json::to_vec(input).map_err(|e| e.to_string())?;
    let (timeout, cancel) = (run.budget().timeout, run.cancel());
    use std::process::{Command, Stdio};

    let entry = ext_dir.join(entry_of(spec));
    if !entry.is_file() {
        return Err(format!(
            "entry `{}` doesn't exist in the extension folder",
            entry_of(spec)
        ));
    }
    let mut cmd = match egress {
        Egress::Open => Command::new(&entry),
        Egress::Sandboxed { .. } => {
            let mut c = Command::new(crate::net_sandbox::SANDBOX_EXEC);
            c.arg("-p").arg(crate::net_sandbox::PROFILE).arg(&entry);
            c
        }
    };
    cmd.current_dir(ext_dir)
        .env_clear()
        .envs(oxplow_script::system_env::system_env())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("OXPLOW_EXTENSION_DIR", ext_dir)
        .env("OXPLOW_COLLECTOR_ID", &spec.id);
    for name in ["PATH", "HOME"] {
        if let Some(v) = host_env(name) {
            cmd.env(name, v);
        }
    }
    for name in &spec.env {
        if let Some(v) = host_env(name) {
            cmd.env(name, v);
        }
    }
    for (name, value) in credentials {
        cmd.env(name, value);
    }
    if let Egress::Sandboxed { proxy_env } = egress {
        for (name, value) in proxy_env {
            cmd.env(name, value);
        }
    }
    crate::external_process::ProcessGroup::prepare(&mut cmd);
    run.check_authority()?;
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("couldn't start `{}`: {e}", entry_of(spec)))?;
    let group = crate::external_process::ProcessGroup::new(child.id());

    // Its input on stdin, written on a thread and closed: a program that
    // never reads it can't block the run (a broken pipe is its choice).
    let in_pipe = child.stdin.take().ok_or("no stdin")?;
    let started = std::time::Instant::now();
    let deadline = started + timeout;
    std::thread::spawn(move || {
        let _ = oxplow_script::exec_io::write(in_pipe, &bytes, deadline);
    });
    let out_pipe = child.stdout.take().ok_or("no stdout")?;
    let err_pipe = child.stderr.take().ok_or("no stderr")?;
    let out_thread = std::thread::spawn(move || {
        oxplow_script::exec_io::read(out_pipe, MAX_OUTPUT_BYTES, deadline)
    });
    let err_thread =
        std::thread::spawn(move || oxplow_script::exec_io::read(err_pipe, 64 * 1024, deadline));

    let status = loop {
        if let Err(reason) = run.check_authority() {
            group.stop();
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("collector `{}`: {reason}", spec.id));
        }
        let state = match child.try_wait() {
            Ok(state) => state,
            Err(error) => {
                group.stop();
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.to_string());
            }
        };
        match state {
            Some(status) => break status,
            None if started.elapsed() >= timeout => {
                group.stop();
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "collector `{}` timed out after {timeout:?}",
                    spec.id
                ));
            }
            None if cancel.is_cancelled() => {
                group.stop();
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("collector `{}`: the run was cancelled", spec.id));
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    };
    group.stop();
    run.check_authority()?;
    let stdout = out_thread.join().map_err(|_| "output drain panicked")??;
    let stderr = String::from_utf8_lossy(&err_thread.join().map_err(|_| "error drain panicked")??)
        .trim()
        .to_string();
    // A failure's reason is kept on the run: a program that echoes a
    // credential it was given doesn't leave it there.
    let stderr = redacted(stderr, credentials);
    if !status.success() {
        return Err(format!(
            "collector `{}` failed ({status}, exit code {:?}): {stderr}",
            spec.id,
            status.code()
        ));
    }
    if stdout.len() > MAX_OUTPUT_BYTES {
        return Err(format!(
            "collector `{}` printed more than {MAX_OUTPUT_BYTES} bytes",
            spec.id
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(&stdout).map_err(|e| {
        format!(
            "collector `{}` must print JSON like {{\"entities\": {{\"<name>\": [...]}}}}: {e}",
            spec.id
        )
    })?;
    ScriptOutput::parse(spec, value)
}

/// `text` with each credential's value replaced, so a program's output
/// can be recorded without the secrets it was handed.
fn redacted(text: String, credentials: &BTreeMap<String, String>) -> String {
    credentials
        .values()
        .filter(|value| !value.is_empty())
        .fold(text, |text, value| {
            text.replace(value.as_str(), "[redacted]")
        })
}

/// What a review's dry run of a collector gave (P8.C4).
#[derive(Debug, Clone, PartialEq)]
pub enum DryRun {
    Output(ScriptOutput),
    Failed(String),
    /// It runs a program or reads a provider: a review never does, approved
    /// or not.
    NotRun(String),
}

/// Run collector `spec` — `script` being its entry's text in the version
/// under review — on `event` / `rows`, storing nothing and asking no model
/// (a dry run is pure: a script that asks one is refused before it runs),
/// within the command scripts' budget (a review waits on it, so a runaway
/// script is given up on in seconds, not a collector's two minutes).
/// Only a derived collector (Starlark, jaq) runs; an exec or read one is
/// [`DryRun::NotRun`] and nothing is spawned.
pub async fn dry_run_collector(
    layer: &crate::sql_gateway::SqlGateway,
    spec: &CollectorSpec,
    script: Option<String>,
    event: Option<&EventView>,
    rows: Option<Vec<serde_json::Value>>,
    languages: std::sync::Arc<oxplow_code_metrics::Languages>,
) -> DryRun {
    if !spec.runtime.is_derived() {
        return DryRun::NotRun(match spec.runtime {
            CollectorRuntime::Read => "it reads a provider, which a review never does".into(),
            _ => "it runs a program, which a review never does, approved or not".into(),
        });
    }
    let Some(script) = script else {
        return DryRun::Failed(format!("entry `{}` doesn't exist", entry_of(spec)));
    };
    let run = crate::run_context::for_dry_run()
        .within(crate::extension::extension_commands::COMMAND_SCRIPT_BUDGET);
    let given = match given(
        spec,
        &run,
        &script,
        &crate::services::Sources::new(languages),
    )
    .await
    {
        Ok(given) => given,
        Err(e) => return DryRun::Failed(e),
    };
    let input = RunInput {
        event,
        rows,
        observed: serde_json::Map::new(),
    };
    match derive_collector(layer, script, spec, given, input, &run).await {
        Ok(out) => DryRun::Output(out),
        Err(e) => DryRun::Failed(e),
    }
}

/// What a derived collector's run is handed besides its `input` query's rows.
pub struct RunInput<'a> {
    /// The event an `on:` collector reacts to.
    pub event: Option<&'a EventView>,
    /// Rows standing in for the `input` query (an example's fixture).
    pub rows: Option<Vec<serde_json::Value>>,
    /// What an observer's trigger adds (`trigger`, `changed`) and the last
    /// good run's `cursor`.
    pub observed: serde_json::Map<String, serde_json::Value>,
}

/// Run a derived (starlark / jaq) collector: read its `input` rows (the
/// trigger event's anchors bound by name) — or take `rows`, standing in
/// for them (an example's fixture) — then run its script over
/// `{"rows": [...], "event"?: {...}, "trigger"?, "changed"?, "cursor"}` in a script worker, as part of `run`
/// (its budget, its cancel flag), with the services it was `given`
/// ([`given`]).
pub async fn derive_collector(
    layer: &crate::sql_gateway::SqlGateway,
    script: String,
    spec: &CollectorSpec,
    given: crate::services::Given,
    input: RunInput<'_>,
    run: &RunContext,
) -> Result<ScriptOutput, String> {
    let RunInput {
        event,
        rows,
        observed,
    } = input;
    run.check_authority()?;
    let run = run.clone();
    let read = match (rows, &spec.input) {
        (Some(rows), _) => InputRows {
            rows,
            complete: None,
        },
        (None, None) => InputRows {
            rows: Vec::new(),
            complete: None,
        },
        (None, Some(sql)) => {
            input_rows_for_run(
                layer,
                &spec.id,
                sql,
                anchor_params(event, Anchored::default()),
                &run,
            )
            .await?
        }
    };
    let mut input = serde_json::Map::new();
    read.into_input(&mut input);
    if let Some(e) = event {
        input.insert("event".into(), e.to_json());
    }
    // The trigger an observer ran for, and the last good run's cursor
    // (`null` the first time).
    input.extend(observed);
    input.entry("cursor").or_insert(serde_json::Value::Null);
    let input = serde_json::Value::Object(input);
    let runtime = spec.runtime;
    let (budget, cancel, cost) = (run.budget(), run.cancel().clone(), run.clone());
    // A revocation reaches a script that is computing (no host call to notice by).
    let _watch = crate::run_context::watch_authority(&run);
    let (layer, needs, handle) = (
        layer.clone(),
        given.needs.clone(),
        tokio::runtime::Handle::current(),
    );
    let value = tokio::task::spawn_blocking(move || {
        use oxplow_script::workers::{shared, ScriptRun};
        // In a worker: its `ai_*` and `scope` calls are answered here, and
        // the time they wait isn't the script's.
        let read = Box::new(|q: oxplow_db::SqlQuery| handle.block_on(layer.run_in(&cost, q)));
        let mut calls =
            crate::scope_calls::Calls::new(&cost, &needs, read).with_host(Some(&layer), &handle);
        let mut serve = |id: &str, args: serde_json::Value| calls.serve(id, args);
        let script_run = match runtime {
            CollectorRuntime::Jaq => ScriptRun::jaq(&script, input),
            _ => given.onto(ScriptRun::starlark(&script, input), Some(&mut serve)),
        };
        crate::run_context::script_ran(&cost, shared().run(&budget, script_run, Some(&cancel)))
    })
    .await
    .map_err(|e| format!("collector task panicked: {e}"))?
    .map_err(|e| format!("collector `{}`: {e}", spec.id))?;
    run.check_authority()?;
    ScriptOutput::parse(spec, value)
}

/// The services derived collector `spec`'s `script` is given on `run`, from
/// `sources`: those it uses that it declares (and its kind implies) and
/// its run allows (`services::prepare`). A jaq script uses none.
pub async fn given(
    spec: &CollectorSpec,
    run: &RunContext,
    script: &str,
    sources: &crate::services::Sources,
) -> Result<crate::services::Given, String> {
    let needs = crate::services::collector_needs(spec, Some(script));
    match spec.runtime {
        CollectorRuntime::Starlark => crate::services::prepare(run, script, &needs, sources)
            .await
            .map_err(|e| format!("collector `{}`: {e}", spec.id)),
        _ => Ok(crate::services::Given {
            tree: None,
            ai: None,
            changes: None,
            scopes: false,
            needs,
            languages: sources.languages.clone(),
        }),
    }
}

/// Coerce raw JSON rows to the entity's declared columns (in order).
pub fn coerce_rows(
    entity: &EntityDecl,
    rows: Vec<serde_json::Value>,
) -> Result<Vec<Vec<SqlCell>>, String> {
    use serde_json::Value;
    let mut out = Vec::with_capacity(rows.len());
    for (i, row) in rows.into_iter().enumerate() {
        let Value::Object(obj) = row else {
            return Err(format!(
                "entity `{}` row {i} must be an object",
                entity.name
            ));
        };
        let mut cells = Vec::with_capacity(entity.columns.len());
        for col in &entity.columns {
            let v = obj.get(&col.name).cloned().unwrap_or(Value::Null);
            let bad = || {
                format!(
                    "entity `{}` row {i}: column `{}` expects {:?}, got {v}",
                    entity.name, col.name, col.col_type
                )
            };
            let cell = match (&v, col.col_type) {
                (Value::Null, _) => SqlCell::Null(()),
                (Value::Number(n), ColumnType::Int) => SqlCell::Int(n.as_i64().ok_or_else(bad)?),
                (Value::Number(n), ColumnType::Real) => SqlCell::Real(n.as_f64().ok_or_else(bad)?),
                (Value::Bool(b), ColumnType::Bool) => SqlCell::Int(i64::from(*b)),
                (Value::String(s), ColumnType::Text | ColumnType::Time) => SqlCell::Text(s.clone()),
                _ => return Err(bad()),
            };
            if col.name == entity.key && cell == SqlCell::Null(()) {
                return Err(format!(
                    "entity `{}` row {i}: key `{}` is missing",
                    entity.name, entity.key
                ));
            }
            cells.push(cell);
        }
        out.push(cells);
    }
    Ok(out)
}

pub(crate) fn stored(t: ColumnType) -> StoredType {
    match t {
        ColumnType::Int | ColumnType::Bool => StoredType::Integer,
        ColumnType::Real => StoredType::Real,
        ColumnType::Text | ColumnType::Time => StoredType::Text,
    }
}

/// Why a collector run didn't produce data.
#[derive(Debug)]
pub enum RunCollectorError {
    /// No such owner or collector.
    NotFound,
    /// What it does needs a permission its extension doesn't have. Nothing
    /// ran.
    Denied(String),
    /// It ran (or tried to) and failed; recorded as its run.
    Failed(String),
    /// Failures disabled it on this machine (P7.C2) until a person runs
    /// `oxplow.contribution.enable`. Nothing ran.
    Disabled(String),
    /// Oxplow's own storage failed.
    Storage(DomainError),
}

impl std::fmt::Display for RunCollectorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunCollectorError::NotFound => f.write_str("no such collector"),
            RunCollectorError::Denied(m)
            | RunCollectorError::Failed(m)
            | RunCollectorError::Disabled(m) => f.write_str(m),
            RunCollectorError::Storage(e) => write!(f, "{e}"),
        }
    }
}

impl From<RunCollectorError> for DomainError {
    fn from(e: RunCollectorError) -> Self {
        match e {
            RunCollectorError::NotFound => DomainError::NotFound,
            RunCollectorError::Denied(m)
            | RunCollectorError::Failed(m)
            | RunCollectorError::Disabled(m) => DomainError::Invalid(m),
            RunCollectorError::Storage(e) => e,
        }
    }
}

/// What ran a collector: `oxplow.collector.sync` by hand, its `every:` schedule,
/// an event its `on:` names, or an observer's trigger (`start`, a file
/// change, a SQLite file's write: `crate::observer_triggers`).
#[derive(Debug, Clone)]
pub enum RunTrigger {
    Manual,
    Every,
    On(Arc<StoredEvent>),
    /// The extension started: the collector's full reconcile.
    Start,
    /// Files matching an `on: { files: <glob> }` changed.
    Files(Vec<FileChange>),
    /// A SQLite file named by `on: { sqlite: … }` was written.
    Sqlite,
}

/// What happened to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileOp {
    Created,
    Modified,
    Removed,
}

/// One file an observer's `files` trigger heard of: its path from the
/// project root, and what happened to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub op: FileOp,
}

impl RunTrigger {
    pub fn name(&self) -> &'static str {
        match self {
            RunTrigger::Manual => "manual",
            RunTrigger::Every => "every",
            RunTrigger::On(_) => "on",
            RunTrigger::Start => "start",
            RunTrigger::Files(_) => "files",
            RunTrigger::Sqlite => "sqlite",
        }
    }

    /// What an observer's trigger adds to the run's input: `trigger`, and
    /// `changed` (the files trigger's list; empty for the others, so a
    /// script treats a manual run like `start`). Empty for the event and
    /// schedule triggers.
    fn observed(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut out = serde_json::Map::new();
        if matches!(
            self,
            RunTrigger::Manual | RunTrigger::Start | RunTrigger::Files(_) | RunTrigger::Sqlite
        ) {
            out.insert("trigger".into(), self.name().into());
            let changed = match self {
                RunTrigger::Files(changed) => serde_json::to_value(changed).unwrap_or_default(),
                _ => serde_json::Value::Array(Vec::new()),
            };
            out.insert("changed".into(), changed);
        }
        out
    }

    fn event(&self) -> Option<&StoredEvent> {
        match self {
            RunTrigger::On(e) => Some(e),
            _ => None,
        }
    }
}

/// What a run knows of its context besides its trigger event's anchors
/// (a fact collector's snapshot, say).
#[derive(Debug, Clone, Copy, Default)]
pub struct Anchored {
    pub stream_id: Option<i64>,
    pub snapshot_id: Option<i64>,
    pub thread_id: Option<i64>,
    pub turn_id: Option<i64>,
}

/// The named parameters a collector's `input` may use: the trigger
/// event's anchors (`:stream_id`, `:snapshot_id`, `:thread_id`,
/// `:turn_id`), else what the run `known`, and the event
/// itself — `:event_id` its id, `:event_seq` its seq; NULL when neither
/// has one. Ids bind as integers: they're join keys.
pub fn anchor_params(event: Option<&EventView>, known: Anchored) -> Vec<(String, SqlCell)> {
    let a = event.map(|e| &e.anchors);
    let int = |v: Option<i64>| v.map_or(SqlCell::Null(()), SqlCell::Int);
    vec![
        (
            "stream_id".into(),
            int(a
                .and_then(|a| a.stream_id)
                .map(|v| v.value())
                .or(known.stream_id)),
        ),
        (
            "snapshot_id".into(),
            int(a.and_then(|a| a.snapshot_id).or(known.snapshot_id)),
        ),
        (
            "thread_id".into(),
            int(a
                .and_then(|a| a.thread_id)
                .map(|v| v.value())
                .or(known.thread_id)),
        ),
        (
            "turn_id".into(),
            int(a.and_then(|a| a.turn_id).or(known.turn_id)),
        ),
        (
            "event_id".into(),
            event
                .and_then(|e| e.id.clone())
                .map_or(SqlCell::Null(()), SqlCell::Text),
        ),
        ("event_seq".into(), int(event.and_then(|e| e.seq))),
    ]
}

/// A collector's `input` rows: its read-only `sql` with `params` bound, as
/// objects, and — when it declares a `limit` — whether they were all of
/// them. Without a limit, more than the row cap fails rather than handing
/// over a partial set. Runs under `run`'s authority: the `sql.read` grant
/// decides, the query is bounded to the run's reach, and the authority is
/// checked again once it returns.
pub(crate) async fn input_rows_for_run(
    layer: &crate::sql_gateway::SqlGateway,
    id: &str,
    input: &oxplow_config::collectors::CollectorInput,
    params: Vec<(String, SqlCell)>,
    run: &RunContext,
) -> Result<InputRows, String> {
    const _: () = assert!(
        oxplow_config::collectors::MAX_INPUT_ROWS <= oxplow_db::semantic_layer::MAX_ROW_LIMIT
    );
    let limit = input
        .limit
        .unwrap_or(oxplow_config::collectors::MAX_INPUT_ROWS);
    let mut query = oxplow_db::semantic_layer::SqlQuery::new(&input.sql)
        .named(params)
        .limit(Some(limit));
    // Its `input:` is declared and reviewable: the host's read, under the
    // collector's model bounds, and no `sql` permission (that is a
    // script's own SQL).
    crate::grants::bound_query(run, &mut query);
    let out = layer
        .run_in(run, query)
        .await
        .map_err(|e| format!("collector `{id}` input: {e}"))?;
    run.check_authority()?;
    if out.truncated && input.limit.is_none() {
        return Err(format!(
            "collector `{id}` input returned more than {limit} rows; narrow it, or declare \
             `input: {{ sql, limit }}` to take a bounded read on purpose"
        ));
    }
    let complete = input.limit.map(|_| !out.truncated);
    let rows = out
        .rows
        .into_iter()
        .map(|r| {
            serde_json::Value::Object(
                out.columns
                    .iter()
                    .cloned()
                    .zip(
                        r.into_iter()
                            .map(|c| serde_json::to_value(c).unwrap_or_default()),
                    )
                    .collect(),
            )
        })
        .collect();
    Ok(InputRows { rows, complete })
}

/// What a collector's `input` read handed over.
pub struct InputRows {
    pub rows: Vec<serde_json::Value>,
    /// With a declared `limit`: whether the rows are all there were.
    pub complete: Option<bool>,
}

impl InputRows {
    /// Into a script's input object: `rows`, and `complete` when bounded.
    pub fn into_input(self, input: &mut serde_json::Map<String, serde_json::Value>) {
        input.insert("rows".into(), serde_json::Value::Array(self.rows));
        if let Some(complete) = self.complete {
            input.insert("complete".into(), complete.into());
        }
    }
}

/// An exec collector's stdin: `{ "event": … }` (the event envelope) when
/// an event triggered it, plus what an observer's trigger adds (`trigger`,
/// `changed`) and the last good run's `cursor`.
fn exec_input(
    event: Option<&EventView>,
    observed: serde_json::Map<String, serde_json::Value>,
) -> serde_json::Value {
    let mut input = observed;
    if let Some(e) = event {
        input.insert("event".into(), e.to_json());
    }
    serde_json::Value::Object(input)
}

/// A collector's `contribution_health` key: its owner (the namespace it is
/// named in) / id, kind `collector`.
pub fn contribution_key(owner: &str, id: &str) -> oxplow_db::ContributionKey {
    oxplow_db::ContributionKey {
        namespace: owner.to_string(),
        contribution: id.to_string(),
        kind: "collector",
    }
}

/// Run one collector end to end, under the contribution failure policy
/// (P7.C2, [`crate::contribution_health`]): a disabled one doesn't run (its
/// reason as [`RunCollectorError::Disabled`]); a failed run counts — the
/// third in a row disables it — and a good one starts the count over.
/// The lock one collector's runs take, per project.
fn run_lock(root: &Path, owner: &str, id: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    > = std::sync::OnceLock::new();
    // The same project however its root was spelled (a resolved worktree
    // path, the layout's).
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let key = format!("{}\u{0}{owner}\u{0}{id}", root.display());
    LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(key)
        .or_default()
        .clone()
}

pub async fn run_collector(
    ctx: &Collectors<'_>,
    parent: &RunContext,
    owner: &str,
    id: &str,
    trigger: RunTrigger,
) -> Result<CollectorRunReport, RunCollectorError> {
    // One run of a collector at a time, whichever path starts it (its
    // trigger, an event, a sync, a store command's write): a snapshot read
    // before a newer run's write must not land after it.
    let lock = run_lock(ctx.root, owner, id);
    let _held = lock.lock().await;
    run_collector_held(ctx, parent, owner, id, trigger).await
}

/// [`run_collector`] for a caller that already holds the collector's run
/// lock ([`CollectorRunner::observe_write`], which holds it across the
/// write it observes).
async fn run_collector_held(
    ctx: &Collectors<'_>,
    parent: &RunContext,
    owner: &str,
    id: &str,
    trigger: RunTrigger,
) -> Result<CollectorRunReport, RunCollectorError> {
    let health =
        crate::contribution_health::ContributionHealth::new(ctx.db.clone(), ctx.vocabulary.clone());
    let key = contribution_key(owner, id);
    if let Some(reason) = health
        .disabled_reason(&key)
        .await
        .map_err(RunCollectorError::Storage)?
    {
        return Err(RunCollectorError::Disabled(format!(
            "collector `{owner}/{id}` is disabled: {reason}. A person can enable it again \
             (`oxplow.contribution.enable`, Settings → Extensions)."
        )));
    }
    let run = collector_context(ctx, parent, owner, id)?;
    parent.track_child(&run);
    let last_event_id = trigger.event().map(|e| e.seq);
    let result = run_collector_once(ctx, &run, owner, id, trigger).await;
    if let Err(RunCollectorError::Denied(error)) = &result {
        ctx.store
            .record_run(
                run,
                oxplow_domain::run::Outcome::Denied,
                Some(error.clone()),
                CollectorObservation {
                    last_event_id,
                    ..CollectorObservation::default()
                },
            )
            .await
            .map_err(RunCollectorError::Storage)?;
        return result;
    }
    result
}

/// Carry the same contribution authority into real runs and previews. A
/// preview stores no rows but can still read data or call AI.
fn collector_context(
    ctx: &Collectors<'_>,
    parent: &RunContext,
    owner: &str,
    id: &str,
) -> Result<RunContext, RunCollectorError> {
    // The collector's run: a child of what ran it, named for the collector,
    // carrying the pin of a read it starts under (its host calls reuse it).
    let parent = &ctx.layer.with_current_pin(parent.clone());
    let (ext, spec) = find_collector(ctx, owner, id)?;
    // What it may do: its declaration, within its extension's permissions.
    let script = (spec.runtime == CollectorRuntime::Starlark)
        .then(|| {
            crate::extension::extensions::read_extension_file(ctx.root, &ext.path, entry_of(&spec))
        })
        .flatten();
    let needs = crate::services::collector_needs(&spec, script.as_deref());
    // It holds no catalog generation while it runs (it can take minutes): it
    // belongs to its extension's version, rechecked at each host call and at
    // publication.
    let owner_ref = crate::run_context::unpinned_contribution(
        &ext,
        oxplow_domain::contribution::ContributionKind::Collector,
        id,
    );
    let run = parent
        .child(Some(owner_ref.clone()), Mode::External)
        .authorized(crate::grants::authority(
            &ext,
            crate::grants::collector_request(&spec, &needs),
        ))
        .guarded(crate::run_context::live_owner(
            ctx.catalog.clone(),
            ctx.root,
            owner_ref,
        ));
    Ok(run)
}

/// [`run_collector`]'s run: run, coercion, then one transaction with its
/// rows, its `collector_run` row and its `collector.synced@1` event
/// (logged as `source`). A run that fails is recorded the same way,
/// without rows, so the UI can show it.
async fn run_collector_once(
    ctx: &Collectors<'_>,
    run: &RunContext,
    owner: &str,
    id: &str,
    trigger: RunTrigger,
) -> Result<CollectorRunReport, RunCollectorError> {
    let source = run.actor().source();
    // Who declares it: whose events it may emit and whose entities it writes.
    let declarer = run.extension().unwrap_or(owner);
    let started = std::time::Instant::now();
    // The event as the collector sees it: carried to its type's newest
    // version. One that can't be carried is a failed run, recorded.
    let view = trigger
        .event()
        .map(|e| EventView::of(e, &ctx.vocabulary.current()))
        .transpose();
    let (spec, output) = match view {
        Ok(view) => produce(ctx, run, owner, id, view.as_ref(), None, trigger.observed()).await?,
        Err(e) => (
            find_collector(ctx, owner, id)?.1,
            Err(format!("collector `{id}`: its event: {e}")),
        ),
    };
    // What it may not emit fails the run whole: nothing is stored.
    let writes = output.and_then(|mut o| {
        let events = plan_events(
            &ctx.vocabulary.current(),
            declarer,
            owner,
            &spec,
            std::mem::take(&mut o.events),
        )?;
        let observed = (
            std::mem::take(&mut o.models),
            std::mem::take(&mut o.fields),
            o.cursor.take(),
            std::mem::take(&mut o.problems),
        );
        Ok((plan_writes(declarer, owner, &spec, o)?, events, observed))
    });
    let last_event_id = trigger.event().map(|e| e.seq);
    let collector = format!("{owner}/{id}");
    let event = Synced {
        source: source.clone(),
        cause: trigger.event().map(|e| (e.envelope.id.clone(), e.seq)),
        collector,
        trigger: trigger.name(),
    };
    let error = match writes {
        Ok((writes, events, (models, fields, cursor, script_problems))) => {
            let names: Vec<String> = writes.iter().map(|(t, _)| t.entity.clone()).collect();
            let registry = ctx.models.current();
            let (writer_ext, writer_source) = (declarer.to_string(), source.clone());
            let reconcile = trigger.name() == "start";
            // An event's run carries its event's anchors; one a command
            // started (a store's write observed at once) carries the
            // command's, so its change events are the command's turn's.
            // A manual or scheduled sync observes what anyone changed: it is
            // nobody's turn's.
            let anchors = match &trigger {
                RunTrigger::Manual | RunTrigger::Every => oxplow_domain::Anchors::default(),
                _ => trigger
                    .event()
                    .map(|e| e.envelope.anchors.clone())
                    .unwrap_or_else(|| run.anchors().clone()),
            };
            let vocabulary = ctx.vocabulary.clone();
            let event = event.clone();
            let elapsed = elapsed_ms(started);
            let this_run = run.clone();
            // Pinned for the commit alone: no activation lands between the
            // check of the collector's own extension and the rows.
            let committed = ctx
                .layer
                .read_generation(ctx.db.transaction(move |tx| {
                    this_run.check_authority().map_err(DomainError::Invalid)?;
                    let mut counts: BTreeMap<String, i64> = names
                        .iter()
                        .cloned()
                        .zip(oxplow_db::collector_store::write_rows_tx(tx, &writes)?)
                        .collect();
                    let vocab = vocabulary.current();
                    let mut problems: Vec<String> = Vec::new();
                    // Its observations of shared models, with its rows or
                    // not at all; their change events are caused by its
                    // `collector.synced`, logged below.
                    let synced_id = oxplow_domain::events::EventId::generate();
                    if !models.is_empty() || !fields.is_empty() {
                        // An agent's run is its open turn's.
                        let mut anchors = anchors.clone();
                        if let (Some(thread), None) = (anchors.thread_id, anchors.turn_id) {
                            anchors.turn_id = oxplow_db::agent_stores::activity_anchors_tx(
                                tx,
                                thread,
                                anchors.agent_session_id,
                            )?
                            .turn_id;
                        }
                        let applied = crate::models::apply_tx(
                            tx,
                            &registry,
                            &vocab,
                            &crate::models::Writer {
                                extension: &writer_ext,
                                source: &writer_source,
                                cause: Some(synced_id.clone()),
                                anchors: anchors.clone(),
                                // A `start` run catches up; a snapshot is
                                // a reconcile in `apply_tx` whatever ran it.
                                why: if reconcile {
                                    crate::models::Cause::Reconcile
                                } else {
                                    crate::models::Cause::Trigger
                                },
                            },
                            &models,
                            &fields,
                        )
                        .map_err(DomainError::Invalid)?;
                        problems = applied.problems;
                        for (model, by_op) in applied.counts {
                            for (op, n) in by_op {
                                counts.insert(format!("{model}.{op}"), n as i64);
                            }
                        }
                    }
                    let observation = CollectorObservation {
                        row_counts: counts.clone(),
                        cursor: cursor.clone(),
                        last_event_id,
                        ..CollectorObservation::default()
                    };
                    oxplow_db::collector_store::record_run_in(
                        tx,
                        &this_run,
                        oxplow_domain::run::Outcome::Ok,
                        None,
                        &observation,
                        Some(&vocabulary.current()),
                    )?;
                    let vocabulary = vocabulary.current();
                    let mut synced = event.envelope("ok", counts.clone(), 0, elapsed, None);
                    synced.id = synced_id;
                    oxplow_db::event_log_store::append_tx(tx, &vocabulary, &synced)?;
                    // What it observed, caused by this run: with its rows
                    // or not at all.
                    for emitted in &events {
                        oxplow_db::event_log_store::append_tx(
                            tx,
                            &vocabulary,
                            &emitted.clone().with_cause(synced.id.clone()),
                        )?;
                    }
                    problems.extend(script_problems.iter().cloned());
                    Ok((counts, problems))
                }))
                .await
                .and_then(|committed| committed);
            match committed {
                Ok((row_counts, problems)) => {
                    for problem in &problems {
                        tracing::warn!(collector = %format!("{owner}/{id}"), %problem, "a row was quarantined");
                    }
                    return Ok(CollectorRunReport {
                        owner: owner.to_string(),
                        id: id.to_string(),
                        row_counts,
                        facts: 0,
                        problems,
                    });
                }
                Err(e) => e.to_string(),
            }
        }
        Err(e) => e,
    };
    let envelope = event.envelope(
        "error",
        BTreeMap::new(),
        0,
        elapsed_ms(started),
        Some(error.clone()),
    );
    let vocabulary = ctx.vocabulary.clone();
    let (this_run, why) = (run.clone(), error.clone());
    ctx.db
        .transaction(move |tx| {
            oxplow_db::collector_store::record_run_in(
                tx,
                &this_run,
                if this_run.cancel().is_cancelled() {
                    oxplow_domain::run::Outcome::Cancelled
                } else {
                    oxplow_domain::run::Outcome::Failed
                },
                Some(&why),
                &CollectorObservation {
                    last_event_id,
                    ..CollectorObservation::default()
                },
                Some(&vocabulary.current()),
            )?;
            oxplow_db::event_log_store::append_tx(tx, &vocabulary.current(), &envelope).map(|_| ())
        })
        .await
        .map_err(RunCollectorError::Storage)?;
    Err(RunCollectorError::Failed(error))
}

/// The most events one run may emit: a collector reports what happened,
/// it doesn't replay a history into the log.
pub const MAX_RUN_EVENTS: usize = 100;

/// The events a collector's script returned as it may log them (P9.D2):
/// each one of its **extension's own declared types**, at that type's
/// newest version, from `oxplow:oxplow/collector?collector=<owner>/<id>` — the rule a command's
/// or an effect's script is held to ([`own_events`]). Refused: a
/// type the collector itself runs on (its run would trigger itself), and
/// more than [`MAX_RUN_EVENTS`].
///
/// A collector **ingests**: its events say what it saw. Acting on what
/// was seen — composing commands, with rights and a person's approval —
/// is an effect's, which may react to these.
fn plan_events(
    vocabulary: &oxplow_domain::vocabulary::Vocabulary,
    declarer: &str,
    owner: &str,
    spec: &CollectorSpec,
    events: Vec<crate::extension::extension_commands::ComposedEvent>,
) -> Result<Vec<Envelope>, String> {
    use oxplow_config::collectors::Trigger;
    if events.is_empty() {
        return Ok(Vec::new());
    }
    let id = &spec.id;
    if events.len() > MAX_RUN_EVENTS {
        return Err(format!(
            "collector `{owner}/{id}` returned {} events; a run may emit at most {MAX_RUN_EVENTS}",
            events.len()
        ));
    }
    if let Trigger::On { events: on, .. } = &spec.trigger {
        if let Some(own) = events.iter().find(|e| on.contains(&e.event_type)) {
            return Err(format!(
                "collector `{owner}/{id}` may not emit `{}`, a type it runs on: its run would \
                 trigger itself",
                own.event_type
            ));
        }
    }
    let source = oxplow_domain::uri::build::collector_uri(owner, id);
    let envelopes =
        crate::extension::extension_commands::own_events(vocabulary, declarer, &source, events)
            .map_err(|e| format!("collector `{owner}/{id}`: {e}"))?;
    // What the append would refuse (a payload its schema doesn't take) is
    // this run's error, before anything is written.
    for e in &envelopes {
        vocabulary
            .validate(&e.event_type, e.v, &e.payload)
            .map_err(|err| format!("collector `{owner}/{id}`: {err}"))?;
    }
    Ok(envelopes)
}

/// What a run's `collector.synced@1` says about who ran which collector.
#[derive(Clone)]
struct Synced {
    source: String,
    /// `<owner>/<id>`.
    collector: String,
    trigger: &'static str,
    /// The trigger event (`on:`): the envelope's cause, and its seq keys
    /// the dedupe, so a redelivery can't log a second run.
    cause: Option<(oxplow_domain::EventId, i64)>,
}

impl Synced {
    fn envelope(
        &self,
        status: &str,
        entities: BTreeMap<String, i64>,
        facts: i64,
        elapsed_ms: i64,
        error: Option<String>,
    ) -> Envelope {
        let uri = oxplow_domain::uri::build::keyed(
            oxplow_domain::uri::resources::COLLECTOR,
            &self.collector,
        );
        let env = Envelope::typed::<CollectorSynced>(
            self.source.clone(),
            &CollectorSyncedV2 {
                collector: self.collector.clone(),
                trigger: self.trigger.into(),
                status: status.into(),
                entities,
                facts,
                elapsed_ms,
                error,
            },
        )
        .with_subject([uri.clone()]);
        match &self.cause {
            Some((id, seq)) => env
                .with_cause(id.clone())
                .with_dedupe_key(format!("collector.synced:{uri}:{seq}")),
            None => env,
        }
    }
}

fn elapsed_ms(started: std::time::Instant) -> i64 {
    i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX)
}

/// Where a run is recorded — its `collector_run` row and its
/// `collector.synced@1`, in one transaction — and what its `input` is read
/// through. The fact engine holds one; an entity run commits the same two
/// with its rows.
#[derive(Clone)]
pub struct RunLog {
    pub db: oxplow_db::Database,
    pub vocabulary: VocabularyHandle,
    pub layer: crate::sql_gateway::SqlGateway,
}

/// One run to record (see [`RunLog::record`]).
pub struct RunRecord<'a> {
    pub owner: &'a str,
    pub id: &'a str,
    /// `manual`, `every` or `on`.
    pub trigger: &'static str,
    /// Who ran it, as an event source (`system`, `human`, `agent:<thread>`).
    pub source: &'a str,
    /// The trigger event's id and seq (`on`): the run's `last_event_id`,
    /// its event's cause and dedupe key.
    pub cause: Option<(oxplow_domain::EventId, i64)>,
    /// `ok` or `error`.
    pub status: &'a str,
    pub entities: BTreeMap<String, i64>,
    pub facts: i64,
    pub elapsed_ms: i64,
    pub error: Option<String>,
    pub run: &'a RunContext,
    /// Whether the collector recorded usage.
    pub unmeasured_cost: bool,
}

impl RunLog {
    /// The contribution failure policy, over this log's database.
    pub fn health(&self) -> crate::contribution_health::ContributionHealth {
        crate::contribution_health::ContributionHealth::new(
            self.db.clone(),
            self.vocabulary.clone(),
        )
    }

    /// Whether collector `owner/id` already ran for the event at `seq` (its
    /// `last_event_id` is at or past it): a redelivery runs nothing.
    pub async fn ran_for(&self, owner: &str, id: &str, seq: i64) -> bool {
        let (owner, id) = (owner.to_string(), id.to_string());
        self.db
            .read(move |c| {
                c.query_row(
                    "SELECT coalesce(last_event_id, 0) FROM collector_checkpoint WHERE owner = ?1 AND id = ?2",
                    [&owner, &id],
                    |r| r.get::<_, i64>(0),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(e),
                })
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .ok()
            .flatten()
            .is_some_and(|last| last >= seq)
    }

    /// Record `r`: its `collector_run` row and its `collector.synced@1`.
    /// A redelivered trigger event (same dedupe key) writes nothing.
    pub async fn record(&self, r: RunRecord<'_>) -> Result<(), DomainError> {
        self.record_with(r, None).await.map(|_| ())
    }

    /// [`Self::record`] with a fact collector's `capture` and its facts in
    /// the same transaction, so a run never lands without its
    /// record or twice for one trigger event. `false` when the event's run
    /// was already recorded (nothing written).
    pub async fn record_with(
        &self,
        r: RunRecord<'_>,
        capture: Option<(oxplow_db::NewMetricCapture, Vec<oxplow_db::NewFact>)>,
    ) -> Result<bool, DomainError> {
        let observation = CollectorObservation {
            row_counts: r.entities.clone(),
            cursor: None,
            last_event_id: r.cause.as_ref().map(|(_, seq)| *seq),
            unmeasured_cost: r.unmeasured_cost,
        };
        use oxplow_domain::run::Outcome;
        let outcome = match (r.status, r.run.cancel().is_cancelled()) {
            ("ok", _) => Outcome::Ok,
            (_, true) => Outcome::Cancelled,
            _ => Outcome::Failed,
        };
        let run = r.run.clone();
        let error = r.error.clone();
        let synced = Synced {
            source: r.source.to_string(),
            collector: format!("{}/{}", r.owner, r.id),
            trigger: r.trigger,
            cause: r.cause,
        };
        let envelope = synced.envelope(r.status, r.entities, r.facts, r.elapsed_ms, r.error);
        let vocabulary = self.vocabulary.clone();
        self.db
            .transaction(move |tx| {
                if outcome == Outcome::Ok {
                    run.check_authority().map_err(DomainError::Invalid)?;
                }
                if !oxplow_db::event_log_store::append_unique_tx(
                    tx,
                    &vocabulary.current(),
                    &envelope,
                )? {
                    return Ok(false);
                }
                if let Some((capture, facts)) = &capture {
                    oxplow_db::fact_store::record_facts_tx(tx, capture, facts, None)?;
                }
                oxplow_db::collector_store::record_run_in(
                    tx,
                    &run,
                    outcome,
                    error.as_deref(),
                    &observation,
                    Some(&vocabulary.current()),
                )?;
                Ok(true)
            })
            .await
    }
}

/// What [`run_for_event`] did.
#[derive(Debug)]
pub enum EventRun {
    /// It had already run for this event (a redelivery), or it's gone.
    Skipped,
    /// What it does needs a permission its extension doesn't have:
    /// recorded as an error, nothing ran.
    Denied,
    /// The loop guard refused it: recorded as skipped, nothing ran.
    Guarded,
    /// It ran: its report, or what failed (recorded and announced).
    Ran(Result<CollectorRunReport, String>),
}

/// Run collector `owner/id` for `event`, as the system (the
/// `collector.triggers` consumer). Idempotent per event: a collector whose
/// `last_event_id` is already at or past the event's seq is skipped.
pub async fn run_for_event(
    ctx: &Collectors<'_>,
    owner: &str,
    id: &str,
    event: Arc<StoredEvent>,
) -> Result<EventRun, DomainError> {
    let lock = run_lock(ctx.root, owner, id);
    let _held = lock.lock().await;
    let seq = event.seq;
    if ctx
        .store
        .run_of(owner, id)
        .await?
        .and_then(|r| r.last_event_id)
        .is_some_and(|last| last >= seq)
    {
        return Ok(EventRun::Skipped);
    }
    // The loop guard (P9.D2): an event this collector's own run led to,
    // or one a chain of reactions already at the limit led to, runs
    // nothing — recorded as skipped (the last good counts stay), never as
    // a failure.
    let own = oxplow_domain::uri::build::collector_uri(owner, id);
    let run = RunContext::core(oxplow_domain::Actor::System, Mode::External)
        .caused_by(event.envelope.id.clone())
        .anchored(event.envelope.anchors.clone())
        .about(event.envelope.subject.clone());
    if let Some(why) = crate::event_lineage::lineage(&ctx.db, &event, &own)
        .await?
        .refusal()
    {
        let collector = match collector_context(ctx, &run, owner, id) {
            Ok(collector) => collector,
            Err(RunCollectorError::NotFound) => return Ok(EventRun::Skipped),
            Err(err) => return Err(DomainError::Invariant(format!("{err:?}"))),
        };
        ctx.store
            .record_run(
                collector,
                oxplow_domain::run::Outcome::Skipped,
                Some(why),
                CollectorObservation {
                    last_event_id: Some(seq),
                    ..CollectorObservation::default()
                },
            )
            .await?;
        return Ok(EventRun::Guarded);
    }
    // The system's run, reacting to the event.
    match run_collector_held(ctx, &run, owner, id, RunTrigger::On(event)).await {
        Ok(report) => Ok(EventRun::Ran(Ok(report))),
        Err(RunCollectorError::Failed(m)) => Ok(EventRun::Ran(Err(m))),
        Err(RunCollectorError::NotFound | RunCollectorError::Disabled(_)) => Ok(EventRun::Skipped),
        Err(RunCollectorError::Denied(_)) => Ok(EventRun::Denied),
        Err(RunCollectorError::Storage(e)) => Err(e),
    }
}

/// Rows per entity a preview shows.
const PREVIEW_ROWS: usize = 50;

/// What a collector would store, without storing it or recording a run:
/// how an agent checks a collector it's writing in a worktree stream
/// (collected data is project-wide, so a real run there would overwrite
/// the project's rows). The same consent applies: an exec
/// collector runs only at a version a person approved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectorPreview {
    pub owner: String,
    pub id: String,
    pub entities: Vec<EntityPreview>,
    /// The events it would log (P9.D2), checked as a run's are.
    pub events: Vec<EventPreview>,
}

/// An event a collector's run would log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventPreview {
    #[serde(rename = "type")]
    pub event_type: String,
    pub v: u32,
    pub payload: serde_json::Value,
    pub subject: Vec<String>,
}

/// One entity of a [`CollectorPreview`]: its first rows, coerced to the
/// declared columns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityPreview {
    pub entity: String,
    pub view: String,
    pub columns: Vec<String>,
    /// At most [`PREVIEW_ROWS`].
    pub rows: Vec<Vec<SqlCell>>,
    /// Rows the run returned for it.
    pub total: usize,
    /// Keys an upsert run would delete.
    pub deleted: usize,
}

/// Run a collector and return what it would store (see [`CollectorPreview`]).
/// `event` is the event an `on:` collector reacts to, as a fixture writes
/// it (`EventView::fixture`); `rows` stand in for a derived collector's
/// `input` rows (an example's fixture, `oxplow extension test`).
pub async fn preview_collector(
    ctx: &Collectors<'_>,
    owner: &str,
    id: &str,
    event: Option<&serde_json::Value>,
    rows: Option<Vec<serde_json::Value>>,
) -> Result<CollectorPreview, RunCollectorError> {
    let view = event
        .map(|given| EventView::fixture(given, &ctx.vocabulary.current()))
        .transpose()
        .map_err(|e| RunCollectorError::Failed(format!("its event: {}", e.message())))?;
    let parent = RunContext::core(oxplow_domain::Actor::System, Mode::External);
    let run = collector_context(ctx, &parent, owner, id)?;
    let (spec, output) = produce(
        ctx,
        &run,
        owner,
        id,
        view.as_ref(),
        rows,
        serde_json::Map::new(),
    )
    .await?;
    let mut output = output.map_err(RunCollectorError::Failed)?;
    let declarer = run.extension().unwrap_or(owner);
    let events = plan_events(
        &ctx.vocabulary.current(),
        declarer,
        owner,
        &spec,
        std::mem::take(&mut output.events),
    )
    .map_err(RunCollectorError::Failed)?
    .into_iter()
    .map(|e| EventPreview {
        event_type: e.event_type,
        v: e.v,
        payload: e.payload,
        subject: e.subject,
    })
    .collect();
    let writes = plan_writes(declarer, owner, &spec, output).map_err(RunCollectorError::Failed)?;
    let entities = writes
        .into_iter()
        .map(|(table, write)| {
            let (rows, deleted) = match write {
                EntityWrite::Replace(rows) => (rows, 0),
                EntityWrite::Upsert { rows, deleted } => (rows, deleted.len()),
            };
            EntityPreview {
                total: rows.len(),
                rows: rows.into_iter().take(PREVIEW_ROWS).collect(),
                deleted,
                columns: table.columns.iter().map(|c| c.name.clone()).collect(),
                entity: table.entity,
                view: table.view,
            }
        })
        .collect();
    Ok(CollectorPreview {
        owner: owner.to_string(),
        id: id.to_string(),
        entities,
        events,
    })
}

/// The extension and spec of collector `owner/id` in `ctx.root`.
/// The namespace of extension `owner`, which names its entities' tables
/// and views; its name's default when it isn't in the catalog.
pub fn find_collector(
    ctx: &Collectors<'_>,
    owner: &str,
    id: &str,
) -> Result<(crate::extension::extensions::Extension, CollectorSpec), RunCollectorError> {
    let ext = ctx
        .catalog
        .unpinned(
            ctx.root,
            "a collector is found on its declaration; its run pins",
        )
        .iter()
        // A collector is named in its namespace: the extension there that
        // declares it.
        .find(|e| e.namespace == owner && e.collectors.iter().any(|s| s.id == id))
        .cloned()
        .ok_or(RunCollectorError::NotFound)?;
    let spec = ext
        .collectors
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .ok_or(RunCollectorError::NotFound)?;
    Ok((ext, spec))
}

/// Find a collector in `ctx.root` and run it, stopping at its output. The
/// outer error means it didn't run (unknown, a permission its extension
/// lacks, or a `read` collector, which `oxplow.provider.sync` runs); the
/// inner one that it ran and failed.
async fn produce(
    ctx: &Collectors<'_>,
    run: &RunContext,
    owner: &str,
    id: &str,
    event: Option<&EventView>,
    rows: Option<Vec<serde_json::Value>>,
    mut observed: serde_json::Map<String, serde_json::Value>,
) -> Result<(CollectorSpec, Result<ScriptOutput, String>), RunCollectorError> {
    let root = ctx.root;
    let (ext, spec) = find_collector(ctx, owner, id)?;
    let ext_dir = root.join(&ext.path);
    if spec.runtime == CollectorRuntime::Read {
        return Err(RunCollectorError::Failed(format!(
            "collector `{owner}/{id}` reads a provider; run `oxplow.provider.sync` for it"
        )));
    }
    // The last good run's cursor: a failed run keeps it, so the next trigger
    // starts from the same place.
    let cursor = ctx
        .store
        .run_of(owner, id)
        .await
        .map_err(RunCollectorError::Storage)?
        .and_then(|run| run.cursor);
    observed.insert("cursor".into(), cursor.unwrap_or(serde_json::Value::Null));
    if spec.runtime.is_derived() {
        let Some(script) =
            crate::extension::extensions::read_extension_file(root, &ext.path, entry_of(&spec))
        else {
            let missing = format!(
                "collector `{id}`: entry `{}` doesn't exist in the extension",
                entry_of(&spec)
            );
            return Ok((spec, Err(missing)));
        };
        // A script that asks a model spends the person's key each run: its
        // extension needs the `ai` permission.
        if spec.runtime == CollectorRuntime::Starlark && oxplow_script::ai::calls_ai(&script) {
            if let Decision::Denied(why) = run.decide_service("ai.compute") {
                return Err(RunCollectorError::Denied(format!(
                    "collector `{owner}/{id}` calls a model (`ai_*`) in `{}`: {why}",
                    entry_of(&spec)
                )));
            }
        }
        let run = run.clone();
        let mut sources = crate::services::Sources::new(ctx.languages.current()).with_ai(
            ctx.ai.clone(),
            oxplow_domain::uri::build::collector_uri(&ext.namespace, &spec.id),
        );
        if let Some(trees) = &ctx.trees {
            sources = sources.with_tree(crate::services::Trees::From(trees.clone()));
        }
        if let Some(changes) = &ctx.changes {
            sources = sources.with_changes(changes.clone());
        }
        let output = match given(&spec, &run, &script, &sources).await {
            Ok(given) => {
                let input = RunInput {
                    event,
                    rows,
                    observed,
                };
                derive_collector(&ctx.layer, script, &spec, given, input, &run).await
            }
            Err(e) => Err(e),
        };
        return Ok((spec, output));
    }
    // What the program may do, decided and recorded on its run: a denied
    // one stops it before it starts.
    let mut needs = vec![Need::Program(entry_of(&spec).to_string()), Need::Files];
    needs.extend(spec.env.iter().map(|e| Need::Env(e.clone())));
    needs.extend(spec.network.iter().map(|h| Need::Host(h.clone())));
    for need in needs {
        if let Decision::Denied(why) = run.decide(need.clone()) {
            return Ok((spec, Err(format!("collector `{id}`: {need:?}: {why}"))));
        }
    }

    let mut credentials = BTreeMap::new();
    let mut missing = None;
    for name in &spec.credentials {
        // A credential its grant doesn't name is never read from the
        // keychain.
        if let Decision::Denied(why) = run.decide(Need::Credential(name.clone())) {
            missing = Some(format!("credential `{name}`: {why}"));
            continue;
        }
        match credential_value(ctx, owner, name) {
            Ok(Some(v)) => {
                credentials.insert(name.clone(), v);
            }
            // Unset: the script decides (it may have a fallback).
            Ok(None) => {}
            Err(e) => missing = Some(format!("credential `{name}`: {e}")),
        }
    }
    let output = match missing {
        Some(e) => Err(e),
        None => {
            exec_from_deployment(
                &ext_dir,
                &spec,
                credentials,
                &exec_input(event, observed),
                run,
            )
            .await
        }
    };
    Ok((spec, output))
}

/// What running a collector needs, owned: the `oxplow.collector.sync` command
/// holds one (it's registered while `Services` is built).
#[derive(Clone)]
pub struct CollectorRunner {
    pub models: crate::models::Models,
    pub languages: crate::extension::language_set::LanguagesHandle,
    pub project_dir: PathBuf,
    pub store: Arc<SqliteCollectorStore>,
    pub db: oxplow_db::Database,
    pub vocabulary: VocabularyHandle,
    pub secrets: Arc<dyn SecretStore>,
    pub global_dir: PathBuf,
    pub layer: crate::sql_gateway::SqlGateway,
    pub catalog: Arc<crate::extension::extension_catalog::ExtensionCatalog>,
    pub ai: Arc<crate::ai_compute::AiCompute>,
    pub worktrees: Arc<crate::worktrees::WorktreeRouter>,
    /// Runs the project's report collectors (`records:`).
    pub collection: crate::collection::CollectionService,
    /// The fact engine, which runs the collectors that record facts.
    pub metrics: crate::metrics_service::MetricsService,
    /// Reads a change's lines for `change_diff`.
    pub change_diffs: Arc<crate::change_diff::ChangeDiffReader>,
    /// Reads a commit's files for a run whose event is about it.
    pub trees: Arc<crate::trees::Trees>,
}

/// What a store's command just wrote: its own SQLite file, or a file in
/// one of its folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wrote {
    OwnStore,
    /// A file of a declared folder, `path` relative to `root`.
    File {
        root: oxplow_domain::folder_root::FolderRoot,
        path: String,
        op: FileOp,
    },
}

impl CollectorRunner {
    /// Make a store's command's write and observe it at once, as that
    /// command (`run`): the extension's collectors that observe what it
    /// writes are locked before the write and run after it under the same
    /// locks, so no other run (a poll, another write's) can observe this
    /// write first and without the command's anchors; the model shows the
    /// write when the command returns, and its change events are the
    /// command's turn's (`.context/models.md` "Attribution"). What the
    /// observers fail at isn't raised: the write already happened. The
    /// write's result (an object) gets `unobserved`, `[{ collector, reason }]`
    /// for each observer that didn't observe it (disabled, or its run
    /// failed), so the caller knows the model doesn't show the write yet.
    pub async fn observe_write<E>(
        &self,
        run: &RunContext,
        extension: Option<&str>,
        wrote: Wrote,
        write: impl std::future::Future<Output = Result<serde_json::Value, E>>,
    ) -> Result<serde_json::Value, E> {
        use oxplow_config::collectors::ObserverSource;
        let root = self.worktrees.resolve(None).await.into_local_path();
        let ctx = self.collectors(&root);
        let ext = extension.and_then(|name| {
            ctx.catalog
                .unpinned(
                    &root,
                    "a store's write is observed by its declared collectors",
                )
                .iter()
                .find(|e| e.name == name && e.enabled)
                .cloned()
        });
        let mut observers: Vec<(String, String, RunTrigger)> = ext
            .iter()
            .flat_map(|ext| {
                ext.collectors.iter().filter_map(|c| {
                    let trigger = c.trigger.sources().iter().find_map(|source| {
                        match (source, &wrote) {
                            (ObserverSource::Sqlite { path: None }, Wrote::OwnStore) => {
                                Some(RunTrigger::Sqlite)
                            }
                            // A trigger on the folder's root hears it.
                            (
                                ObserverSource::Files { glob, root },
                                Wrote::File {
                                    root: wrote_root,
                                    path,
                                    op,
                                },
                            ) if root == wrote_root => {
                                oxplow_config::collectors::files_matcher(std::slice::from_ref(glob))
                                    .ok()
                                    .filter(|m| m.is_match(path))
                                    .map(|_| {
                                        RunTrigger::Files(vec![FileChange {
                                            path: path.clone(),
                                            op: *op,
                                        }])
                                    })
                            }
                            _ => None,
                        }
                    })?;
                    Some((ext.namespace.clone(), c.id.clone(), trigger))
                })
            })
            .collect();
        // Locks in one order, so two writes never wait on each other.
        observers.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        let mut held = Vec::new();
        for (owner, id, _) in &observers {
            held.push(run_lock(&root, owner, id).lock_owned().await);
        }
        // An outside write to the file (a person's sqlite3) that no trigger
        // has observed yet is nobody's: observed first, with no anchors, so
        // the command's run below takes only the command's change. A files
        // trigger names only the command's paths, so it needs no such run.
        let nobody = RunContext::core(
            oxplow_domain::Actor::System,
            oxplow_domain::run::Mode::External,
        );
        for (owner, id, trigger) in &observers {
            if matches!(trigger, RunTrigger::Sqlite) {
                if let Err(e) = Box::pin(run_collector_held(
                    &ctx,
                    &nobody,
                    owner,
                    id,
                    RunTrigger::Sqlite,
                ))
                .await
                {
                    tracing::warn!(collector = %format!("{owner}/{id}"), error = ?e, "an outside write before a store's write wasn't observed; its next trigger will");
                }
            }
        }
        let mut written = write.await?;
        let mut unobserved = Vec::new();
        for (owner, id, trigger) in observers {
            if let Err(e) = run_collector_held(&ctx, run, &owner, &id, trigger).await {
                let collector = format!("{owner}/{id}");
                tracing::warn!(%collector, error = ?e, "a store's write wasn't observed at once");
                unobserved
                    .push(serde_json::json!({ "collector": collector, "reason": e.to_string() }));
            }
        }
        drop(held);
        if let (false, Some(result)) = (unobserved.is_empty(), written.as_object_mut()) {
            result.insert("unobserved".into(), unobserved.into());
        }
        Ok(written)
    }

    fn collectors<'a>(&'a self, root: &'a Path) -> Collectors<'a> {
        Collectors {
            root,
            project: project_key(&self.project_dir),
            store: &self.store,
            db: self.db.clone(),
            vocabulary: self.vocabulary.clone(),
            secrets: self.secrets.clone(),
            global: &self.global_dir,
            layer: self.layer.clone(),
            catalog: &self.catalog,
            ai: self.ai.clone(),
            trees: Some(crate::revision_tree::RevisionTrees::new(
                std::sync::Arc::new(self.metrics.clone()),
                self.trees.clone(),
                self.worktrees.clone(),
            )),
            changes: Some(self.change_diffs.clone()),
            models: self.models.clone(),
            languages: self.languages.clone(),
        }
    }

    /// Run a collector from the primary worktree (collected data is
    /// project-wide). It never approves. A refused run records its outcome
    /// without collecting rows. A run that collects also announces completion
    /// with `collector.synced`.
    pub async fn sync(
        &self,
        run: &RunContext,
        owner: &str,
        id: &str,
        trigger: RunTrigger,
    ) -> Result<CollectorRunReport, RunCollectorError> {
        // A fact collector (the project's or an extension's that records
        // facts) runs in the fact engine.
        if self
            .metrics
            .fact_collectors()
            .iter()
            .any(|c| c.owner == owner && c.key == id)
        {
            let health = crate::contribution_health::ContributionHealth::new(
                self.db.clone(),
                self.vocabulary.clone(),
            );
            if let Some(reason) = health
                .disabled_reason(&contribution_key(owner, id))
                .await
                .map_err(RunCollectorError::Storage)?
            {
                return Err(RunCollectorError::Disabled(format!(
                    "collector `{owner}/{id}` is disabled: {reason}. A person can enable it \
                     again (`oxplow.contribution.enable`, Settings → Extensions)."
                )));
            }
            // It reads the tree as it is now, not the last snapshot the
            // watcher happened to take.
            self.metrics
                .snapshot_now()
                .await
                .map_err(RunCollectorError::Failed)?;
            let facts = self
                .metrics
                .run_collector_by_key(owner, id, None, run)
                .await
                .map_err(RunCollectorError::Failed)?;
            return Ok(CollectorRunReport {
                owner: owner.to_string(),
                id: id.to_string(),
                row_counts: BTreeMap::new(),
                facts: i64::try_from(facts).unwrap_or(i64::MAX),
                problems: Vec::new(),
            });
        }
        let root = self.worktrees.resolve(None).await.into_local_path();
        run_collector(&self.collectors(&root), run, owner, id, trigger).await
    }
}

/// `collector.sync { collector, thread? }`: run an approved collector now
/// (External: it runs the collector's program or script). Any actor may
/// run it; none approves through it — consent is a person's, in Settings
/// → Data. Run by the system it's the `every:` schedule's run. A project
/// report collector (`records:`) records what it parses in a
/// thread: an agent's own, or the one a person names.
pub const SYNC: &str = "oxplow.collector.sync";

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SyncInput {
    /// The collector (`<extension>/<id>`).
    pub collector: String,
    /// For a report collector: the thread its run is recorded in
    /// (`thr3`); an agent's is always its own.
    #[serde(default)]
    pub thread: Option<String>,
}

/// A collector id's owner (its namespace) and `id` (`work/hot` → `work`, `hot`).
fn collector_parts(collector: &str) -> Result<(String, String), oxplow_domain::CommandError> {
    collector
        .split_once('/')
        .filter(|(owner, id)| !owner.is_empty() && !id.is_empty() && !id.contains('/'))
        .map(|(owner, id)| (owner.to_string(), id.to_string()))
        .ok_or_else(|| oxplow_domain::CommandError::Invalid {
            field: Some("/collector".into()),
            message: format!("`{collector}` isn't a collector id (`<namespace>/<id>`)"),
        })
}

pub fn sync_op(sync: CollectorRunner) -> crate::commands::ops::Op {
    use crate::commands::{Handler, HandlerOutput, Invocation};
    use oxplow_domain::CommandError;
    crate::commands::ops::Op::new(
        "collectors.sync",
        "sync",
        serde_json::to_value(schemars::schema_for!(SyncInput)).expect("schema serializes"),
        false,
        Handler::External(std::sync::Arc::new(move |invocation: Invocation, input| {
            let actor = invocation.actor().clone();
            let run = invocation.run.clone();
            let sync = sync.clone();
            let acting = actor.clone();
            let trigger = match actor {
                oxplow_domain::Actor::System => RunTrigger::Every,
                _ => RunTrigger::Manual,
            };
            Box::pin(async move {
                let input: SyncInput =
                    serde_json::from_value(input).map_err(|e| CommandError::Invalid {
                        field: None,
                        message: e.to_string(),
                    })?;
                let (owner, id) = collector_parts(&input.collector)?;
                let failed = |e: RunCollectorError| match e {
                    RunCollectorError::NotFound => CommandError::Invalid {
                        field: Some("/collector".into()),
                        message: format!(
                            "no collector `{}` in the project's extensions",
                            input.collector
                        ),
                    },
                    RunCollectorError::Denied(m) | RunCollectorError::Disabled(m) => {
                        CommandError::Invalid {
                            field: Some("/collector".into()),
                            message: m,
                        }
                    }
                    RunCollectorError::Failed(m) => CommandError::Failed { message: m },
                    RunCollectorError::Storage(e) => CommandError::from(e),
                };
                if sync.collection.is_report_collector(&owner, &id).await {
                    let thread = crate::commands::thread::acting_thread_of(
                        &acting,
                        input.thread.as_deref(),
                    )?;
                    let recorded = sync
                        .collection
                        .sync_report_collector(
                            &thread,
                            &owner,
                            &id,
                            &run,
                            sync.collection.command_turn(&acting, thread).await,
                        )
                        .await
                        .map_err(failed)?;
                    return Ok(HandlerOutput {
                        result: serde_json::json!({
                            "owner": owner,
                            "id": id,
                            "recorded": recorded.to_json(),
                        }),
                        ..HandlerOutput::default()
                    });
                }
                if input.thread.is_some() {
                    return Err(CommandError::Invalid {
                        field: Some("/thread".into()),
                        message: "`thread` is for a project report collector (`records:`)".into(),
                    });
                }
                let report = sync
                    .sync(&run, &owner, &id, trigger)
                    .await
                    .map_err(failed)?;
                Ok(HandlerOutput {
                    result: serde_json::to_value(report).expect("report serializes"),
                    ..HandlerOutput::default()
                })
            })
        })),
    )
}

/// Run an exec collector's program from its deployment, which never
/// changes: what runs is what was deployed.
async fn exec_from_deployment(
    ext_dir: &Path,
    spec: &CollectorSpec,
    credentials: BTreeMap<String, String>,
    input: &serde_json::Value,
    run: &RunContext,
) -> Result<ScriptOutput, String> {
    let dir = ext_dir.to_path_buf();
    let (input, run) = (
        input.clone(),
        run.clone().within(Budget::with_timeout(COLLECTOR_TIMEOUT)),
    );
    let spec_owned = spec.clone();
    // Where it's enforced, the program's only way out is a proxy that goes
    // just to its declared hosts; the proxy stops when this run ends.
    let proxy = if crate::net_sandbox::enforced() {
        Some(
            crate::net_sandbox::EgressProxy::start(spec.network.clone())
                .await
                .map_err(|e| format!("couldn't start the egress proxy: {e}"))?,
        )
    } else {
        None
    };
    let egress = match &proxy {
        Some(p) => Egress::Sandboxed { proxy_env: p.env() },
        None => Egress::Open,
    };
    let raw = tokio::task::spawn_blocking(move || {
        run.check_authority()?;
        exec_collector(
            &dir,
            &spec_owned,
            &|k| std::env::var(k).ok(),
            &credentials,
            &run,
            &egress,
            &input,
        )
    })
    .await
    .map_err(|e| format!("collector task panicked: {e}"))??;
    Ok(raw)
}

/// Publish `rows` into entities `ext` declares, by entity name, replacing
/// what each held — what a preview seeds before running a page example
/// over them (`oxplow extension test`'s `rows:`). The rows are coerced to
/// the declared columns as a collector's run's are. Never on a project's
/// own database: it replaces what was collected.
pub async fn publish_declared_rows(
    db: &oxplow_db::Database,
    ext: &crate::extension::extensions::Extension,
    rows: &BTreeMap<String, Vec<serde_json::Value>>,
) -> Result<(), DomainError> {
    let mut writes = Vec::new();
    for (name, entity_rows) in rows {
        let declared = ext.collectors.iter().find_map(|spec| {
            spec.entities
                .iter()
                .find(|e| &e.name == name)
                .map(|entity| (spec, entity))
        });
        let Some((spec, entity)) = declared else {
            let names: Vec<&str> = ext
                .collectors
                .iter()
                .flat_map(|c| c.entities.iter().map(|e| e.name.as_str()))
                .collect();
            return Err(DomainError::Invalid(format!(
                "`{}` declares no entity `{name}` (it declares: {})",
                ext.name,
                if names.is_empty() {
                    "none".to_string()
                } else {
                    names.join(", ")
                }
            )));
        };
        let coerced = coerce_rows(entity, entity_rows.clone()).map_err(DomainError::Invalid)?;
        writes.push((
            entity_table(&ext.name, &ext.namespace, spec, entity),
            EntityWrite::Replace(coerced),
        ));
    }
    db.transaction(move |tx| oxplow_db::collector_store::write_rows_tx(tx, &writes).map(|_| ()))
        .await
}

pub(crate) fn declared_entity_tables(
    extensions: &[crate::extension::extensions::Extension],
) -> Vec<EntityTable> {
    extensions
        .iter()
        .filter(|e| e.enabled)
        .flat_map(|ext| {
            ext.collectors.iter().flat_map(move |spec| {
                spec.entities
                    .iter()
                    .map(move |entity| entity_table(&ext.name, &ext.namespace, spec, entity))
            })
        })
        .collect()
}

/// `spec`'s `entity` as the store writes it: file-derived when `spec`
/// reads repo files.
fn entity_table(
    owner: &str,
    namespace: &str,
    spec: &CollectorSpec,
    entity: &EntityDecl,
) -> EntityTable {
    EntityTable {
        from_files: crate::extension::extensions::collector_reads_files(spec),
        extension: owner.to_string(),
        namespace: namespace.to_string(),
        entity: entity.name.clone(),
        view: entity.view.clone(),
        key: entity.key.clone(),
        description: entity_description(owner, entity),
        columns: entity
            .columns
            .iter()
            .map(|c| oxplow_db::EntityColumn {
                name: c.name.clone(),
                stored: stored(c.col_type),
                doc: c.doc.clone(),
            })
            .collect(),
    }
}

fn plan_writes(
    owner: &str,
    namespace: &str,
    spec: &CollectorSpec,
    mut output: ScriptOutput,
) -> Result<Vec<(EntityTable, EntityWrite)>, String> {
    let mut writes = Vec::new();
    for entity in &spec.entities {
        let rows = output.entities.remove(&entity.name);
        let write = match spec.sync {
            // An entity the run didn't mention this run is left empty.
            CollectorSync::Replace => {
                EntityWrite::Replace(coerce_rows(entity, rows.unwrap_or_default())?)
            }
            CollectorSync::Upsert => {
                let deleted = output.deleted.remove(&entity.name).unwrap_or_default();
                // Nothing said about it: leave it alone.
                if rows.is_none() && deleted.is_empty() {
                    continue;
                }
                EntityWrite::Upsert {
                    rows: coerce_rows(entity, rows.unwrap_or_default())?,
                    deleted: coerce_keys(entity, deleted)?,
                }
            }
        };
        writes.push((entity_table(owner, namespace, spec, entity), write));
    }
    Ok(writes)
}

/// An entity's catalog description: its doc (or where it comes from),
/// then the joins it documents.
fn entity_description(owner: &str, entity: &EntityDecl) -> String {
    let mut out = if entity.doc.trim().is_empty() {
        format!(
            "`{}` records collected by the `{owner}` extension.",
            entity.name
        )
    } else {
        entity.doc.trim().to_string()
    };
    for r in &entity.relations {
        out.push_str(&format!(" Joins `{}` on `{}`.", r.to, r.on));
    }
    out
}

/// Coerce tombstone keys to the entity key column's type.
fn coerce_keys(entity: &EntityDecl, keys: Vec<serde_json::Value>) -> Result<Vec<SqlCell>, String> {
    let rows = keys
        .into_iter()
        .map(|k| serde_json::json!({ entity.key.clone(): k }))
        .collect();
    // Reuse the row coercion on one-column rows of just the key.
    let key_only = EntityDecl {
        columns: entity
            .columns
            .iter()
            .filter(|c| c.name == entity.key)
            .cloned()
            .collect(),
        ..entity.clone()
    };
    Ok(coerce_rows(&key_only, rows)?
        .into_iter()
        .filter_map(|mut r| r.pop())
        .collect())
}

#[cfg(test)]
pub(crate) mod tests {
    /// An `AiCompute` with no roles assigned (these sources don't call
    /// models).
    fn no_ai() -> std::sync::Arc<crate::ai_compute::AiCompute> {
        let db = oxplow_db::Database::in_memory();
        let dir = tempfile::tempdir().unwrap();
        let service = crate::ai_service::AiService::for_tests(
            crate::ai_service::test_providers(),
            std::sync::Arc::new(oxplow_db::SqliteAiCallStore::new(db.clone())),
            dir.path(),
        );
        // The settings folders must outlive the service.
        std::mem::forget(dir);
        std::sync::Arc::new(crate::ai_compute::AiCompute::new(
            std::sync::Arc::new(service),
            oxplow_db::SqliteAiResultStore::new(db),
        ))
    }

    use super::*;
    use oxplow_config::collectors::parse_collectors;
    use oxplow_domain::CommandError;
    use serde_json::json;

    /// Runs a collector as a person would.
    async fn reviewed_run(
        ctx: &Collectors<'_>,
        extension: &str,
        source: &str,
    ) -> Result<CollectorRunReport, RunCollectorError> {
        run_collector(
            ctx,
            &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
            extension,
            source,
            RunTrigger::Manual,
        )
        .await
    }

    fn spec(entry: &str, env: &[&str]) -> CollectorSpec {
        let yaml = format!(
            "- id: gh\n  runtime: exec\n  entry: {entry}\n  env: [{}]\n  entities:\n    - name: pr\n      key: number\n      columns: {{ number: int, title: text, score: real, draft: bool, opened_at: time }}\n",
            env.join(", ")
        );
        let (s, e) = parse_collectors(
            &oxplow_config::collectors::Declarer::own("my-gh"),
            &serde_yaml::from_str(&yaml).unwrap(),
            &|_| true,
        );
        assert!(e.is_empty(), "{e:?}");
        s.into_iter().next().unwrap()
    }

    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A preview seeds an entity its extension declares; one it doesn't
    /// is refused, naming the ones it does.
    #[tokio::test]
    async fn rows_are_published_into_a_declared_entity() {
        let dir = tempfile::tempdir().unwrap();
        let ext_dir = dir.path().join(".oxplow/extensions/my-gh");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("extension.yaml"),
            "manifest: 2\nname: my-gh\nintent:\n  purpose: p\ncollectors:\n  - id: gh\n    runtime: starlark\n    entry: gh.star\n    entities:\n      - name: pr\n        key: number\n        columns: { number: int, title: text }\n",
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("gh.star"),
            "def transform(x):\n    return {}\n",
        )
        .unwrap();
        let ext = crate::extension::extensions::load_extensions(dir.path())
            .into_iter()
            .find(|e| e.name == "my-gh")
            .unwrap();
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        let db = oxplow_db::Database::in_memory();
        let rows = BTreeMap::from([(
            "pr".to_string(),
            vec![
                json!({"number": 1, "title": "a"}),
                json!({"number": 2, "title": "b"}),
            ],
        )]);
        publish_declared_rows(&db, &ext, &rows).await.unwrap();
        let n: i64 = db
            .read(|c| {
                c.query_row("SELECT count(*) FROM v_my_gh_pr", [], |r| r.get(0))
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(n, 2);
        let err =
            publish_declared_rows(&db, &ext, &BTreeMap::from([("issue".to_string(), vec![])]))
                .await
                .unwrap_err();
        assert!(
            err.to_string()
                .contains("declares no entity `issue` (it declares: pr)"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn exec_passes_only_declared_env_and_parses_entities() {
        let ext = tempfile::tempdir().unwrap();
        script(
            ext.path(),
            "bin/sync.sh",
            r#"printf '{"entities":{"pr":[{"number":1,"title":"%s|%s"}]}}' "$GH_TOKEN" "$SECRET""#,
        );
        let env = |k: &str| match k {
            "GH_TOKEN" => Some("tok".to_string()),
            "SECRET" => Some("leak".to_string()),
            _ => None,
        };
        let out = exec_collector(
            ext.path(),
            &spec("bin/sync.sh", &["GH_TOKEN"]),
            &env,
            &BTreeMap::new(),
            &RunContext::core(oxplow_domain::Actor::System, Mode::External)
                .within(Budget::with_timeout(Duration::from_secs(10))),
            &Egress::Open,
            &serde_json::json!({}),
        )
        .unwrap();
        assert_eq!(out.entities["pr"][0]["title"], json!("tok|"));
    }

    #[cfg(unix)]
    #[test]
    fn exec_reports_failures_timeouts_and_bad_output() {
        let ext = tempfile::tempdir().unwrap();
        let none = |_: &str| None;
        script(ext.path(), "fail.sh", "echo boom >&2; exit 3");
        let e = exec_collector(
            ext.path(),
            &spec("fail.sh", &[]),
            &none,
            &BTreeMap::new(),
            &RunContext::core(oxplow_domain::Actor::System, Mode::External)
                .within(Budget::with_timeout(Duration::from_secs(10))),
            &Egress::Open,
            &serde_json::json!({}),
        )
        .unwrap_err();
        assert!(e.contains("exit") && e.contains("boom"), "{e}");

        script(ext.path(), "slow.sh", "sleep 5");
        let e = exec_collector(
            ext.path(),
            &spec("slow.sh", &[]),
            &none,
            &BTreeMap::new(),
            &RunContext::core(oxplow_domain::Actor::System, Mode::External)
                .within(Budget::with_timeout(Duration::from_millis(300))),
            &Egress::Open,
            &serde_json::json!({}),
        )
        .unwrap_err();
        assert!(e.contains("timed out"), "{e}");

        script(ext.path(), "junk.sh", "echo not json");
        let e = exec_collector(
            ext.path(),
            &spec("junk.sh", &[]),
            &none,
            &BTreeMap::new(),
            &RunContext::core(oxplow_domain::Actor::System, Mode::External)
                .within(Budget::with_timeout(Duration::from_secs(10))),
            &Egress::Open,
            &serde_json::json!({}),
        )
        .unwrap_err();
        assert!(e.contains("JSON"), "{e}");

        script(
            ext.path(),
            "undeclared.sh",
            r#"echo '{"entities":{"issue":[]}}'"#,
        );
        let e = exec_collector(
            ext.path(),
            &spec("undeclared.sh", &[]),
            &none,
            &BTreeMap::new(),
            &RunContext::core(oxplow_domain::Actor::System, Mode::External)
                .within(Budget::with_timeout(Duration::from_secs(10))),
            &Egress::Open,
            &serde_json::json!({}),
        )
        .unwrap_err();
        assert!(e.contains("issue"), "{e}");

        let e = exec_collector(
            ext.path(),
            &spec("missing.sh", &[]),
            &none,
            &BTreeMap::new(),
            &RunContext::core(oxplow_domain::Actor::System, Mode::External)
                .within(Budget::with_timeout(Duration::from_secs(10))),
            &Egress::Open,
            &serde_json::json!({}),
        )
        .unwrap_err();
        assert!(e.contains("missing.sh"), "{e}");
    }

    #[test]
    fn coerces_rows_to_declared_types() {
        let s = spec("x", &[]);
        let e = &s.entities[0];
        let rows = coerce_rows(
            e,
            vec![json!({"number": 7, "title": "T", "score": 2, "draft": true, "opened_at": "2026-09-27T00:00:00Z", "extra": 1})],
        )
        .unwrap();
        assert_eq!(
            rows,
            vec![vec![
                SqlCell::Int(7),
                SqlCell::Text("T".into()),
                SqlCell::Real(2.0),
                SqlCell::Int(1),
                SqlCell::Text("2026-09-27T00:00:00Z".into())
            ]]
        );
        // Missing optional columns are NULL.
        let rows = coerce_rows(e, vec![json!({"number": 8})]).unwrap();
        assert_eq!(rows[0][1], SqlCell::Null(()));
        // Wrong types and a missing key are errors naming the row + column.
        let err = coerce_rows(e, vec![json!({"number": "seven"})]).unwrap_err();
        assert!(err.contains("row 0") && err.contains("number"), "{err}");
        let err = coerce_rows(e, vec![json!({"title": "no key"})]).unwrap_err();
        assert!(err.contains("key"), "{err}");
        let err = coerce_rows(e, vec![json!([1, 2])]).unwrap_err();
        assert!(err.contains("object"), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_collector_stores_queryable_rows() {
        let root = tempfile::tempdir().unwrap();
        let ext = root.path().join(".oxplow/extensions/my-gh");
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(
            ext.join("extension.yaml"),
            "manifest: 2\nname: my-gh\nintent:\n  purpose: test\npermissions: [process.run]\ncollectors:\n  - id: gh\n    runtime: exec\n    entry: sync.sh\n    entities:\n      - { name: pr, key: number, columns: { number: int, title: text } }\n",
        )
        .unwrap();
        script(
            &ext,
            "sync.sh",
            r#"echo '{"entities":{"pr":[{"number":1,"title":"First"},{"number":2,"title":"Second"}]}}'"#,
        );
        let db = oxplow_db::Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        let secrets = Arc::new(oxplow_ai::secrets::MemorySecrets::default());
        let ctx = Collectors {
            root: root.path(),
            project: "test-project".into(),
            store: &store,
            secrets: secrets.clone(),
            global: root.path(),
            db: db.clone(),
            vocabulary: VocabularyHandle::core(),
            layer: crate::sql_gateway::SqlGateway::new(db.clone()),
            catalog: &Arc::new(
                crate::extension::extension_catalog::ExtensionCatalog::with_state_in_checkout(),
            ),
            ai: no_ai(),
            trees: None,
            changes: None,
            models: Default::default(),
            languages: crate::extension::language_set::LanguagesHandle::shipped(),
        };

        let report = reviewed_run(&ctx, "my_gh", "gh").await.unwrap();
        assert_eq!(report.row_counts["pr"], 2);
        let out = crate::sql_gateway::SqlGateway::new(db)
            .query_sql("SELECT title FROM v_my_gh_pr ORDER BY number", vec![], None)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&out.rows).unwrap(),
            json!([["First"], ["Second"]])
        );

        // A later run replaces the rows…
        run_collector(
            &ctx,
            &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
            "my_gh",
            "gh",
            RunTrigger::Manual,
        )
        .await
        .unwrap();
        // …and a failing run is recorded, keeping the last good rows.
        script(&ext, "sync.sh", "echo nope >&2; exit 1");
        let err = reviewed_run(&ctx, "my_gh", "gh").await.unwrap_err();
        assert!(matches!(err, RunCollectorError::Failed(_)), "{err:?}");
        let st = &store.list_runs().await.unwrap()[0];
        assert_eq!(st.outcome, "failed");
        assert!(st.error.as_deref().unwrap().contains("nope"));
        assert_eq!(st.row_counts["pr"], 2, "last good counts kept");
    }

    #[test]
    fn due_collectors_respect_trigger_disable_and_last_run() {
        let base = spec("x", &[]);
        let listing = |trigger: Trigger, last: Option<&str>| {
            let mut spec = base.clone();
            spec.trigger = trigger;
            CollectorListing {
                owner: "e".into(),
                spec,
                network_enforced: false,
                credentials: vec![],
                disabled: None,
                run: last.map(|t| CollectorRun {
                    owner: "e".into(),
                    id: "gh".into(),
                    outcome: "ok".into(),
                    last_run_at: t.into(),
                    error: None,
                    row_counts: BTreeMap::new(),
                    cursor: None,
                    last_event_id: None,
                    run_id: None,
                }),
            }
        };
        let now = 1_790_000_000_000; // ms
        let iso = |ms: i64| {
            serde_json::to_value(oxplow_domain::Timestamp::from_unix_ms(ms))
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        };
        let every10 = || Trigger::Every { minutes: 10 };
        let long_ago = iso(now - 11 * 60_000);
        let recent = iso(now - 5 * 60_000);
        let cases = vec![
            (listing(every10(), None), true),
            (listing(every10(), Some(&long_ago)), true),
            (listing(every10(), Some(&recent)), false),
            (listing(Trigger::Manual, None), false),
            // A disabled one waits for a person, however due.
            (
                CollectorListing {
                    disabled: Some("3 failures in a row".into()),
                    ..listing(every10(), None)
                },
                false,
            ),
        ];
        for (l, want) in cases {
            let due = due_collectors(std::slice::from_ref(&l), now);
            assert_eq!(
                !due.is_empty(),
                want,
                "{:?} last={:?}",
                l.spec.trigger,
                l.run.as_ref().map(|s| &s.last_run_at)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn exec_injects_credentials_as_env() {
        let ext = tempfile::tempdir().unwrap();
        script(
            ext.path(),
            "bin/sync.sh",
            r#"printf '{"entities":{"pr":[{"number":1,"title":"%s"}]}}' "$GH_PAT""#,
        );
        let creds = BTreeMap::from([("GH_PAT".to_string(), "pat-1".to_string())]);
        let out = exec_collector(
            ext.path(),
            &spec("bin/sync.sh", &[]),
            &|_| None,
            &creds,
            &RunContext::core(oxplow_domain::Actor::System, Mode::External)
                .within(Budget::with_timeout(Duration::from_secs(10))),
            &Egress::Open,
            &serde_json::json!({}),
        )
        .unwrap();
        assert_eq!(out.entities["pr"][0]["title"], json!("pat-1"));
    }

    /// Two extensions declaring the same credential name, each with a
    /// script that echoes it into a row.
    #[cfg(unix)]
    fn two_extensions(root: &Path) {
        for name in ["one", "two"] {
            let ext = root.join(format!(".oxplow/extensions/{name}"));
            std::fs::create_dir_all(&ext).unwrap();
            std::fs::write(
                ext.join("extension.yaml"),
                format!("manifest: 2\nname: {name}\nintent:\n  purpose: test\npermissions: [process.run, secrets:TOKEN]\nconfiguration:\n  version: 1\n  schema:\n    type: object\n    properties:\n      TOKEN: {{ type: string, x-secret: true }}\ncollectors:\n  - id: s\n    runtime: exec\n    entry: sync.sh\n    credentials: [TOKEN]\n    entities:\n      - {{ name: row, key: id, columns: {{ id: int, token: text }} }}\n"),
            )
            .unwrap();
            script(
                &ext,
                "sync.sh",
                r#"printf '{"entities":{"row":[{"id":1,"token":"%s"}]}}' "$TOKEN""#,
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn credentials_come_from_the_keychain_scoped_per_extension() {
        let root = tempfile::tempdir().unwrap();
        two_extensions(root.path());
        let db = oxplow_db::Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        let secrets = Arc::new(oxplow_ai::secrets::MemorySecrets::default());
        let ctx = Collectors {
            root: root.path(),
            project: "test-project".into(),
            store: &store,
            secrets: secrets.clone(),
            global: root.path(),
            db: db.clone(),
            vocabulary: VocabularyHandle::core(),
            layer: crate::sql_gateway::SqlGateway::new(db.clone()),
            catalog: &Arc::new(
                crate::extension::extension_catalog::ExtensionCatalog::with_state_in_checkout(),
            ),
            ai: no_ai(),
            trees: None,
            changes: None,
            models: Default::default(),
            languages: crate::extension::language_set::LanguagesHandle::shipped(),
        };

        let list = list_collectors(&ctx).await.unwrap();
        assert_eq!(
            list[0].credentials,
            vec![CredentialStatus {
                name: "TOKEN".into(),
                set: false
            }]
        );

        set_credential(&ctx, "one", "TOKEN", Some("secret-one")).unwrap();
        let list = list_collectors(&ctx).await.unwrap();
        let one = list.iter().find(|l| l.owner == "one").unwrap();
        let two = list.iter().find(|l| l.owner == "two").unwrap();
        assert!(one.credentials[0].set);
        assert!(!two.credentials[0].set, "scoped to its extension");
        assert!(!serde_json::to_string(&list).unwrap().contains("secret-one"));
        // Another project with an extension of the same name doesn't see it.
        let other_root = tempfile::tempdir().unwrap();
        two_extensions(other_root.path());
        let elsewhere = Collectors {
            root: other_root.path(),
            project: "another-project".into(),
            store: &store,
            secrets: secrets.clone(),
            global: root.path(),
            db: db.clone(),
            vocabulary: VocabularyHandle::core(),
            layer: crate::sql_gateway::SqlGateway::new(db.clone()),
            catalog: &Arc::new(
                crate::extension::extension_catalog::ExtensionCatalog::with_state_in_checkout(),
            ),
            ai: no_ai(),
            trees: None,
            changes: None,
            models: Default::default(),
            languages: crate::extension::language_set::LanguagesHandle::shipped(),
        };
        let other = list_collectors(&elsewhere).await.unwrap();
        assert!(
            !other.iter().find(|l| l.owner == "one").unwrap().credentials[0].set,
            "credentials are scoped to the project"
        );

        reviewed_run(&ctx, "one", "s").await.unwrap();
        reviewed_run(&ctx, "two", "s").await.unwrap();
        let out = crate::sql_gateway::SqlGateway::new(db)
            .query_sql(
                "SELECT (SELECT token FROM v_one_row), (SELECT token FROM v_two_row)",
                vec![],
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&out.rows).unwrap(),
            json!([["secret-one", ""]]),
            "the other extension's same-named credential isn't visible"
        );

        // Only declared names can be set, and None clears.
        let err = set_credential(&ctx, "one", "OTHER", Some("x")).unwrap_err();
        assert!(err.to_string().contains("OTHER"), "{err}");
        assert!(set_credential(&ctx, "nope", "TOKEN", Some("x")).is_err());
        set_credential(&ctx, "one", "TOKEN", None).unwrap();
        assert!(!list_collectors(&ctx).await.unwrap()[0].credentials[0].set);
    }

    async fn task_db() -> oxplow_db::Database {
        let db = oxplow_db::Database::in_memory();
        db.transaction(|c| {
            c.execute_batch(
                "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
                   VALUES (1, 'primary', 'p', 'main', 'refs/heads/main', 'local', '/r', '2026-01-01', '2026-01-01');
                 INSERT INTO threads (id, stream_id, title, created_at, updated_at, closed_at, mark) VALUES
                   (1, 1, 'Fix login', '2026-01-01', '2026-01-01', NULL, 'red'),
                   (2, 1, 'Tidy docs', '2026-01-01', '2026-01-01', NULL, 'green'),
                   (3, 1, 'Ship it', '2026-01-01', '2026-01-01', '2026-02-01', 'red');",
            )
            .map_err(|e| DomainError::Invalid(e.to_string()))
        })
        .await
        .unwrap();
        db
    }

    fn extension(root: &Path, name: &str, manifest: &str, files: &[(&str, &str)]) {
        let ext = root.join(format!(".oxplow/extensions/{name}"));
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(ext.join("extension.yaml"), manifest).unwrap();
        for (path, body) in files {
            let p = ext.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
    }

    /// A command that runs an entity collector whose script asks a model
    /// nests the bus, the collector run and the model call, and that whole
    /// nest fits tokio's default 2 MiB thread stack in a debug build: no
    /// thread here gets more.
    #[test]
    fn a_collector_calling_a_model_through_the_command_fits_a_default_stack() {
        std::thread::Builder::new()
            .name("default-stack".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async {
                        let fx = crate::test_fixtures::services_with_thread().await;
                        let svc = &fx.svc;
                        let reply = json!({ "answers": { "label": { "type": "choice", "choice": "bug", "probabilities": { "bug": 0.9, "feature": 0.1 } } } });
                        let (base, _) = oxplow_ai_fake::mock(
                            "/chat/completions",
                            200,
                            json!({ "choices": [{ "index": 0, "finish_reason": "stop", "message": { "role": "assistant", "content": reply.to_string() } }], "usage": { "prompt_tokens": 4, "completion_tokens": 2 } }),
                        )
                        .await;
                        svc.ai
                            .save_provider(
                                crate::ai_service::ProviderConfig {
                                    id: "openai_compatible".into(),
                                    kind: "openai_compatible".into(),
                                    base_url: Some(base),
                                },
                                None,
                            )
                            .unwrap();
                        svc.ai
                            .set_role(
                                &oxplow_ai::config::Role::DECIDE,
                                Some(crate::ai_service::RoleBinding::new("openai_compatible", "x")),
                            )
                            .unwrap();
                        extension(
                            &svc.layout.project_dir,
                            "work",
                            "manifest: 2\nname: work\nintent:\n  purpose: test\npermissions: [ai.compute]\ncollectors:\n  - id: star\n    runtime: starlark\n    entry: kind.star\n    input: \"SELECT 'a' AS uri\"\n    entities:\n      - { name: kind, key: uri, columns: { uri: text, kind: text } }\n",
                            &[(
                                "kind.star",
                                "def transform(input):\n    rows = []\n    for r in input[\"rows\"]:\n        a = ai_classify(\"is this a bug?\", [\"bug\", \"feature\"])\n        rows.append({\"uri\": r[\"uri\"], \"kind\": a[\"label\"]})\n    return {\"entities\": {\"kind\": rows}}\n",
                            )],
                        );
                        crate::test_fixtures::activate_with_problems(svc).await;
                        let out = svc
                            .commands
                            .run(
                                &oxplow_domain::Actor::Human,
                                SYNC,
                                json!({ "collector": "work/star" }),
                                false,
                            )
                            .await
                            .unwrap();
                        assert_eq!(out.result["rowCounts"]["kind"], 1, "{out:?}");
                    });
            })
            .unwrap()
            .join()
            .expect("the nest fits a 2 MiB stack");
    }

    /// The command names a collector by its ref: a string that isn't a
    /// collector ref (or has no `<extension>/<id>`) is refused at
    /// `/collector`, and an unknown collector is not found.
    #[tokio::test]
    async fn sync_takes_a_collector_ref() {
        let fx = crate::test_fixtures::services_with_thread().await;
        for bad in [
            "work/bad",
            "oxplow:oxplow/request?id=req1",
            "oxplow:oxplow/collector?collector=nowhere",
        ] {
            let err = fx
                .svc
                .commands
                .run(
                    &oxplow_domain::Actor::Human,
                    SYNC,
                    json!({ "collector": bad }),
                    false,
                )
                .await
                .unwrap_err();
            assert!(
                matches!(&err, CommandError::Invalid { field: Some(f), .. } if f == "/collector"),
                "{bad}: {err:?}"
            );
        }
        let err = fx
            .svc
            .commands
            .run(
                &oxplow_domain::Actor::Human,
                SYNC,
                json!({ "collector": "ghost/none" }),
                false,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&err, CommandError::Invalid { message, .. } if message.contains("no collector")),
            "{err:?}"
        );
    }

    /// A collector's `models` output fills the shared models its extension
    /// fills, with its run: the rows land, the run's counts name them, and
    /// its `cursor` is kept for the next run.
    #[tokio::test]
    async fn a_collectors_models_output_fills_the_model_and_keeps_its_cursor() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        // The owner declares the model, its resource and its change event;
        // the store fills it.
        extension(
            &root,
            "shelf",
            "manifest: 2\nname: shelf\nintent:\n  purpose: test\nresources:\n  - name: book\n    description: A book.\n    label: Book\n    params: { store: { required: true }, id: { required: true } }\nmodels:\n  - name: book\n    resource: book\n    open: true\n    key: id\n    change_event: shelf.book.changed\n    columns: { id: text, title: text }\n",
            &[],
        );
        extension(
            &root,
            "shelves",
            "manifest: 2\nname: shelves\nintent:\n  purpose: test\nrequires: [shelf]\nfills:\n  - model: shelf/book\n    stores: [shelves]\n    fields: [{ name: rating, title: Rating, kind: number }]\ncollectors:\n  - id: books\n    runtime: starlark\n    entry: books.star\n",
            &[(
                "books.star",
                "def transform(x):\n    return {\"models\": [{\"model\": \"shelf/book\", \"store\": \"shelves\", \"snapshot\": [{\"id\": \"dune\", \"title\": \"Dune\"}]}], \"cursor\": {\"n\": 1}}\n",
            )],
        );
        let problems = crate::test_fixtures::activate_with_problems(&fx.svc).await;
        assert!(problems.is_empty(), "{problems:?}");
        let declared: String = fx
            .svc
            .db
            .read(|tx| {
                tx.query_row(
                    "SELECT namespace || ':' || name || ':' || kind FROM v_model_field_decl \
                     WHERE model = 'shelf/book'",
                    [],
                    |r| r.get(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(
            declared, "shelves:rating:number",
            "the store's field is published"
        );
        let out = fx
            .svc
            .commands
            .run(
                &oxplow_domain::Actor::Human,
                SYNC,
                json!({ "collector": "shelves/books" }),
                false,
            )
            .await
            .unwrap();
        assert!(
            out.result.to_string().contains("shelf/book.upserted"),
            "{}",
            out.result
        );
        let (title, cursor): (String, String) = fx
            .svc
            .db
            .read(|tx| {
                let title = tx
                    .query_row("SELECT title FROM v_shelf_book", [], |r| r.get(0))
                    .map_err(oxplow_db::map_sql_err)?;
                let cursor = tx
                    .query_row(
                        "SELECT cursor_json FROM collector_checkpoint WHERE id = 'books'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                Ok((title, cursor))
            })
            .await
            .unwrap();
        assert_eq!(title, "Dune");
        assert_eq!(cursor, r#"{"n":1}"#);
        let changed: Vec<_> = fx
            .svc
            .event_log_store
            .read_after(0, 1000)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.envelope.event_type == "shelf.book.changed")
            .collect();
        assert_eq!(changed.len(), 1);
        assert_eq!(
            changed[0].envelope.payload["uri"],
            "oxplow:shelf/book?id=dune&store=shelves"
        );
    }

    /// P7.C2: three failed runs in a row disable a collector; then
    /// `oxplow.collector.sync` refuses it naming the reason, and
    /// `oxplow.contribution.enable` lets it run again. An agent may enable it.
    #[tokio::test]
    async fn a_collector_failing_three_runs_is_disabled_until_enabled() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        extension(
            &root,
            "work",
            "manifest: 2\nname: work\nintent:\n  purpose: test\ncollectors:\n  - id: bad\n    runtime: starlark\n    entry: bad.star\n    entities:\n      - { name: hot, key: id, columns: { id: int } }\n",
            &[("bad.star", "def transform(input):\n    return 1 // 0\n")],
        );
        crate::test_fixtures::activate_with_problems(&fx.svc).await;
        let sync = || {
            fx.svc.commands.run(
                &oxplow_domain::Actor::Human,
                SYNC,
                json!({ "collector": "work/bad" }),
                false,
            )
        };
        for _ in 0..3 {
            let err = sync().await.unwrap_err();
            assert!(matches!(err, CommandError::Failed { .. }), "{err:?}");
        }
        let err = sync().await.unwrap_err();
        assert!(
            matches!(&err, CommandError::Invalid { message, .. }
                if message.contains("is disabled") && message.contains("3 failures in a row")),
            "{err:?}"
        );
        let listings = list_collectors(&Collectors::of(&fx.svc, &root))
            .await
            .unwrap();
        let bad = listings.iter().find(|l| l.owner == "work").unwrap();
        assert!(bad.disabled.is_some());
        assert!(due_collectors(&listings, i64::MAX).is_empty());

        let enable = json!({ "namespace": "work", "kind": "collector", "contribution": "bad" });
        let agent = oxplow_domain::Actor::Agent {
            session_id: None,
            thread_id: Some(fx.thread),
            stream_id: None,
        };
        // An agent may enable it too.
        fx.svc
            .commands
            .run(&agent, crate::contribution_health::ENABLE, enable, false)
            .await
            .unwrap();
        // Enabled: it runs (and fails) again rather than being refused.
        let err = sync().await.unwrap_err();
        assert!(matches!(err, CommandError::Failed { .. }), "{err:?}");
    }

    /// A scheduled run is the `oxplow.collector.sync` command like every other run
    /// (the UI's, a page action's, MCP's), so it's audited as the system's
    /// and logs `command.executed` — one mechanism, not a second path
    /// around the bus.
    #[tokio::test]
    async fn the_scheduler_runs_collector_sync_through_the_bus() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        extension(
            &root,
            "work",
            "manifest: 2\nname: work\nintent:\n  purpose: test\ncollectors:\n  - id: star\n    runtime: starlark\n    entry: hot.star\n    on: { every: 10m }\n    input: \"SELECT uri, title FROM v_thread\"\n    entities:\n      - { name: hot, key: uri, columns: { uri: text, title: text } }\n",
            &[(
                "hot.star",
                "def transform(input):\n    return {\"entities\": {\"hot\": [{\"uri\": r[\"uri\"], \"title\": r[\"title\"]} for r in input[\"rows\"]]}}\n",
            )],
        );
        crate::test_fixtures::activate_with_problems(&fx.svc).await;
        let ran = run_due_collectors(&fx.svc).await;
        assert_eq!(ran, vec![("work".to_string(), "star".to_string())]);
        let audits = oxplow_db::SqliteCommandRunStore::new(fx.svc.db.clone())
            .list_recent(10)
            .await
            .unwrap();
        let sync = audits
            .iter()
            .find(|a| a.command == SYNC)
            .expect("the scheduled run is audited");
        assert_eq!(
            sync.actor_kind,
            oxplow_domain::events::schema::ActorKind::System
        );
        assert!(sync.error.is_none(), "{:?}", sync.error);
        // It ran: its run says so, logged as the schedule's, and it isn't
        // due again.
        let listings = list_collectors(&Collectors::of(&fx.svc, &root))
            .await
            .unwrap();
        let ran = listings.iter().find(|l| l.owner == "work").unwrap();
        assert_eq!(ran.run.as_ref().unwrap().outcome, "ok");
        let trigger: String = fx
            .svc
            .db
            .read(|c| {
                c.query_row(
                    "SELECT json_extract(payload, '$.trigger') FROM event_log WHERE type = 'collector.synced'",
                    [],
                    |r| r.get(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(trigger, "every");
        assert!(run_due_collectors(&fx.svc).await.is_empty());

        // P7 review: the schedule says when it's next due — its
        // run plus ten minutes plus the scheduler's tick — so a missed run
        // reads unfresh.
        let (due, fresh) = due_and_fresh(&fx.svc, "work", "star").await;
        let due = oxplow_domain::Timestamp::parse(&due.expect("next_due_at is set"))
            .unwrap()
            .unix_ms();
        let expected = oxplow_domain::Timestamp::now().unix_ms() + 11 * 60_000;
        assert!((expected - due).abs() < 30_000, "{due} vs {expected}");
        assert!(fresh);
    }

    /// `v_contribution_health`'s `next_due_at` and `fresh` for a contribution.
    pub(crate) async fn due_and_fresh(
        svc: &crate::Services,
        extension: &str,
        contribution: &str,
    ) -> (Option<String>, bool) {
        let (extension, contribution) = (extension.to_string(), contribution.to_string());
        svc.db
            .read(move |c| {
                c.query_row(
                    "SELECT next_due_at, fresh FROM v_contribution_health
                     WHERE namespace = ?1 AND contribution = ?2",
                    [extension, contribution],
                    |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1)),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap()
    }

    /// An input without a bound is complete or the run fails; one that
    /// declares `limit` hands over that many rows and says whether that was
    /// all of them.
    #[tokio::test]
    async fn a_bounded_input_says_whether_it_is_complete() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let count = |limit: Option<usize>| {
            let limit = limit.map(|l| format!(", limit: {l}")).unwrap_or_default();
            format!(
                "- id: count\n  runtime: jaq\n  entry: count.jq\n  input: {{ sql: \"WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 5) SELECT x FROM n\"{limit} }}\n  entities:\n    - {{ name: seen, key: n, columns: {{ n: int, complete: text }} }}\n"
            )
        };
        let script =
            r#"{entities: {seen: [{n: (.rows | length), complete: (.complete | tostring)}]}}"#;
        let seen = |yaml: String| {
            let svc = &fx.svc;
            async move {
                let v: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
                let (specs, errors) = oxplow_config::collectors::parse_collectors(
                    &oxplow_config::collectors::Declarer::own("x"),
                    &v,
                    &|_| true,
                );
                assert!(errors.is_empty(), "{errors:?}");
                match dry_run_collector(
                    &svc.sql,
                    &specs[0],
                    Some(script.into()),
                    None,
                    None,
                    svc.languages.current(),
                )
                .await
                {
                    DryRun::Output(out) => out.entities["seen"][0].clone(),
                    other => panic!("{other:?}"),
                }
            }
        };
        assert_eq!(
            seen(count(Some(3))).await,
            serde_json::json!({ "n": 3, "complete": "false" })
        );
        assert_eq!(
            seen(count(Some(5))).await,
            serde_json::json!({ "n": 5, "complete": "true" })
        );
        // No bound: every row, and no `complete` to check.
        assert_eq!(
            seen(count(None)).await,
            serde_json::json!({ "n": 5, "complete": "null" })
        );
    }

    /// A preview can be given the event an `on:` collector reacts to, as
    /// a fixture writes it: the script gets the event envelope; a fixture
    /// that couldn't happen fails the preview, saying why.
    #[tokio::test]
    async fn a_preview_takes_the_event_it_reacts_to() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        extension(
            &root,
            "work",
            "manifest: 2\nname: work\nintent:\n  purpose: test\ncollectors:\n  - id: seen\n    runtime: starlark\n    entry: seen.star\n    on: [thread.checkpoint]\n    entities:\n      - { name: seen, key: k, columns: { k: text, v: int, source: text, turn: int } }\n",
            &[(
                "seen.star",
                "def transform(input):\n    e = input[\"event\"]\n    return {\"entities\": {\"seen\": [{\"k\": \"x\", \"v\": e[\"v\"], \"source\": e[\"source\"], \"turn\": e[\"anchors\"][\"turn_id\"]}]}}\n",
            )],
        );
        crate::test_fixtures::activate_with_problems(&fx.svc).await;
        let ctx = Collectors::of(&fx.svc, &root);
        let event = serde_json::json!({
            "type": "thread.checkpoint",
            "payload": { "thread": "thr1", "turn": "trn7", "reason": "turn_end",
                         "snapshot": 1, "changed": true, "writing_tools": 1 },
            "anchors": { "thread_id": "thr1", "turn_id": 7 },
        });
        let preview = preview_collector(&ctx, "work", "seen", Some(&event), None)
            .await
            .unwrap();
        assert_eq!(
            preview.entities[0].rows,
            vec![vec![
                SqlCell::Text("x".into()),
                SqlCell::Int(2),
                SqlCell::Text("fixture".into()),
                SqlCell::Int(7),
            ]]
        );
        let bad = serde_json::json!({ "type": "thread.checkpoint", "v": 4 });
        match preview_collector(&ctx, "work", "seen", Some(&bad), None).await {
            Err(RunCollectorError::Failed(m)) => {
                assert!(m.contains("its event: event: `thread.checkpoint@4`"), "{m}")
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn derived_sources_transform_their_input() {
        let root = tempfile::tempdir().unwrap();
        let entity =
            "    entities:\n      - { name: hot, key: uri, columns: { uri: text, title: text } }\n";
        extension(
            root.path(),
            "work",
            &format!(
                "manifest: 2\nname: work\nintent:\n  purpose: test\ncollectors:\n  - id: star\n    runtime: starlark\n    entry: hot.star\n    input: \"SELECT uri, title, mark AS priority FROM v_thread WHERE closed_at IS NULL\"\n{entity}  - id: jq\n    runtime: jaq\n    entry: hot.jq\n    input: \"SELECT uri, title FROM v_thread\"\n    entities:\n      - {{ name: upper, key: uri, columns: {{ uri: text, title: text }} }}\n"
            ),
            &[
                (
                    "hot.star",
                    "def transform(input):\n    return {\"entities\": {\"hot\": [{\"uri\": r[\"uri\"], \"title\": r[\"title\"]} for r in input[\"rows\"] if r[\"priority\"] == \"red\"]}}\n",
                ),
                (
                    "hot.jq",
                    "{entities: {upper: [.rows[] | {uri, title: (.title | ascii_upcase)}]}}",
                ),
            ],
        );
        let db = task_db().await;
        let store = SqliteCollectorStore::new(db.clone());
        let secrets = Arc::new(oxplow_ai::secrets::MemorySecrets::default());
        let ctx = Collectors {
            root: root.path(),
            project: "test-project".into(),
            store: &store,
            secrets: secrets.clone(),
            global: root.path(),
            db: db.clone(),
            vocabulary: VocabularyHandle::core(),
            layer: crate::sql_gateway::SqlGateway::new(db.clone()),
            catalog: &Arc::new(
                crate::extension::extension_catalog::ExtensionCatalog::with_state_in_checkout(),
            ),
            ai: no_ai(),
            trees: None,
            changes: None,
            models: Default::default(),
            languages: crate::extension::language_set::LanguagesHandle::shipped(),
        };
        let report = run_collector(
            &ctx,
            &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
            "work",
            "star",
            RunTrigger::Manual,
        )
        .await
        .unwrap();
        assert_eq!(report.row_counts["hot"], 1);
        run_collector(
            &ctx,
            &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
            "work",
            "jq",
            RunTrigger::Manual,
        )
        .await
        .unwrap();
        let out = crate::sql_gateway::SqlGateway::new(db)
            .query_sql(
                "SELECT (SELECT title FROM v_work_hot), (SELECT group_concat(title, ',') FROM v_work_upper)",
                vec![],
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&out.rows).unwrap(),
            json!([["Fix login", "FIX LOGIN,TIDY DOCS,SHIP IT"]])
        );
    }

    /// A derived source's `ai_classify` is a recorded computation — six
    /// calls on one text, one model call, recorded as the source, on the
    /// AI profile it names (bound to its own model). A script
    /// that calls a model spends the person's key each run, so its
    /// extension declares `permissions: [ai.compute]`.
    #[tokio::test]
    async fn a_derived_sources_ai_classify_on_one_text_is_one_call() {
        use crate::ai_service::{ProviderConfig, Role, RoleBinding};
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join(".oxplow");
        extension(
            root.path(),
            "work",
            "manifest: 2\nname: work\nintent:\n  purpose: test\npermissions: [ai.compute]\nai_profiles:\n  - { id: sort, description: Sorts., fallback: decide }\ncollectors:\n  - id: star\n    runtime: starlark\n    entry: kind.star\n    input: \"SELECT uri, title FROM v_thread\"\n    entities:\n      - { name: kind, key: uri, columns: { uri: text, kind: text } }\n",
            &[(
                "kind.star",
                "def transform(input):\n    rows = []\n    for r in input[\"rows\"]:\n        a = ai_classify(\"is this a bug?\", [\"bug\", \"feature\"], role = \"sort\")\n        b = ai_classify(\"is this a bug?\", [\"bug\", \"feature\"], role = \"sort\")\n        rows.append({\"uri\": r[\"uri\"], \"kind\": a[\"label\"] if a == b else \"differs\"})\n    return {\"entities\": {\"kind\": rows}}\n",
            )],
        );
        let db = task_db().await;
        let reply = json!({ "answers": { "label": { "type": "choice", "choice": "bug", "probabilities": { "bug": 0.9, "feature": 0.1 } } } });
        let (base, _) = oxplow_ai_fake::mock(
            "/chat/completions",
            200,
            json!({ "choices": [{ "index": 0, "finish_reason": "stop", "message": { "role": "assistant", "content": reply.to_string() } }], "usage": { "prompt_tokens": 4, "completion_tokens": 2 } }),
        )
        .await;
        // One project boundary: the layer and the model calls share it.
        let activation =
            std::sync::Arc::new(crate::extension::extension_activation::ExtensionActivation::new());
        let ai = std::sync::Arc::new(
            crate::ai_service::AiService::for_tests(
                crate::ai_service::test_providers(),
                std::sync::Arc::new(oxplow_db::SqliteAiCallStore::new(db.clone())),
                &state.join("global-config"),
            )
            .with_activation(activation.clone()),
        );
        ai.save_provider(
            ProviderConfig {
                id: "openai_compatible".into(),
                kind: "openai_compatible".into(),
                base_url: Some(base),
            },
            None,
        )
        .unwrap();
        ai.set_role(
            &Role::DECIDE,
            Some(RoleBinding::new("openai_compatible", "x")),
        )
        .unwrap();
        ai.set_profiles(std::sync::Arc::new(|| {
            vec![oxplow_ai::config::AiProfile {
                namespace: "work".into(),
                name: "sort".into(),
                description: "Sorts.".into(),
                fallback: oxplow_ai::config::BuiltinRole::Decide,
                features: vec![],
            }]
        }));
        ai.set_role(
            &Role::parse("work/sort").unwrap(),
            Some(RoleBinding::new("openai_compatible", "y")),
        )
        .unwrap();
        let store = SqliteCollectorStore::new(db.clone());
        let secrets = Arc::new(oxplow_ai::secrets::MemorySecrets::default());
        let ctx = Collectors {
            root: root.path(),
            project: "test-project".into(),
            store: &store,
            secrets: secrets.clone(),
            global: root.path(),
            db: db.clone(),
            vocabulary: VocabularyHandle::core(),
            layer: crate::sql_gateway::SqlGateway::new(db.clone()).with_activation(activation),
            catalog: &Arc::new(
                crate::extension::extension_catalog::ExtensionCatalog::with_state_in_checkout(),
            ),
            ai: std::sync::Arc::new(crate::ai_compute::AiCompute::new(
                ai,
                oxplow_db::SqliteAiResultStore::new(db.clone()),
            )),
            trees: None,
            changes: None,
            models: Default::default(),
            languages: crate::extension::language_set::LanguagesHandle::shipped(),
        };
        let report = reviewed_run(&ctx, "work", "star").await.unwrap();
        assert_eq!(report.row_counts["kind"], 3);
        let out = crate::sql_gateway::SqlGateway::new(db)
            .query_sql(
                "SELECT (SELECT group_concat(DISTINCT kind) FROM v_work_kind), \
                        (SELECT count(*) FROM v_ai_call), (SELECT caller FROM v_ai_call), \
                        (SELECT op || ' ' || role || ' ' || model FROM v_ai_result)",
                vec![],
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&out.rows).unwrap(),
            json!([[
                "bug",
                1,
                "oxplow:oxplow/collector?collector=work/star",
                "classify work/sort y"
            ]])
        );
    }

    /// A preview runs the source as its worktree has it and returns the
    /// rows, storing nothing: source data is project-wide, so an agent in
    /// a worktree stream checks its source without overwriting it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_preview_returns_rows_and_stores_nothing() {
        let root = tempfile::tempdir().unwrap();
        extension(
            root.path(),
            "work",
            "manifest: 2\nname: work\nintent:\n  purpose: test\npermissions: [process.run]\ncollectors:\n  - id: star\n    runtime: starlark\n    entry: hot.star\n    input: \"SELECT uri, title, mark AS priority FROM v_thread WHERE closed_at IS NULL\"\n    entities:\n      - { name: hot, key: uri, columns: { uri: text, title: text } }\n  - id: sh\n    runtime: exec\n    entry: sync.sh\n    entities:\n      - { name: raw, key: id, columns: { id: int } }\n",
            &[(
                "hot.star",
                "def transform(input):\n    return {\"entities\": {\"hot\": [{\"uri\": r[\"uri\"], \"title\": r[\"title\"]} for r in input[\"rows\"] if r[\"priority\"] == \"red\"]}}\n",
            )],
        );
        script(
            &root.path().join(".oxplow/extensions/work"),
            "sync.sh",
            r#"echo '{"entities":{"raw":[{"id":1}]}}'"#,
        );
        let db = task_db().await;
        let store = SqliteCollectorStore::new(db.clone());
        let secrets = Arc::new(oxplow_ai::secrets::MemorySecrets::default());
        let ctx = Collectors {
            root: root.path(),
            project: "test-project".into(),
            store: &store,
            secrets: secrets.clone(),
            global: root.path(),
            db: db.clone(),
            vocabulary: VocabularyHandle::core(),
            layer: crate::sql_gateway::SqlGateway::new(db.clone()),
            catalog: &Arc::new(
                crate::extension::extension_catalog::ExtensionCatalog::with_state_in_checkout(),
            ),
            ai: no_ai(),
            trees: None,
            changes: None,
            models: Default::default(),
            languages: crate::extension::language_set::LanguagesHandle::shipped(),
        };
        let preview = preview_collector(&ctx, "work", "star", None, None)
            .await
            .unwrap();
        assert_eq!(preview.entities.len(), 1);
        let hot = &preview.entities[0];
        assert_eq!(
            (hot.entity.as_str(), hot.view.as_str()),
            ("hot", "v_work_hot")
        );
        assert_eq!(hot.columns, vec!["uri", "title"]);
        assert_eq!(
            serde_json::to_value(&hot.rows).unwrap(),
            json!([["oxplow:oxplow/thread?id=thr1", "Fix login"]])
        );
        assert_eq!(hot.total, 1);
        assert!(
            store.list_runs().await.unwrap().is_empty(),
            "no run recorded"
        );
        assert!(
            crate::sql_gateway::SqlGateway::new(db)
                .query_sql("SELECT * FROM v_work_hot", vec![], None)
                .await
                .is_err(),
            "nothing stored"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn upsert_sources_update_by_key_and_tombstone() {
        let root = tempfile::tempdir().unwrap();
        extension(
            root.path(),
            "inc",
            "manifest: 2\nname: inc\nintent:\n  purpose: test\npermissions: [process.run]\ncollectors:\n  - id: s\n    runtime: exec\n    entry: sync.sh\n    sync: upsert\n    entities:\n      - { name: item, key: id, columns: { id: int, title: text } }\n      - { name: other, key: id, columns: { id: int } }\n",
            &[],
        );
        let ext = root.path().join(".oxplow/extensions/inc");
        let db = task_db().await;
        let store = SqliteCollectorStore::new(db.clone());
        let secrets = Arc::new(oxplow_ai::secrets::MemorySecrets::default());
        let ctx = Collectors {
            root: root.path(),
            project: "test-project".into(),
            store: &store,
            secrets: secrets.clone(),
            global: root.path(),
            db: db.clone(),
            vocabulary: VocabularyHandle::core(),
            layer: crate::sql_gateway::SqlGateway::new(db.clone()),
            catalog: &Arc::new(
                crate::extension::extension_catalog::ExtensionCatalog::with_state_in_checkout(),
            ),
            ai: no_ai(),
            trees: None,
            changes: None,
            models: Default::default(),
            languages: crate::extension::language_set::LanguagesHandle::shipped(),
        };
        script(
            &ext,
            "sync.sh",
            r#"echo '{"entities":{"item":[{"id":1,"title":"a"},{"id":2,"title":"b"}],"other":[{"id":9}]}}'"#,
        );
        reviewed_run(&ctx, "inc", "s").await.unwrap();
        script(
            &ext,
            "sync.sh",
            r#"echo '{"entities":{"item":[{"id":2,"title":"B"},{"id":3,"title":"c"}]},"deleted":{"item":[1]}}'"#,
        );
        let report = reviewed_run(&ctx, "inc", "s").await.unwrap();
        assert_eq!(
            report.row_counts["item"], 2,
            "counts are the entity's total"
        );
        let out = crate::sql_gateway::SqlGateway::new(db)
            .query_sql(
                "SELECT (SELECT group_concat(id || title, ',') FROM (SELECT * FROM v_inc_item ORDER BY id)), (SELECT count(*) FROM v_inc_other)",
                vec![],
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&out.rows).unwrap(),
            json!([["2B,3c", 1]]),
            "an entity the run didn't mention is left alone"
        );
    }

    /// P9.D2: an exec collector's stdout is parsed like a script's
    /// result, so its `events` meet the same check — and a collector with
    /// no extension to declare types in can't emit any.
    #[test]
    fn printed_events_are_parsed_and_only_an_extensions_collector_may_emit() {
        let s = spec("x.sh", &[]);
        let out = ScriptOutput::parse(
            &s,
            json!({"entities": {}, "events": [{"type": "my_gh.merged", "payload": {"n": 1}}]}),
        )
        .unwrap();
        assert_eq!(out.events.len(), 1);
        let unknown = ScriptOutput::parse(
            &s,
            json!({"entities": {}, "events": [{"type": "my_gh.merged", "payload": {}, "extra": 1}]}),
        )
        .unwrap_err();
        assert!(unknown.contains("unknown field"), "{unknown}");

        let vocabulary = oxplow_domain::vocabulary::Vocabulary::core();
        assert_eq!(
            plan_events(&vocabulary, "my-gh", "my_gh", &s, Vec::new()).unwrap(),
            Vec::new()
        );
        // Its extension declares no such type.
        let refused = plan_events(&vocabulary, "my-gh", "my_gh", &s, out.events).unwrap_err();
        assert!(
            refused.contains("may emit only the event types `my-gh` declares"),
            "{refused}"
        );
    }

    #[test]
    fn tombstones_need_an_upsert_source() {
        let s = spec("x.sh", &[]);
        let err =
            ScriptOutput::parse(&s, json!({"entities": {}, "deleted": {"pr": [1]}})).unwrap_err();
        assert!(err.contains("sync: upsert"), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_sandboxed_source_reaches_only_its_declared_hosts() {
        if !crate::net_sandbox::enforced() {
            return; // Not enforced on this OS; nothing to check.
        }
        // A local origin standing in for a declared API host.
        let origin = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = origin.local_addr().unwrap().port();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut s, _)) = origin.accept().await {
                let mut b = [0u8; 1024];
                let _ = s.read(&mut b).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            }
        });
        let root = tempfile::tempdir().unwrap();
        extension(
            root.path(),
            "net",
            "manifest: 2\nname: net\nintent:\n  purpose: test\npermissions: [process.run, network:localhost]\ncollectors:\n  - id: s\n    runtime: exec\n    entry: sync.sh\n    network: [localhost]\n    entities:\n      - { name: r, key: id, columns: { id: int, declared: text, undeclared: text, direct: text } }\n",
            &[],
        );
        let ext = root.path().join(".oxplow/extensions/net");
        script(
            &ext,
            "sync.sh",
            &format!(
                r#"a=$(curl -s -o /dev/null -w '%{{http_code}}' http://localhost:{port}/ || true)
b=$(curl -s -o /dev/null -w '%{{http_code}}' http://example.com/ || true)
c=$(curl -s --noproxy '*' --max-time 3 -o /dev/null -w '%{{http_code}}' http://1.1.1.1/ || true)
printf '{{"entities":{{"r":[{{"id":1,"declared":"%s","undeclared":"%s","direct":"%s"}}]}}}}' "$a" "$b" "$c""#
            ),
        );
        let db = task_db().await;
        let store = SqliteCollectorStore::new(db.clone());
        let secrets = Arc::new(oxplow_ai::secrets::MemorySecrets::default());
        let ctx = Collectors {
            root: root.path(),
            project: "test-project".into(),
            store: &store,
            secrets: secrets.clone(),
            global: root.path(),
            db: db.clone(),
            vocabulary: VocabularyHandle::core(),
            layer: crate::sql_gateway::SqlGateway::new(db.clone()),
            catalog: &Arc::new(
                crate::extension::extension_catalog::ExtensionCatalog::with_state_in_checkout(),
            ),
            ai: no_ai(),
            trees: None,
            changes: None,
            models: Default::default(),
            languages: crate::extension::language_set::LanguagesHandle::shipped(),
        };
        assert!(list_collectors(&ctx).await.unwrap()[0].network_enforced);
        reviewed_run(&ctx, "net", "s").await.unwrap();
        let out = crate::sql_gateway::SqlGateway::new(db)
            .query_sql(
                "SELECT declared, undeclared, direct FROM v_net_r",
                vec![],
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&out.rows).unwrap(),
            json!([["200", "403", "000"]]),
            "declared host through the proxy; undeclared refused by it; direct blocked by the sandbox"
        );
    }
}
