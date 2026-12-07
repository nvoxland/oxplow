//! The provider instances (`Services.providers`): one long-lived process
//! per enabled instance, its health, and restart with backoff.
//!
//! An instance is `<extension>/<instance id>`, configured in the
//! project's `extensionInstances` (`{ enabled, config }`, a person's key).
//! [`ProviderRegistry::reconcile`] makes the running set match it — at
//! boot and on every config change. Starting an instance checks consent,
//! spawns, handshakes and `check`s its config; only then is its
//! capability's provider registered in the capability's registry — its
//! verbs run as the dispatching `<noun>.<verb>` — and its other declared commands on the bus as
//! `<id>.<name>` (`Atomicity::External`), under the namespace `<id>` it
//! then holds. Every restart goes through consent again.
//!
//! Health is per machine. [`InstanceHealth`] is the process's state; the
//! failure policy is the one every extension contribution shares
//! ([`crate::contribution_health`]): a start or call that fails (not a refused
//! input) counts, three in a row stop the instance and log
//! `contribution.disabled@1`, and it stays off — across restarts, since
//! `contribution_health` says so — until a person runs `oxplow.contribution.enable`.

use oxplow_config::layout::Layout;
use oxplow_domain::run::RunContext;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock, Weak};
use std::time::{Duration, Instant};

use oxplow_ai::secrets::SecretStore;
use oxplow_db::ContributionKey;
use oxplow_db::{Database, SqliteEventLogStore};
use oxplow_domain::{Actor, CommandCall, CommandError, DomainError, Envelope};
use oxplow_provider_protocol::model::{
    method, CheckParams, CheckResult, EventDraft, Handle, InitializeResult, InvokeParams,
    InvokeResult,
};
use oxplow_provider_protocol::ProtocolError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::host::{self, Connection, HostError, Launch};
use super::oauth;
use super::spec::{self, ProviderSpec};
use crate::commands::{CommandBus, HandlerOutput};
use crate::extension::extension_catalog::ExtensionCatalog;
use crate::extension::extensions::Extension;

#[path = "generation.rs"]
mod generation;
pub use generation::{
    PreparedProviderGeneration, ProviderGenerationActivation, ProviderGenerationReservation,
};

/// The generic settings key for one pasted credential of a provider instance.
pub(crate) fn provider_credential_key(namespace: &str, instance: &str, name: &str) -> String {
    fn hex(value: &str) -> String {
        value
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
    format!(
        "{namespace}.providerCredentials.{}.{}",
        hex(instance),
        hex(name)
    )
}

pub(crate) fn provider_credential_definition(
    namespace: &str,
    instance: &str,
    name: &str,
) -> oxplow_config::settings::SettingDefinition {
    oxplow_config::settings::SettingDefinition {
        key: provider_credential_key(namespace, instance, name),
        title: format!("{instance}: {name}"),
        description: format!(
            "Pasted credential {name} for provider instance {namespace}/{instance}."
        ),
        category: "integrations".into(),
        schema: json!({"type":"string"}),
        default: None,
        secret: true,
        order: 0,
        ui: Default::default(),
        mask: Default::default(),
        owner: format!("extension/{namespace}"),
    }
}

fn credential_settings(
    deps: &HostDeps,
) -> Result<oxplow_config::settings::SettingsStore, DomainError> {
    let global = deps
        .global_dir
        .as_deref()
        .ok_or_else(|| DomainError::Storage("settings unavailable".into()))?;
    let extensions = deps.catalog.live_snapshot(deps.project_dir());
    crate::settings::store(
        &deps.layout,
        global,
        deps.secrets.clone(),
        extensions.extensions(),
    )
    .map_err(|_| DomainError::Storage("settings unavailable".into()))
}

fn pasted_credential(
    deps: &HostDeps,
    namespace: &str,
    instance: &str,
    name: &str,
) -> Result<Option<String>, DomainError> {
    let value = credential_settings(deps)?
        .snapshot()
        .and_then(|snapshot| {
            snapshot.get(&provider_credential_key(namespace, instance, name), None)
        })
        .map_err(|_| DomainError::Storage("credential storage unavailable".into()))?;
    Ok(value
        .value
        .and_then(|value| value.as_str().map(str::to_owned)))
}

/// The longest a failed instance waits before its next start.
pub const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// The errors an instance's health keeps.
const ERRORS_KEPT: usize = 5;
/// The longest rate-limit wait a call or read sits through (then retries
/// once); a longer one fails the call — never counted as a failure.
pub const RATE_LIMIT_WAIT_MAX: Duration = Duration::from_secs(10);

/// How long after a provider's `host/changed` the host reads: the
/// announcements within it are one read.
pub const CHANGED_DEBOUNCE: Duration = Duration::from_secs(1);

/// How many failed writes' keys an instance remembers, so a write's
/// re-sends count once toward its health.
const FAILED_KEYS_KEPT: usize = 256;

/// What the registry needs from the host.
#[derive(Clone)]
pub struct HostDeps {
    /// The project's primary checkout: where providers run from.
    pub layout: Layout,
    /// The project's key (credentials are scoped by it).
    pub project: String,
    pub secrets: Arc<dyn SecretStore>,
    pub config: Arc<RwLock<oxplow_config::OxplowConfig>>,
    pub catalog: Arc<ExtensionCatalog>,
    /// The project's activation boundary: once it has activated a
    /// generation, provider maps are activated through it.
    pub activation: Arc<crate::extension::extension_activation::ExtensionActivation>,
    pub db: Database,
    /// What a provider's `host/call` `sql.read` reads through.
    pub sql: crate::sql_gateway::SqlGateway,
    pub log: SqliteEventLogStore,
    pub host_env: host::HostEnv,
    /// The first restart's wait; each failure doubles it, up to
    /// [`MAX_BACKOFF`].
    pub backoff: Duration,
    /// How long a `check` or `invoke` may take before it is cancelled and
    /// counted as a failure.
    pub call_timeout: Duration,
    /// How long a process asked to `shutdown` has to exit before it is
    /// killed.
    pub shutdown_grace: Duration,
    /// The most records a read holds before its next `$/state`: one that
    /// streams more fails, rather than buffering without end.
    pub max_uncheckpointed: usize,
    /// This machine's global config dir, where the person's global
    /// instances are kept in `global.yaml`; none, there are none.
    pub global_dir: Option<PathBuf>,
    /// Where the renderer hears that a sign-in finished.
    pub events: crate::events::EventBus,
    /// Every capability's implementations: an instance's while it runs.
    pub capabilities: Arc<crate::capabilities::CapabilityRegistry>,
    /// Each stream's worktree: where a script implementation's `tree.read`
    /// reads.
    pub captures: crate::snapshot_capture_registry::SnapshotCaptureRegistry,
    /// The active language set a script implementation parses with.
    pub languages: crate::extension::language_set::LanguagesHandle,
}

impl HostDeps {
    /// The primary checkout: where providers run from.
    pub fn project_dir(&self) -> &std::path::Path {
        self.layout.checkout()
    }
}

/// Whose an instance is (P9.B2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// The project's: in its `extensionInstances`, shared with the team;
    /// its credentials are this project's on this machine.
    Project,
    /// The person's: in this machine's `global.yaml`, running in every
    /// project that has its extension; its credentials are set once.
    Global,
}

/// The keychain scope of a global instance's credentials (a project's is
/// the project's key).
const GLOBAL_CREDENTIALS: &str = "global";

/// Global runtime reconciliation and credential-generation observations.
#[derive(Default)]
struct GlobalFile {
    /// The file's time at the last reconcile.
    reconciled_at: Option<std::time::SystemTime>,
    /// Each global instance's credential count
    /// ([`oxplow_config::CredentialGenerations`]) as this oxplow last
    /// started it.
    credentials_seen: BTreeMap<String, u64>,
}

/// A config problem `check` reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct ConfigProblem {
    /// A JSON pointer into the config (`/team`), `""` for the whole.
    pub path: String,
    pub message: String,
}

/// Where an instance stands on this machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum InstanceState {
    /// Not enabled in the project's config.
    Off,
    /// Configured, but it names no provider an enabled extension
    /// declares; `reason` says what's wrong and how to fix it.
    Missing {
        reason: String,
    },
    /// Enabled, but oxplow won't run it as configured: its id is a
    /// command namespace or provider something else already has, or it
    /// declares an event type oxplow doesn't know with that schema.
    /// `reason` says which.
    Refused {
        reason: String,
    },
    /// Enabled, but its `check` found problems with its config.
    Unconfigured {
        problems: Vec<ConfigProblem>,
    },
    /// Being checked or started.
    Checking,
    Ready,
    /// Its last start or call failed; it restarts with backoff.
    Failing {
        errors: Vec<String>,
    },
    /// Stopped after repeated failures (or a handshake that didn't match
    /// its deployment's declarations), until a person enables it again.
    Disabled {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct InstanceHealth {
    pub state: InstanceState,
    /// Its failures in a row (`contribution_health`'s count, shown here).
    pub consecutive_failures: u32,
    /// RFC 3339.
    pub last_ok_at: Option<String>,
    /// A moving average of its successful calls.
    pub mean_invoke_ms: Option<f64>,
    /// The provider's service said to wait until then (RFC 3339): a rate
    /// limit, which never counts as a failure. Cleared by the next
    /// success.
    pub rate_limited_until: Option<String>,
    /// What a read in progress last said (`$/progress`); `None` between
    /// reads.
    pub activity: Option<String>,
}

impl InstanceHealth {
    fn new(state: InstanceState) -> Self {
        Self {
            state,
            consecutive_failures: 0,
            last_ok_at: None,
            mean_invoke_ms: None,
            rate_limited_until: None,
            activity: None,
        }
    }
}

/// One of an instance's credentials, as Settings → Integrations shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct InstanceCredential {
    pub name: String,
    /// This machine has a value for it (a signed-in one: a token).
    pub set: bool,
    /// For one the person signs in for, where that stands; none, its
    /// value is pasted.
    pub sign_in: Option<oauth::SignInState>,
    /// For one signed in for at a service with its redirect port
    /// registered (`redirect_port`): the loopback port the shell must
    /// catch the redirect on. Any free port otherwise.
    pub redirect_port: Option<u16>,
}

/// One `(instance, credential)`'s sign-in gate.
type SignInGate = Arc<tokio::sync::Mutex<()>>;

/// A sign-in's number, from its begin: the renderer tells its own
/// sign-in's news from another's by it, and cancels it by it.
pub type SignInId = u32;

/// A sign-in begun: the page the person signs in on, and its number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BegunSignIn {
    pub url: String,
    pub sign_in: SignInId,
}

/// A sign-in waiting for its redirect.
struct SignInUnderWay {
    /// Which start it was ([`ProviderRegistry`]'s `sign_in_seq`): the
    /// `sign_in` its news names, and what cancels it.
    seq: SignInId,
    /// The keychain account its token goes to.
    account: String,
    pending: oauth::PendingSignIn,
    /// Ends it unfinished after [`oauth::SIGN_IN_WAIT`].
    expiry: tokio::task::JoinHandle<()>,
}

/// How handing a redirect to a sign-in went (`oxplow.provider.complete_sign_in`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SignInCompletion {
    /// Signed in: the token is kept and the instance restarts on it.
    SignedIn,
    /// The sign-in ended without a token: why (what `CredentialChanged`
    /// carries too).
    Failed { error: String },
    /// Not this sign-in's redirect (another `state`, another path):
    /// nothing was done, and the sign-in still waits.
    NotThisSignIn { reason: String },
}

/// An instance as Settings → Integrations shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInstanceView {
    /// `<extension>/<instance id>`.
    pub instance: String,
    /// The project's, or the person's on this machine (every project).
    /// A project's entry is the project's, config and credentials, even
    /// where it replaces a global one of the same name.
    pub scope: Scope,
    /// This project's own entry replaces a global instance of the same
    /// name here.
    pub overridden: bool,
    pub extension: String,
    /// The provider (its program) this is an instance of.
    pub provider: String,
    /// Its id: its refs' segment, its commands' namespace, what
    /// `activeProviders` names. A provider's default instance has the
    /// provider's id.
    pub instance_id: String,
    pub capability: String,
    /// The project's config enables it.
    pub enabled: bool,
    #[specta(type = oxplow_domain::Json)]
    pub config: Value,
    /// JSON Schema of `config`, from its declarations.
    #[specta(type = oxplow_domain::Json)]
    pub config_schema: Value,
    /// Each credential it declares and where it stands on this machine.
    pub credentials: Vec<InstanceCredential>,
    pub health: InstanceHealth,
    /// Each collector it declares and where its reads stand (P7.A3).
    pub collectors: Vec<CollectorView>,
}

/// A provider's collector as Settings → Integrations shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CollectorView {
    pub name: String,
    pub entity: String,
    /// `never`, `reading`, `ok` or `error`.
    pub status: String,
    pub error: Option<String>,
    /// RFC 3339.
    pub last_read_at: Option<String>,
    /// Records its reads have delivered.
    #[specta(type = oxplow_domain::JsNumber)]
    pub records: i64,
}

/// Why a call is tried again on a renewed sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Refusal {
    /// Its service refused its credentials (`Auth`), naming the one it
    /// refused when it said.
    Auth(Option<String>),
    /// It was cut off because another caller's refusal renewed a sign-in
    /// and ended the process under it: nothing to renew, only retry.
    RenewedUnder,
}

/// A started process and the handle its `check` returned.
/// A start's `check` answered `Auth`: the credential it named (if any),
/// and the credentials the process was given.
type CheckRefusal = (Option<String>, BTreeMap<String, String>);

struct Live {
    conn: Connection,
    handle: Handle,
    /// When it started: a call older than it wasn't refused by it.
    since: Instant,
    /// The credentials it was given: a refusal is of one of these.
    given: BTreeMap<String, String>,
}

/// One enabled instance.
pub struct Instance {
    /// `<extension>/<instance id>`.
    pub name: String,
    /// The instance's id: its refs' segment (`oxplow:oxplow/task?id=…&provider=<id>`), its
    /// commands' namespace, its capability provider's id. A provider's
    /// default instance has the provider's.
    pub id: String,
    /// Whose it is: where its credentials are kept.
    pub scope: Scope,
    pub ext: Extension,
    pub spec: ProviderSpec,
    pub config: Value,
    /// The approved declarations it was enabled with.
    pub declared: InitializeResult,
    pub(super) deps: HostDeps,
    pub(super) registry: Weak<ProviderRegistry>,
    live: tokio::sync::Mutex<Option<Live>>,
    /// Stopped (torn down): it never starts again, so a late caller still
    /// holding it can't bring back a process nobody runs.
    stopped: Arc<std::sync::atomic::AtomicBool>,
    /// Candidate/check processes cannot trigger incumbent reads by name.
    admitted: Arc<std::sync::atomic::AtomicBool>,
    /// One start at a time; held across a start, which `live` never is.
    starting: tokio::sync::Mutex<()>,
    /// When each signed-in credential was last renewed because its
    /// service refused it (per credential since).
    renewed_at: parking_lot::Mutex<BTreeMap<String, Instant>>,
    /// The idempotency keys of writes whose failure its health has counted
    /// (newest last, at most [`FAILED_KEYS_KEPT`]): a write sent again
    /// under its key — an automatic retry, a person's — failing again is
    /// the same failure, counted once. A key that lands is
    /// forgotten.
    failed_keys: parking_lot::Mutex<std::collections::VecDeque<String>>,
    not_before: parking_lot::Mutex<Option<Instant>>,
    /// One read per collector at a time: a second waits, then
    /// resumes from the checkpoint the first left.
    pub(super) reading:
        parking_lot::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// What its process may call of the host (`host/call`).
    pub(super) host_calls: Arc<host::HostCalls>,
    /// Itself, for what outlives a call: its process's supervisor, its
    /// announced reads.
    this: Weak<Instance>,
    /// The collectors its provider announced changed (`host/changed`) and
    /// that are about to be read — every one when `Some(None)`; `None`
    /// when no read is pending.
    announced: parking_lot::Mutex<Option<Option<std::collections::BTreeSet<String>>>>,
}

impl Instance {
    /// Whether it keeps `idempotent_writes` (its declarations): a write
    /// sent again with its key is done once.
    fn idempotent_writes(&self) -> bool {
        self.declared
            .capabilities
            .iter()
            .any(|c| c.features.get("idempotent_writes").and_then(Value::as_bool) == Some(true))
    }

    /// The keychain account of its credential `name`.
    fn account(&self, name: &str) -> String {
        crate::collector_runner::instance_credential_account(
            credential_scope(&self.deps, self.scope),
            &self.ext.namespace,
            &self.id,
            name,
        )
    }

    /// What its process is given: each pasted credential this machine has
    /// a value for, and each signed-in one's access token — renewed first
    /// when it is about to lapse or, with `renew`, because its service
    /// refused it. A client secret is the host's to send with a token
    /// request, never the process's. A signed-in credential with no token
    /// to give is a problem with the instance, at `/credentials/<NAME>`.
    /// Its credentials' values, for a start. `refused` names the signed-in
    /// credential an `Auth` refused and the token it refused: that one is
    /// renewed first, unless it was replaced meanwhile.
    async fn credentials(
        &self,
        refused: Option<(&str, &str)>,
    ) -> Result<BTreeMap<String, String>, HostError> {
        let failed = |name: &str, why: String| HostError::Failed {
            name: self.name.clone(),
            message: format!("credential `{name}`: {why}"),
        };
        let problem = |name: &str, message: String| oxplow_provider_protocol::model::Problem {
            path: format!("/credentials/{name}"),
            message,
        };
        let secrets = self.deps.secrets.as_ref();
        let mut out = BTreeMap::new();
        let mut problems = Vec::new();
        for c in &self.spec.credentials {
            let name = c.name.as_str();
            if let Some(reference) = &c.secret_ref {
                let current = || {
                    self.host_calls.authority_current()
                        && self
                            .deps
                            .catalog
                            .live_snapshot(self.deps.project_dir())
                            .extensions()
                            .iter()
                            .any(|ext| {
                                ext.enabled
                                    && ext.name == self.ext.name
                                    && ext.origin == self.ext.origin
                                    && ext.version == self.ext.version
                                    && ext.providers.contains(&self.spec)
                            })
                };
                if !current() {
                    return Err(failed(
                        name,
                        "host secret access is no longer authorized".into(),
                    ));
                }
                let value = secrets
                    .get(&crate::extension::extension_secrets::account(
                        &self.deps.project,
                        &self.ext.namespace,
                        reference,
                    ))
                    .map_err(|_| failed(name, "host secret storage is unavailable".into()))?;
                if !current() {
                    return Err(failed(
                        name,
                        "host secret access is no longer authorized".into(),
                    ));
                }
                if let Some(value) = value {
                    out.insert(name.to_owned(), value);
                }
                continue;
            }
            let Some(decl) = &c.oauth else {
                if self.spec.is_client_secret(name) {
                    continue;
                }
                if let Some(value) =
                    pasted_credential(&self.deps, &self.ext.namespace, &self.id, name)
                        .map_err(|_| failed(name, "credential storage unavailable".into()))?
                {
                    out.insert(name.to_string(), value);
                }
                continue;
            };
            let client_secret = match &decl.client_secret {
                None => None,
                Some(secret) => {
                    match pasted_credential(&self.deps, &self.ext.namespace, &self.id, secret)
                        .map_err(|_| failed(secret, "credential storage unavailable".into()))?
                    {
                        Some(value) => Some(value),
                        None => {
                            problems.push(problem(
                                secret,
                                format!("isn't set — `{name}`'s sign-in needs it"),
                            ));
                            continue;
                        }
                    }
                }
            };
            match oauth::access_token(
                secrets,
                &self.account(name),
                decl,
                client_secret.as_deref(),
                refused.filter(|(n, _)| *n == name).map(|(_, token)| token),
            )
            .await
            {
                Ok(token) => {
                    out.insert(name.to_string(), token);
                }
                Err(oauth::CredentialProblem::NotSignedIn) => problems.push(problem(
                    name,
                    "isn't signed in — sign in on Settings → Integrations".into(),
                )),
                Err(oauth::CredentialProblem::SignInAgain(why)) => problems.push(problem(
                    name,
                    format!(
                        "its sign-in is no longer good ({why}) — sign in again on Settings → \
                         Integrations"
                    ),
                )),
                Err(oauth::CredentialProblem::Failed(why)) => return Err(failed(name, why)),
            }
        }
        if problems.is_empty() {
            Ok(out)
        } else {
            Err(HostError::Unconfigured {
                name: self.name.clone(),
                problems,
            })
        }
    }

    /// Its deployment, spawn from it, handshake, check. A `check` its service refuses for its
    /// credentials (`Auth`) is tried once more on a renewed token, when
    /// the refusal points at a signed-in credential ([`Self::renewable`]).
    async fn start(&self) -> Result<Live, HostError> {
        match self.start_once(None).await {
            Err((e, Some((named, given)))) => match self.renewable(named.as_deref()) {
                Some(cred) => match given.get(&cred) {
                    Some(token) => self
                        .start_once(Some((&cred, token)))
                        .await
                        .map_err(|(e, _)| e),
                    None => Err(e),
                },
                None => Err(e),
            },
            other => other.map_err(|(e, _)| e),
        }
    }

    /// One start, renewing the `refused` credential's token first; the
    /// error carries, when its `check` answered `Auth`, the refusal.
    async fn start_once(
        &self,
        refused: Option<(&str, &str)>,
    ) -> Result<Live, (HostError, Option<CheckRefusal>)> {
        let plain = |e: HostError| (e, None);
        let copy = deployment_of(&self.deps, &self.ext, &self.spec)
            .await
            .map_err(plain)?;
        if copy.declared != self.declared {
            return Err(plain(HostError::DeclarationsChanged {
                name: self.name.clone(),
                detail: "its declarations changed since it was enabled".into(),
            }));
        }
        let (stopped, admitted, registry, name, scope, ext, spec) = (
            self.stopped.clone(),
            self.admitted.clone(),
            self.registry.clone(),
            self.name.clone(),
            self.scope,
            self.ext.clone(),
            self.spec.clone(),
        );
        let secret_revisions: Vec<_> = self
            .registry
            .upgrade()
            .and_then(|registry| registry.extension_secrets.get().cloned())
            .map(|secrets| {
                self.spec
                    .credentials
                    .iter()
                    .filter_map(|credential| credential.secret_ref.as_ref())
                    .map(|reference| {
                        let revision = secrets.watch(&self.ext.namespace, reference);
                        let expected = revision.load(std::sync::atomic::Ordering::Acquire);
                        (revision, expected)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if self
            .spec
            .credentials
            .iter()
            .any(|credential| credential.secret_ref.is_some())
            && secret_revisions.is_empty()
        {
            return Err(plain(HostError::Failed {
                name: self.name.clone(),
                message: "host secret service is unavailable".into(),
            }));
        }
        self.host_calls.set_gate(Arc::new(move || {
            if stopped.load(std::sync::atomic::Ordering::Acquire) {
                return Err("the provider instance was stopped".into());
            }
            if secret_revisions.iter().any(|(revision, expected)| {
                revision.load(std::sync::atomic::Ordering::Acquire) != *expected
            }) {
                return Err("the host secret changed during execution".into());
            }
            if admitted.load(std::sync::atomic::Ordering::Acquire) {
                let registry = registry
                    .upgrade()
                    .ok_or_else(|| "the provider host is unavailable".to_string())?;
                let configured = registry.scoped_instances();
                if !configured
                    .get(&name)
                    .is_some_and(|(current_scope, config)| {
                        *current_scope == scope && config.enabled
                    })
                {
                    return Err("the provider instance is disabled or removed".into());
                }
                let snapshot = registry
                    .deps
                    .catalog
                    .live_snapshot(registry.deps.project_dir());
                if !snapshot.extensions().iter().any(|current| {
                    current.name == ext.name
                        && current.origin == ext.origin
                        && current.enabled
                        && current.version == ext.version
                        && current.providers.contains(&spec)
                }) {
                    return Err("the provider's owning declaration is no longer active".into());
                }
            }
            Ok(())
        }));
        let (dir, declared) = (copy.ext_dir, copy.declared);
        let credentials = self.credentials(refused).await.map_err(plain)?;
        let names: Vec<String> = credentials.keys().cloned().collect();
        let given = credentials.clone();
        let conn = host::connect(&Launch {
            name: self.name.clone(),
            instance_id: self.id.clone(),
            ext_dir: dir,
            spec: self.spec.clone(),
            declared,
            credentials,
            host_env: self.deps.host_env.clone(),
            host_calls: Some(self.host_calls.clone()),
            on_changed: Some(self.on_changed()),
        })
        .await
        .map_err(plain)?;
        let since = Instant::now();
        let checked: CheckResult = call_within(
            &conn.peer,
            method::CHECK,
            &CheckParams {
                config: self.config.clone(),
                credentials: names,
            },
            self.deps.call_timeout,
        )
        .await
        .map_err(|e| {
            let auth = match &e {
                ProtocolError::Auth { credential, .. } => Some((credential.clone(), given.clone())),
                _ => None,
            };
            (
                HostError::Failed {
                    name: self.name.clone(),
                    message: format!("check: {e}"),
                },
                auth,
            )
        })?;
        match checked.handle {
            Some(handle) if checked.problems.is_empty() => Ok(Live {
                conn,
                handle,
                since,
                given,
            }),
            _ => Err(plain(HostError::Unconfigured {
                name: self.name.clone(),
                problems: checked.problems,
            })),
        }
    }

    /// The signed-in credential a refusal points at: the one an
    /// `Auth` names, when it signs in for that one; with none named, its
    /// credential when it is handed exactly one and signs in for it — with
    /// two or more (signed in or pasted) it can't know which was refused,
    /// and renews none, so a good sign-in is never lapsed for a pasted
    /// key's refusal. A named credential that isn't signed in for
    /// (a pasted key) has nothing to renew.
    pub(super) fn renewable(&self, named: Option<&str>) -> Option<String> {
        let credentials = &self.spec.credentials;
        match named {
            Some(name) => credentials
                .iter()
                .find(|c| c.oauth.is_some() && c.name == name)
                .map(|c| c.name.clone()),
            None => match credentials.as_slice() {
                [only] if only.oauth.is_some() => Some(only.name.clone()),
                _ => None,
            },
        }
    }

    /// Whether any of its sign-ins was renewed (and its process ended for
    /// that) after `t`.
    pub(super) fn renewed_since(&self, t: Instant) -> bool {
        self.renewed_at.lock().values().any(|at| *at > t)
    }

    /// A call made at `called` was refused: renew what `refusal` points at
    /// and end the process, so the next call starts on it. Whether to try
    /// the call once more — false when there is nothing to renew. A
    /// credential renewed since `called` (another caller refused at the
    /// same time got here first), or a process started since on newer
    /// tokens, needs nothing but the retry.
    pub(super) async fn reauthorize(&self, called: Instant, refusal: &Refusal) -> bool {
        let cred = match refusal {
            Refusal::RenewedUnder => return true,
            Refusal::Auth(named) => match self.renewable(named.as_deref()) {
                Some(cred) => cred,
                None => return false,
            },
        };
        let _one = self.starting.lock().await;
        if self
            .renewed_at
            .lock()
            .get(&cred)
            .is_some_and(|at| *at > called)
        {
            return true;
        }
        // The token its process was given is the one refused.
        let ended = {
            let mut live = self.live.lock().await;
            if live.as_ref().is_some_and(|l| l.since > called) {
                return true;
            }
            live.take()
        };
        let refused = ended.as_ref().and_then(|l| l.given.get(&cred).cloned());
        // Recorded before the process ends: a call it cuts off checks this
        // to know why.
        self.renewed_at.lock().insert(cred.clone(), Instant::now());
        self.end(ended).await;
        // What can't be renewed shows when it next starts (its `check`
        // names the credential); here the only question is whether to
        // try again.
        let Some(refused) = refused else {
            return true;
        };
        if let Err(e) = self.credentials(Some((&cred, &refused))).await {
            tracing::info!(instance = %self.name, error = %e, "renewing its sign-in failed");
        }
        true
    }

    /// The running process's peer and handle, starting it when it isn't
    /// (unless it's backing off). The start runs without holding `live`,
    /// so a start that hangs never blocks `stop`.
    pub(super) async fn connection(
        &self,
    ) -> Result<(oxplow_provider_protocol::Peer, Handle), CommandError> {
        let stopped = || CommandError::Failed {
            message: format!("provider `{}` was stopped", self.name),
        };
        if self.is_stopped() {
            return Err(stopped());
        }
        {
            let live = self.live.lock().await;
            if let Some(l) = live.as_ref().filter(|l| !l.conn.peer.is_closed()) {
                return Ok((l.conn.peer.clone(), l.handle.clone()));
            }
        }
        if let Some(wait) = self
            .not_before
            .lock()
            .and_then(|t| t.checked_duration_since(Instant::now()))
        {
            return Err(CommandError::Failed {
                message: format!(
                    "provider `{}` failed to start; trying again in {}s",
                    self.name,
                    wait.as_secs() + 1
                ),
            });
        }
        let _one = self.starting.lock().await;
        if self.is_stopped() {
            return Err(stopped());
        }
        // Another caller may have started it while this one waited.
        if let Some(l) = self
            .live
            .lock()
            .await
            .as_ref()
            .filter(|l| !l.conn.peer.is_closed())
        {
            return Ok((l.conn.peer.clone(), l.handle.clone()));
        }
        match self.start().await {
            Ok(l) => {
                let mut live = self.live.lock().await;
                // Stopped while it started: the new process goes with it
                // (a stop marks it stopped before it takes `live`).
                if self.is_stopped() {
                    return Err(stopped());
                }
                *self.not_before.lock() = None;
                let out = (l.conn.peer.clone(), l.handle.clone());
                self.supervise(l.conn.peer.clone());
                *live = Some(l);
                Ok(out)
            }
            Err(e) => {
                let message = e.to_string();
                if let Some(r) = self.registry.upgrade() {
                    r.start_failed(&self.name, Some(self), e).await;
                }
                Err(CommandError::Failed { message })
            }
        }
    }

    /// Whether its process is up and its connection open.
    pub(super) fn is_connected(&self) -> bool {
        self.live
            .try_lock()
            .map(|live| live.as_ref().is_some_and(|l| !l.conn.peer.is_closed()))
            .unwrap_or(true)
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stopped.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Its running process's peer and handle, without starting one.
    #[cfg(test)]
    pub(super) async fn connection_if_running(
        &self,
    ) -> Option<(oxplow_provider_protocol::Peer, Handle)> {
        self.live
            .lock()
            .await
            .as_ref()
            .map(|l| (l.conn.peer.clone(), l.handle.clone()))
    }

    /// Whether it has a process.
    #[cfg(test)]
    pub(super) async fn has_process(&self) -> bool {
        self.live.lock().await.is_some()
    }

    /// Send the running process a `fake/hooks` notification (the fake
    /// provider's script hooks, mid-session).
    #[cfg(test)]
    pub(super) async fn hook(&self, hooks: &str) {
        let (peer, _) = self.connection().await.expect("it runs");
        peer.notify("fake/hooks", json!({ "hooks": hooks }))
            .await
            .expect("the hooks reach it");
    }

    /// End its process; the next call starts a new one.
    pub(crate) async fn end_process(&self) {
        let ended = self.live.lock().await.take();
        self.end(ended).await;
    }

    /// End a process taken out of `live` the orderly way
    /// ([`Connection::shutdown`]) — outside the lock, so a slow exit
    /// holds up no caller.
    async fn end(&self, ended: Option<Live>) {
        if let Some(l) = ended {
            l.conn.shutdown(self.deps.shutdown_grace).await;
        }
    }

    /// End a candidate that was never admitted. Do not withdraw by name: an
    /// incumbent with that name may still own the live maps and database rows.
    async fn discard_unactivated(&self) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::Release);
        let live = self.live.lock().await.take();
        self.end(live).await;
    }

    /// Watch the process `peer` talks to: one that exits while it is this
    /// instance's process — not ended by the host, which takes it out of
    /// `live` first — is noticed at once rather than at the next call. The
    /// exit counts toward its health, and it starts again once its
    /// backoff is up.
    fn supervise(&self, peer: oxplow_provider_protocol::Peer) {
        let this = self.this.clone();
        tokio::spawn(async move {
            peer.closed().await;
            if let Some(instance) = this.upgrade() {
                instance.exited(&peer).await;
            }
        });
    }

    async fn exited(&self, peer: &oxplow_provider_protocol::Peer) {
        let gone = {
            let mut live = self.live.lock().await;
            if self.is_stopped()
                || !live
                    .as_ref()
                    .is_some_and(|l| l.conn.peer.same_connection(peer))
            {
                return;
            }
            live.take()
        };
        let Some(mut gone) = gone else { return };
        // The host's own doing: its revocation monitor stops a process whose
        // authority is gone, before the generation saying so is activated.
        // That is no failure of the instance, and nothing to restart. (The
        // gate can hash files: off the async workers.)
        let calls = self.host_calls.clone();
        if tokio::task::spawn_blocking(move || calls.revoked())
            .await
            .unwrap_or(false)
        {
            return;
        }
        let status = gone.conn.exit_status().await;
        let how = match status.and_then(|s| s.code()) {
            Some(code) => format!("its process exited (status {code})"),
            None => "its process exited".to_string(),
        };
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        // A call it cut off counts its own failure; an exit no call saw
        // is counted here, so a process that keeps dying backs off and is
        // disabled like one that keeps failing calls.
        if peer.calls_cut_off() == 0 {
            registry.call_failed(self, how).await;
        }
        if self.is_stopped() {
            return;
        }
        let backoff = self
            .not_before
            .lock()
            .and_then(|t| t.checked_duration_since(Instant::now()));
        if let Some(wait) = backoff {
            tokio::time::sleep(wait).await;
        }
        if let Err(e) = self.connection().await {
            tracing::info!(instance = %self.name, error = %e, "restarting an exited provider failed");
        }
    }

    /// What its provider's `host/changed` calls: [`Self::announce`].
    fn on_changed(&self) -> host::OnChanged {
        let this = self.this.clone();
        Arc::new(move |collectors| {
            if let Some(instance) = this.upgrade() {
                if instance.admitted.load(std::sync::atomic::Ordering::Acquire)
                    && !instance.is_stopped()
                {
                    instance.announce(collectors);
                }
            }
        })
    }

    /// Its provider says what it reads changed: read those collectors (all
    /// of them, for `None`) after [`CHANGED_DEBOUNCE`], through
    /// `oxplow.provider.sync` as the system — the schedule's way, audited.
    /// What is announced meanwhile joins the same read.
    fn announce(&self, collectors: Option<Vec<String>>) {
        let schedule = {
            let mut pending = self.announced.lock();
            let first = pending.is_none();
            let merged = match (pending.take(), collectors) {
                (None, None) | (Some(None), _) | (_, None) => None,
                (None, Some(c)) => Some(c.into_iter().collect()),
                (Some(Some(mut have)), Some(c)) => {
                    have.extend(c);
                    Some(have)
                }
            };
            *pending = Some(merged);
            first
        };
        if !schedule {
            return;
        }
        let this = self.this.clone();
        tokio::spawn(async move {
            tokio::time::sleep(CHANGED_DEBOUNCE).await;
            let Some(instance) = this.upgrade() else {
                return;
            };
            let Some(collectors) = instance.announced.lock().take() else {
                return;
            };
            if instance.is_stopped() {
                return;
            }
            let Some(registry) = instance.registry.upgrade() else {
                return;
            };
            registry.sync_announced(&instance.name, collectors).await;
        });
    }

    /// Forget the process `peer` talks to when it died under a call, so
    /// the next call restarts it.
    pub(super) async fn forget_if_closed(&self, peer: &oxplow_provider_protocol::Peer) {
        if peer.is_closed() {
            self.live.lock().await.take();
        }
    }

    /// Run one of its declared commands.
    /// Run `command`. `idempotency_key` is the write's key (an effect's
    /// step's); without one a key is minted here. Either way the same key
    /// goes with every re-send below, so a provider that keeps
    /// `idempotent_writes` does the write once. A call refused (`Auth`,
    /// `RateLimited`) never landed and is sent again; one cut off under
    /// way (its process ended for another caller's renewal) may have
    /// landed, and is sent again only to a provider that keeps the
    /// promise.
    pub async fn invoke(
        &self,
        run: &RunContext,
        command: &str,
        input: Value,
        idempotency_key: Option<String>,
    ) -> Result<InvokeResult, CommandError> {
        let Some(registry) = self.registry.upgrade() else {
            return self
                .invoke_owned(run, command, input, idempotency_key)
                .await;
        };
        let activation = &registry.deps.activation;
        let run = activation.pin_run(run).await.map_err(CommandError::from)?;
        let pin = run
            .host_generation::<crate::extension::extension_activation::GenerationPin>()
            .expect("pinned provider context")
            .clone();
        activation
            .read_pinned(
                &pin,
                self.invoke_owned(&run, command, input, idempotency_key),
            )
            .await
            .map_err(CommandError::from)?
    }

    async fn invoke_owned(
        &self,
        run: &RunContext,
        command: &str,
        input: Value,
        idempotency_key: Option<String>,
    ) -> Result<InvokeResult, CommandError> {
        let key =
            idempotency_key.unwrap_or_else(|| format!("call:{}", uuid::Uuid::new_v4().simple()));
        // What it calls of oxplow while it serves this (`host/call`, naming
        // the key) is part of `run`.
        let _registration = self.host_calls.register(&key, run.clone())?;
        self.invoke_keyed(run, command, input, key).await
    }

    async fn invoke_keyed(
        &self,
        run: &RunContext,
        command: &str,
        input: Value,
        key: String,
    ) -> Result<InvokeResult, CommandError> {
        let context = invoke_context(run);
        let mut retried = false;
        let mut reauthorized = false;
        loop {
            let (peer, handle) = self.connection().await?;
            let started = Instant::now();
            let result = call_within::<_, InvokeResult>(
                &peer,
                method::INVOKE,
                &InvokeParams {
                    handle,
                    command: command.into(),
                    input: input.clone(),
                    idempotency_key: Some(key.clone()),
                    context: Some(context.clone()),
                },
                self.deps.call_timeout,
            )
            .await;
            // It died under the call: the next one restarts it.
            self.forget_if_closed(&peer).await;
            if let Err(ProtocolError::RateLimited {
                message,
                retry_after_ms,
            }) = &result
            {
                match self.rate_limited(message, *retry_after_ms, retried).await {
                    Some(err) => return Err(err),
                    None => {
                        retried = true;
                        continue;
                    }
                }
            }
            // Its service refused its credentials — or the process was
            // ended under this call to renew them for another caller: once,
            // on renewed ones.
            let refusal = match &result {
                Err(ProtocolError::Auth { credential, .. }) => {
                    Some(Refusal::Auth(credential.clone()))
                }
                Err(_)
                    if peer.is_closed()
                        && self.renewed_since(started)
                        && self.idempotent_writes() =>
                {
                    Some(Refusal::RenewedUnder)
                }
                _ => None,
            };
            if let Some(refusal) = refusal {
                if !reauthorized && self.reauthorize(started, &refusal).await {
                    reauthorized = true;
                    continue;
                }
            }
            return self.after_call(result, started, &key).await;
        }
    }

    /// A rate limit: noted on its health (never counted as a failure).
    /// `None` when it was short enough to have been waited out — retry,
    /// once; else the error that says when to try again.
    pub(super) async fn rate_limited(
        &self,
        message: &str,
        retry_after_ms: Option<u64>,
        retried: bool,
    ) -> Option<CommandError> {
        let wait = retry_after_ms.map(Duration::from_millis);
        if let Some(r) = self.registry.upgrade() {
            r.note_rate_limit(self, wait).await;
        }
        match wait {
            Some(wait) if !retried && wait <= RATE_LIMIT_WAIT_MAX => {
                tokio::time::sleep(wait).await;
                None
            }
            _ => Some(CommandError::Unavailable {
                message: format!(
                    "provider `{}` is rate limited ({message}){}",
                    self.name,
                    match wait {
                        Some(w) => format!("; try again in {}s", w.as_secs().max(1)),
                        None => String::new(),
                    }
                ),
                retry_after_ms,
            }),
        }
    }

    async fn after_call(
        &self,
        result: Result<InvokeResult, ProtocolError>,
        started: Instant,
        key: &str,
    ) -> Result<InvokeResult, CommandError> {
        let registry = self.registry.upgrade();
        match result {
            Ok(out) => {
                self.failed_keys.lock().retain(|k| k != key);
                if let Some(r) = registry {
                    r.call_succeeded(self, started.elapsed()).await;
                }
                Ok(out)
            }
            Err(e) => {
                // A refused input or a cancel is the caller's, not a
                // failure; a write that already failed under its key is
                // that same failure.
                let counts = !matches!(
                    e,
                    ProtocolError::InvalidInput { .. } | ProtocolError::Cancelled
                ) && self.first_failure_of(key);
                let err = self.command_error(e);
                if let (true, Some(r)) = (counts, registry) {
                    r.call_failed(self, err.to_string()).await;
                }
                Err(err)
            }
        }
    }

    /// A provider's error as the bus's: a refused input is the caller's;
    /// one its service may get past (it erred, the call timed out or its
    /// process died — `Internal`) is `Unavailable`, worth sending again;
    /// anything else — refused credentials renewal didn't fix, a method or
    /// configuration it lacks, a cancel — is `Failed`, a person's.
    /// Whether this is the first counted failure of the write `key`;
    /// remembers it.
    fn first_failure_of(&self, key: &str) -> bool {
        let mut failed = self.failed_keys.lock();
        if failed.iter().any(|k| k == key) {
            return false;
        }
        if failed.len() == FAILED_KEYS_KEPT {
            failed.pop_front();
        }
        failed.push_back(key.to_string());
        true
    }

    pub(super) fn command_error(&self, e: ProtocolError) -> CommandError {
        match e {
            ProtocolError::InvalidInput { field, message } => CommandError::Invalid {
                field: Some(field),
                message: format!("{}: {message}", self.id),
            },
            ProtocolError::Internal(message) => CommandError::Unavailable {
                message: format!("provider `{}`: {message}", self.name),
                retry_after_ms: None,
            },
            other => CommandError::Failed {
                message: format!("provider `{}`: {other}", self.name),
            },
        }
    }

    /// A returned event as the envelope the bus logs: a type it declared,
    /// and (for a task record) an item of its own.
    pub(crate) fn envelope(
        &self,
        actor: &Actor,
        draft: EventDraft,
    ) -> Result<Envelope, CommandError> {
        super::endpoint::envelope_of(
            &self.name,
            &self.id,
            &self.ext.name,
            &self.spec.capability,
            |event_type, v| {
                self.declared
                    .event_types
                    .iter()
                    .any(|t| t.event_type == event_type && t.v == v)
            },
            actor,
            draft,
        )
    }
}

/// An instance answers its capability's verbs through its process.
#[async_trait::async_trait]
impl super::endpoint::Endpoint for Instance {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn extension(&self) -> &str {
        &self.ext.name
    }

    fn declared(&self) -> &InitializeResult {
        &self.declared
    }

    async fn invoke(
        &self,
        run: &RunContext,
        verb: &str,
        input: Value,
        idempotency_key: Option<String>,
    ) -> Result<InvokeResult, CommandError> {
        Instance::invoke(self, run, verb, input, idempotency_key).await
    }

    fn envelope(&self, actor: &Actor, draft: EventDraft) -> Result<Envelope, CommandError> {
        Instance::envelope(self, actor, draft)
    }

    async fn restart(&self) {
        self.end_process().await;
    }
}

/// Whether an instance of `capability` may name `subject` in an event:
/// only its own URIs, of its capability's resource (its `provider` param the
/// instance), and its extension's URI.
pub fn check_subject(
    capability: &str,
    provider: &str,
    extension: &str,
    subject: &str,
) -> Result<(), String> {
    let own =
        oxplow_domain::capability::contract(capability).is_some_and(|c| owns(c, provider, subject));
    if own || subject == oxplow_domain::uri::build::extension_uri(extension) {
        Ok(())
    } else {
        Err(format!(
            "provider `{extension}/{provider}` named `{subject}`, which isn't one of its own refs"
        ))
    }
}

/// Whether `r` is one of instance `id`'s own URIs under `contract`: a
/// URI with a `provider` param (`oxplow:oxplow/task?id=ENG-12&provider=issues`)
/// is that instance's; one without (`oxplow:oxplow/knowledge?id=x&store=oxwiki`) is the
/// active implementation's, so any well-formed one is.
pub(super) fn owns(
    contract: &oxplow_domain::capability::ProviderContract,
    id: &str,
    r: &str,
) -> bool {
    let Some(resource) = contract.resource else {
        return false;
    };
    match oxplow_domain::uri::build::parse_resource(r, resource) {
        Ok(uri) => uri.param("provider").is_none_or(|instance| instance == id),
        Err(_) => false,
    }
}

/// The instance a URI of `resource` is of: its `provider` param.
fn instance_in(resource: &str, r: &str) -> Option<String> {
    oxplow_domain::uri::build::param_of(r, resource, "provider").ok()
}

/// One capability's side of the host: what turns a started instance into
/// the capability's implementation (an external snapshots provider or
/// filesystem) and takes it out again.
/// Validated capability adapter awaiting registration. Construction cannot
/// mutate a live registry; activation is a synchronous map change only.
pub struct PreparedProviderCapability {
    features: Value,
    activate: Box<dyn FnOnce() + Send>,
}

impl PreparedProviderCapability {
    pub(super) fn new(features: Value, activate: impl FnOnce() + Send + 'static) -> Self {
        Self {
            features,
            activate: Box::new(activate),
        }
    }

    pub fn features(&self) -> &Value {
        &self.features
    }

    pub(crate) fn activate(self) -> Value {
        (self.activate)();
        self.features
    }
}

pub trait CapabilityHost: Send + Sync {
    /// The capability it hosts (`snapshots`).
    fn capability(&self) -> &'static str;
    /// Whether `id` already names one of this capability's
    /// implementations: an instance can't take it.
    fn has(&self, id: &str) -> bool;
    /// Validate and construct an adapter over `endpoint` — a started
    /// instance, or a script implementation (`providers::script`) — without
    /// registering it. Its features and synchronous activation action
    /// belong to one activation candidate.
    fn prepare(
        &self,
        endpoint: &Arc<dyn super::endpoint::Endpoint>,
    ) -> Result<PreparedProviderCapability, String>;

    /// Take a stopped instance's (or a withdrawn script's) implementation
    /// out.
    fn retire(&self, id: &str);
}

/// The instances and their health.
pub struct ProviderRegistry {
    pub(super) deps: HostDeps,
    me: Weak<ProviderRegistry>,
    pub(super) bus: Weak<CommandBus>,
    /// Each capability's host, by capability.
    hosts: BTreeMap<&'static str, Arc<dyn CapabilityHost>>,
    pub(super) running: Arc<tokio::sync::Mutex<BTreeMap<String, Arc<Instance>>>>,
    health: parking_lot::Mutex<BTreeMap<String, InstanceHealth>>,
    /// One reconcile at a time.
    reconciling: Arc<tokio::sync::Mutex<()>>,
    extension_secrets:
        std::sync::OnceLock<Arc<crate::extension::extension_secrets::ExtensionSecrets>>,
    /// Set once its first reconcile has run: what waits for the
    /// instances the config names to be up.
    reconciled: tokio::sync::watch::Sender<bool>,
    /// How many times each instance has been disabled: a start that began
    /// before a disable doesn't register what the disable stopped.
    disables: parking_lot::Mutex<BTreeMap<String, u64>>,
    /// The failure policy instances share with every extension contribution.
    pub(super) contribution_health: crate::contribution_health::ContributionHealth,
    /// This machine's global instances, re-read when their file changes.
    global: parking_lot::Mutex<GlobalFile>,
    /// Sign-ins under way, by `(instance, credential)`: a newer one for
    /// the same credential replaces the older.
    sign_ins: parking_lot::Mutex<BTreeMap<(String, String), SignInUnderWay>>,
    /// One gate per `(instance, credential)`, held while that sign-in is
    /// started, finished, expired or abandoned — across a finish's code
    /// exchange, so an abandon (a removed instance) waits for it and
    /// nothing is kept for what's gone — and only for it: a slow
    /// token endpoint holds up no other sign-in.
    sign_in_gates: parking_lot::Mutex<BTreeMap<(String, String), SignInGate>>,
    /// One change to a person's instances at a time in this process: each
    /// reads them as they are and writes them back before another reads.
    /// Never held across a check or a reconcile.
    instances_gate: tokio::sync::Mutex<()>,
    /// Numbers each sign-in, so a finished one untracks only itself.
    sign_in_seq: std::sync::atomic::AtomicU32,
    /// The script implementations the last generation activated, each
    /// `(capability, id)`: what the next one retires
    /// (`ProviderRegistry::activate_scripts`).
    pub(super) active_scripts: parking_lot::Mutex<Vec<(String, String)>>,
}

/// Where `scope`'s credentials are kept: the project's key, or the
/// machine's.
fn credential_scope(deps: &HostDeps, scope: Scope) -> &str {
    match scope {
        Scope::Project => &deps.project,
        Scope::Global => GLOBAL_CREDENTIALS,
    }
}

/// An instance's `contribution_health` key: `<namespace>/<instance id>`.
pub(super) fn contribution_key(instance: &str) -> ContributionKey {
    let (namespace, contribution) = instance.split_once('/').unwrap_or((instance, ""));
    ContributionKey {
        namespace: namespace.to_string(),
        contribution: contribution.to_string(),
        kind: "provider",
    }
}

/// What a removed instance was: enough to find what it left behind.
struct Gone {
    /// The namespace it was named in.
    namespace: String,
    id: String,
    /// Its credentials' names, when its extension still declares it.
    credentials: Option<Vec<spec::CredentialDecl>>,
}

impl Gone {
    fn of(instance: &str, resolved: Option<Resolved>) -> Gone {
        match resolved {
            Some(r) => Gone {
                namespace: r.ext.namespace.clone(),
                id: r.id.clone(),
                credentials: Some(r.spec.credentials.clone()),
            },
            None => {
                let (namespace, id) = instance.split_once('/').unwrap_or((instance, ""));
                Gone {
                    namespace: namespace.to_string(),
                    id: id.to_string(),
                    credentials: None,
                }
            }
        }
    }
}

/// What an instance name resolves to.
pub(crate) struct Resolved {
    pub ext: Extension,
    pub spec: ProviderSpec,
    /// The instance's id.
    pub id: String,
    /// Whose it is.
    pub scope: Scope,
}

fn listed_or_none(ids: &[&str]) -> String {
    if ids.is_empty() {
        "it declares none".into()
    } else {
        format!("it declares {}", ids.join(", "))
    }
}

impl ProviderRegistry {
    /// The person's environment programs start with: a provider's, a
    /// build's.
    pub fn host_env(&self) -> super::host::HostEnv {
        self.deps.host_env.clone()
    }

    /// A registry over `hosts`, one for each capability a provider may
    /// implement.
    pub fn new(
        deps: HostDeps,
        bus: &Arc<CommandBus>,
        hosts: Vec<Arc<dyn CapabilityHost>>,
    ) -> Arc<Self> {
        let hosts = hosts.into_iter().map(|h| (h.capability(), h)).collect();
        let contribution_health = crate::contribution_health::ContributionHealth::new(
            deps.db.clone(),
            deps.log.vocabulary().clone(),
        );
        // What this oxplow starts on: a credential change counted later is
        // one it hasn't started on.
        let global = GlobalFile {
            credentials_seen: deps
                .global_dir
                .as_deref()
                .map(oxplow_config::CredentialGenerations::load)
                .unwrap_or_default(),
            ..GlobalFile::default()
        };
        Arc::new_cyclic(|me| Self {
            contribution_health,
            deps,
            me: me.clone(),
            bus: Arc::downgrade(bus),
            hosts,
            running: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
            health: parking_lot::Mutex::new(BTreeMap::new()),
            reconciling: Arc::new(tokio::sync::Mutex::new(())),
            extension_secrets: std::sync::OnceLock::new(),
            reconciled: tokio::sync::watch::Sender::new(false),
            disables: parking_lot::Mutex::new(BTreeMap::new()),
            global: parking_lot::Mutex::new(global),
            sign_ins: parking_lot::Mutex::new(BTreeMap::new()),
            sign_in_gates: parking_lot::Mutex::new(BTreeMap::new()),
            instances_gate: tokio::sync::Mutex::new(()),
            sign_in_seq: std::sync::atomic::AtomicU32::new(1),
            active_scripts: parking_lot::Mutex::new(Vec::new()),
        })
    }

    /// The host of `capability`, when a provider or a script may
    /// implement it.
    pub(super) fn host(&self, capability: &str) -> Option<&Arc<dyn CapabilityHost>> {
        self.hosts.get(capability)
    }

    pub async fn get(&self, instance: &str) -> Option<Arc<Instance>> {
        self.running.lock().await.get(instance).cloned()
    }

    pub(crate) fn adopt_extension_secrets(
        &self,
        secrets: Arc<crate::extension::extension_secrets::ExtensionSecrets>,
    ) {
        self.extension_secrets
            .set(secrets)
            .unwrap_or_else(|_| panic!("extension secret service is already installed"));
    }

    pub fn health(&self, instance: &str) -> Option<InstanceHealth> {
        self.health.lock().get(instance).cloned()
    }

    pub(super) fn set_state(&self, instance: &str, state: InstanceState) {
        self.health
            .lock()
            .entry(instance.to_string())
            .or_insert_with(|| InstanceHealth::new(InstanceState::Off))
            .state = state;
    }

    /// The primary worktree's extensions.
    fn extensions(&self) -> Arc<Vec<Extension>> {
        self.deps.catalog.unpinned(
            self.deps.project_dir(),
            "an instance resolves against one snapshot; a start checks the live gate",
        )
    }

    /// The enabled extension, provider and instance id behind `instance`
    /// (`<extension>/<instance id>`): the provider its config entry names
    /// (`provider:`), else the one whose id the instance has — a
    /// provider's default instance. `Err` says what's missing and how to
    /// fix it.
    pub(crate) fn resolve(&self, instance: &str) -> Result<Resolved, String> {
        let configured = self.scoped_instances();
        let (scope, provider) = configured
            .get(instance)
            .map(|(scope, config)| (*scope, config.provider.as_deref()))
            .unwrap_or((Scope::Project, None));
        Self::resolve_in(&self.extensions(), instance, provider, scope)
            .map_err(|why| format!("`{instance}`: {why}"))
    }

    /// [`Self::resolve`] for an instance of `provider` (none: the one
    /// whose id the instance has), whatever the config says.
    fn resolve_as(&self, instance: &str, provider: Option<&str>) -> Result<Resolved, String> {
        let configured = self.scoped_instances();
        let scope = configured
            .get(instance)
            .map_or(Scope::Project, |(scope, _)| *scope);
        Self::resolve_in(&self.extensions(), instance, provider, scope)
            .map_err(|why| format!("`{instance}`: {why}"))
    }

    fn resolve_in(
        extensions: &[Extension],
        instance: &str,
        provider: Option<&str>,
        scope: Scope,
    ) -> Result<Resolved, String> {
        let (namespace, id) = instance
            .split_once('/')
            .filter(|(e, i)| !e.is_empty() && !i.is_empty())
            .ok_or_else(|| "an instance is `<namespace>/<instance id>`".to_string())?;
        let wanted = provider.unwrap_or(id);
        // Named in its namespace: the enabled extension there that declares
        // the provider (`oxplow` holds several), else its only one.
        let in_namespace: Vec<&Extension> = extensions
            .iter()
            .filter(|e| e.enabled && e.namespace == namespace)
            .collect();
        let ext = in_namespace
            .iter()
            .find(|e| e.providers.iter().any(|p| p.id == wanted))
            .or(in_namespace.first())
            .copied()
            .ok_or_else(|| format!("no enabled extension in namespace `{namespace}`"))?;
        let ext_name = ext.name.as_str();
        let declared: Vec<&str> = ext.providers.iter().map(|p| p.id.as_str()).collect();
        let spec = ext
            .providers
            .iter()
            .find(|p| p.id == wanted)
            .ok_or_else(|| {
                let which = match declared.as_slice() {
                    [] => format!("`{ext_name}` declares no provider"),
                    [one] => format!("add `provider: {one}`"),
                    many => format!("add `provider: <one of {}>`", many.join(", ")),
                };
                match provider {
                    Some(p) => format!(
                        "`{ext_name}` declares no provider `{p}` ({})",
                        listed_or_none(&declared)
                    ),
                    None => format!(
                    "`{ext_name}` declares no provider `{id}`; an instance with its own id says \
                     which provider it is — {which} to `extensionInstances.{instance}`"
                ),
                }
            })?;
        Ok(Resolved {
            ext: ext.clone(),
            spec: spec.clone(),
            id: id.to_string(),
            scope,
        })
    }

    /// The enabled extension and spec behind `instance`.
    pub(crate) fn find(&self, instance: &str) -> Option<(Extension, ProviderSpec)> {
        self.resolve(instance).ok().map(|r| (r.ext, r.spec))
    }

    /// The whole instance map selected by local/project/global precedence.
    pub(super) fn instances_config(
        &self,
    ) -> BTreeMap<String, oxplow_config::ExtensionInstanceConfig> {
        self.scoped_instances()
            .into_iter()
            .map(|(name, (_, config))| (name, config))
            .collect()
    }

    /// Capture config and credential scope together. A project override must
    /// never combine its provider/config with a later global credential scope.
    fn scoped_instances(
        &self,
    ) -> BTreeMap<String, (Scope, oxplow_config::ExtensionInstanceConfig)> {
        let Ok(store) = self.instance_settings() else {
            return BTreeMap::new();
        };
        let Ok(setting) = store
            .snapshot()
            .and_then(|snapshot| snapshot.get("oxplow.extensionInstances", None))
        else {
            return BTreeMap::new();
        };
        let scope = if setting.origin == Some(oxplow_config::settings::Origin::Global) {
            Scope::Global
        } else {
            Scope::Project
        };
        let all: BTreeMap<String, oxplow_config::ExtensionInstanceConfig> = setting
            .value
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default();
        all.into_iter()
            .map(|(name, config)| (name, (scope, config)))
            .collect()
    }

    fn instance_settings(
        &self,
    ) -> Result<oxplow_config::settings::SettingsStore, oxplow_config::settings::SettingsError>
    {
        let global = self
            .deps
            .global_dir
            .as_deref()
            .ok_or(oxplow_config::settings::SettingsError::Storage)?;
        crate::settings::store(
            &self.deps.layout,
            global,
            self.deps.secrets.clone(),
            &self.extensions(),
        )
    }

    fn project_level(&self) -> oxplow_config::settings::Level {
        use oxplow_config::settings::Level;
        if self
            .instance_settings()
            .ok()
            .and_then(|store| {
                store
                    .snapshot()
                    .and_then(|snapshot| {
                        snapshot.get("oxplow.extensionInstances", Some(Level::Local))
                    })
                    .ok()
            })
            .is_some_and(|value| value.value.is_some())
        {
            Level::Local
        } else {
            Level::Project
        }
    }

    /// The highest project-scoped override, without inheriting global values.
    fn project_instances(&self) -> BTreeMap<String, oxplow_config::ExtensionInstanceConfig> {
        self.instances_at(self.project_level())
    }

    fn instances_at(
        &self,
        level: oxplow_config::settings::Level,
    ) -> BTreeMap<String, oxplow_config::ExtensionInstanceConfig> {
        self.instance_settings()
            .and_then(|store| {
                store
                    .snapshot()
                    .and_then(|snapshot| snapshot.get("oxplow.extensionInstances", Some(level)))
            })
            .ok()
            .and_then(|value| value.value)
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default()
    }

    /// When the machine's instances file last changed (none: no file).
    fn global_mtime(&self) -> Option<std::time::SystemTime> {
        let dir = self.deps.global_dir.as_ref()?;
        std::fs::metadata(dir.join("global.yaml"))
            .and_then(|m| m.modified())
            .ok()
    }

    /// This machine's global map through the shared settings service.
    fn global_instances(&self) -> BTreeMap<String, oxplow_config::ExtensionInstanceConfig> {
        self.instances_at(oxplow_config::settings::Level::Global)
    }

    /// Whose `instance` is, and whether a project entry replaces a global
    /// one here. A project's entry is the project's — its config and its
    /// credentials — whatever the person has globally, so a global one of
    /// the same name appearing or going never moves it onto other
    /// credentials. An instance configured nowhere is the
    /// project's too.
    fn scope_of(&self, instance: &str) -> (Scope, bool) {
        let scope = self
            .scoped_instances()
            .get(instance)
            .map(|(scope, _)| *scope)
            .unwrap_or(Scope::Project);
        let overridden = scope == Scope::Project
            && self.project_instances().contains_key(instance)
            && self.global_instances().contains_key(instance);
        (scope, overridden)
    }

    /// The machine's instances file changed since the last reconcile
    /// (another project's oxplow wrote it): reconcile. Called on the sync
    /// timer; `true` when it did.
    pub async fn reconcile_if_global_changed(&self) -> bool {
        // A global instance whose credentials another oxplow changed
        // restarts on them: their values are in the keychain,
        // which nothing here can watch, so the other bumped a count.
        let changed: Vec<String> = match self.deps.global_dir.as_ref() {
            None => Vec::new(),
            Some(dir) => {
                let now = oxplow_config::CredentialGenerations::load(dir);
                let mut file = self.global.lock();
                let changed = now
                    .iter()
                    .filter(|(name, n)| file.credentials_seen.get(*name) != Some(n))
                    .map(|(name, _)| name.clone())
                    .collect();
                file.credentials_seen = now;
                changed
            }
        };
        let mut restarted = false;
        for instance in changed {
            // A project/local connection can inherit a global secret too.
            restarted |= self.stop(&instance).await;
        }
        if !restarted && self.global.lock().reconciled_at == self.global_mtime() {
            return false;
        }
        self.reconcile().await;
        true
    }

    /// One instance's view, before its collectors' read states.
    fn view_of(
        &self,
        ext: &Extension,
        spec: &ProviderSpec,
        id: &str,
        cfg: Option<&oxplow_config::ExtensionInstanceConfig>,
        (scope, overridden): (Scope, bool),
        credential_presence: &BTreeMap<String, bool>,
    ) -> ProviderInstanceView {
        let instance = spec::instance_name(&ext.namespace, id);
        let dir = host::ext_dir(self.deps.project_dir(), ext);
        let declared =
            spec::read_declarations(spec, &|rel| std::fs::read_to_string(dir.join(rel)).ok()).ok();
        let config_schema = declared
            .as_ref()
            .map(|d| d.config_schema.clone())
            .unwrap_or(Value::Null);
        let collectors = declared
            .map(|d| {
                d.collectors
                    .into_iter()
                    .map(|c| CollectorView {
                        name: c.name,
                        entity: c.entity,
                        status: "never".into(),
                        error: None,
                        last_read_at: None,
                        records: 0,
                    })
                    .collect()
            })
            .unwrap_or_default();
        ProviderInstanceView {
            scope,
            overridden,
            extension: ext.name.clone(),
            provider: spec.id.clone(),
            instance_id: id.to_string(),
            capability: spec.capability.clone(),
            enabled: cfg.is_some_and(|c| c.enabled),
            config: cfg.map(|c| c.config.clone()).unwrap_or_else(|| json!({})),
            config_schema,
            credentials: spec
                .credentials
                .iter()
                .map(|c| {
                    let account = match &c.secret_ref {
                        Some(reference) => crate::extension::extension_secrets::account(
                            &self.deps.project,
                            &ext.namespace,
                            reference,
                        ),
                        None => crate::collector_runner::instance_credential_account(
                            credential_scope(&self.deps, scope),
                            &ext.namespace,
                            id,
                            &c.name,
                        ),
                    };
                    let secrets = self.deps.secrets.as_ref();
                    let sign_in = c.oauth.as_ref().map(|_| oauth::state(secrets, &account));
                    InstanceCredential {
                        name: c.name.clone(),
                        set: match &sign_in {
                            Some(state) => {
                                matches!(state, oauth::SignInState::SignedIn { .. })
                            }
                            None if c.secret_ref.is_some() => {
                                secrets.get(&account).ok().flatten().is_some()
                            }
                            None => credential_presence
                                .get(&provider_credential_key(&ext.namespace, id, &c.name))
                                .copied()
                                .unwrap_or(false),
                        },
                        sign_in,
                        redirect_port: c.oauth.as_ref().and_then(|o| o.redirect_port),
                    }
                })
                .collect(),
            health: self
                .health(&instance)
                .unwrap_or_else(|| InstanceHealth::new(InstanceState::Off)),
            collectors,
            instance,
        }
    }

    /// Every declared provider's default instance and every configured
    /// instance, with health.
    pub async fn list(&self) -> Vec<ProviderInstanceView> {
        let scoped = self.scoped_instances();
        let configured: BTreeMap<_, _> = scoped
            .iter()
            .map(|(name, (_, config))| (name.clone(), config.clone()))
            .collect();
        let extensions = self.extensions();
        let settings = self.instance_settings().ok();
        let credential_presence: BTreeMap<String, bool> = settings
            .as_ref()
            .and_then(|store| {
                let keys = store
                    .registry
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .definitions()
                    .filter(|definition| definition.key.contains(".providerCredentials."))
                    .map(|definition| definition.key.clone())
                    .collect::<Vec<_>>();
                let snapshot = store.snapshot().ok()?;
                // A credential that can't be read counts as not set.
                Some(
                    keys.into_iter()
                        .map(|key| {
                            let set = snapshot.inspect(&key, None).is_ok_and(|v| v.is_set);
                            (key, set)
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .unwrap_or_default()
            .into_iter()
            .collect();
        let scope_of = |instance: &str| {
            scoped
                .get(instance)
                .map_or(Scope::Project, |(scope, _)| *scope)
        };
        // Maps replace whole levels; determine shadowing once for the list.
        let global = settings
            .as_ref()
            .and_then(|store| {
                store
                    .snapshot()
                    .and_then(|snapshot| {
                        snapshot.get(
                            "oxplow.extensionInstances",
                            Some(oxplow_config::settings::Level::Global),
                        )
                    })
                    .ok()
            })
            .and_then(|value| value.value)
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        let overridden = |instance: &str| {
            scope_of(instance) == Scope::Project
                && configured.contains_key(instance)
                && global.contains_key(instance)
        };
        let mut out: BTreeMap<String, ProviderInstanceView> = BTreeMap::new();
        for ext in extensions.iter().filter(|e| e.enabled) {
            for spec in &ext.providers {
                let instance = spec::instance_name(&ext.namespace, &spec.id);
                // A config entry under a provider's own id that names
                // another provider is that other provider's instance.
                if configured
                    .get(&instance)
                    .is_some_and(|c| c.provider.as_deref().is_some_and(|p| p != spec.id))
                {
                    continue;
                }
                let view = self.view_of(
                    ext,
                    spec,
                    &spec.id,
                    configured.get(&instance),
                    (scope_of(&instance), overridden(&instance)),
                    &credential_presence,
                );
                out.insert(instance, view);
            }
        }
        for (instance, cfg) in &configured {
            if out.contains_key(instance) {
                continue;
            }
            let view = match Self::resolve_in(
                &extensions,
                instance,
                cfg.provider.as_deref(),
                scope_of(instance),
            ) {
                Ok(r) => self.view_of(
                    &r.ext,
                    &r.spec,
                    &r.id,
                    Some(cfg),
                    (scope_of(instance), overridden(instance)),
                    &credential_presence,
                ),
                Err(reason) => {
                    let (extension, id) = instance.split_once('/').unwrap_or((instance, ""));
                    // A global instance of an extension this project
                    // doesn't have is the person's elsewhere: not this
                    // project's to list. One of an extension it has that
                    // doesn't resolve is listed, so it can be seen and
                    // removed.
                    let (scope, overridden) = (scope_of(instance), overridden(instance));
                    let here = extensions
                        .iter()
                        .any(|e| e.enabled && e.namespace == extension);
                    if scope == Scope::Global && !here {
                        continue;
                    }
                    ProviderInstanceView {
                        scope,
                        overridden,
                        extension: extension.into(),
                        provider: cfg.provider.clone().unwrap_or_else(|| id.into()),
                        instance_id: id.into(),
                        capability: String::new(),
                        enabled: cfg.enabled,
                        config: cfg.config.clone(),
                        config_schema: Value::Null,
                        credentials: Vec::new(),
                        health: InstanceHealth::new(InstanceState::Missing { reason }),
                        collectors: Vec::new(),
                        instance: instance.clone(),
                    }
                }
            };
            out.insert(instance.clone(), view);
        }
        let store = oxplow_db::SqliteProviderCollectorStore::new(self.deps.db.clone());
        for view in out.values_mut() {
            let states = store.for_instance(&view.instance).await.unwrap_or_default();
            for c in &mut view.collectors {
                if let Some(st) = states.iter().find(|s| s.collector == c.name) {
                    c.status = st.status.clone();
                    c.error = st.error.clone();
                    c.last_read_at = st.last_read_at.clone();
                    c.records = st.records;
                }
            }
        }
        out.into_values().collect()
    }

    /// Make the running instances match the project's config.
    pub async fn reconcile(&self) {
        // Activation owns the running instances: ask it for a generation.
        self.deps.catalog.changed();
    }

    /// Once its first reconcile has run — at once after that.
    pub async fn first_reconciled(&self) {
        let mut done = self.reconciled.subscribe();
        let _ = done.wait_for(|d| *d).await;
    }

    /// Why `instance` is automatically disabled on this machine
    /// (`contribution_health`).
    pub(super) async fn disabled_reason(
        &self,
        instance: &str,
    ) -> Result<Option<String>, DomainError> {
        self.contribution_health
            .disabled_reason(&contribution_key(instance))
            .await
    }

    /// Check `ext`'s provider `spec` against `config` without enabling it
    /// — as its default instance: consent, spawn, handshake, `check`, then
    /// stop.
    pub async fn check(
        &self,
        ext: &Extension,
        spec: &ProviderSpec,
        config: Value,
    ) -> Result<(), HostError> {
        self.check_as(ext, spec, &spec.id, Scope::Project, config)
            .await
    }

    /// [`Self::check`] as instance `id` of `scope` (its own credentials).
    async fn check_as(
        &self,
        ext: &Extension,
        spec: &ProviderSpec,
        id: &str,
        scope: Scope,
        config: Value,
    ) -> Result<(), HostError> {
        let instance = self.instance(ext, spec, id, scope, config).await?;
        let live = instance.start().await?;
        live.conn.shutdown(self.deps.shutdown_grace).await;
        Ok(())
    }

    async fn instance(
        &self,
        ext: &Extension,
        spec: &ProviderSpec,
        id: &str,
        scope: Scope,
        config: Value,
    ) -> Result<Arc<Instance>, HostError> {
        let snapshot = self.deps.catalog.snapshot(self.deps.project_dir());
        self.instance_in_snapshot(&snapshot, ext, spec, id, scope, config)
            .await
    }

    /// Construct an instance using the exact catalog snapshot that selected
    /// its declaration. Candidate generation staging must not silently capture
    /// ownership from a newer raw catalog load.
    pub(super) async fn instance_in_snapshot(
        &self,
        snapshot: &crate::extension::extension_catalog::CatalogSnapshot,
        ext: &Extension,
        spec: &ProviderSpec,
        id: &str,
        scope: Scope,
        config: Value,
    ) -> Result<Arc<Instance>, HostError> {
        let name = spec::instance_name(&ext.namespace, id);
        let declared = deployment_of(&self.deps, ext, spec).await?.declared;
        let unchanged = self
            .deps
            .catalog
            .snapshot(self.deps.project_dir())
            .source_generation()
            == snapshot.source_generation();
        // Checks of unactivated candidates may start a process, but cannot
        // acquire private state under an active installation's identity.
        let state = crate::extension::extensions::owner(snapshot.extensions(), &ext.name)
            .filter(|current| {
                unchanged && *current == ext && current.enabled && current.providers.contains(spec)
            })
            .map(|_| {
                (
                    crate::extension::extension_state::StateSource::new(
                        crate::extension::extension_state::StateHost::new(
                            self.deps.catalog.clone(),
                            self.deps.project_dir().to_path_buf(),
                        ),
                        self.deps.db.clone(),
                    ),
                    crate::extension::extension_configuration::ConfigurationSource::new(
                        crate::extension::extension_configuration::ConfigurationHost::new(
                            self.deps.catalog.clone(),
                            &self.deps.layout,
                        )
                        .with_settings(
                            self.deps
                                .global_dir
                                .clone()
                                .unwrap_or_else(|| self.deps.layout.global_fallback()),
                            self.deps.secrets.clone(),
                        ),
                        self.deps.db.clone(),
                    ),
                    oxplow_domain::run::ContributionRef {
                        id: oxplow_domain::contribution::ContributionId::new(
                            &ext.namespace,
                            oxplow_domain::contribution::ContributionKind::Provider,
                            &spec.id,
                        ),
                        extension: ext.name.clone(),
                        version: ext.version.clone(),
                        generation: Some(snapshot.generation().to_string()),
                        deployment: ext.deployment.hash().map(str::to_owned),
                    },
                )
            });
        Ok(Arc::new_cyclic(|this| Instance {
            name,
            id: id.to_string(),
            scope,
            ext: ext.clone(),
            spec: spec.clone(),
            config,
            declared,
            deps: self.deps.clone(),
            registry: self.me.clone(),
            live: tokio::sync::Mutex::new(None),
            stopped: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            admitted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            starting: tokio::sync::Mutex::new(()),
            renewed_at: parking_lot::Mutex::new(BTreeMap::new()),
            failed_keys: parking_lot::Mutex::new(std::collections::VecDeque::new()),
            not_before: parking_lot::Mutex::new(None),
            reading: parking_lot::Mutex::new(std::collections::HashMap::new()),
            host_calls: host::HostCalls::new(
                spec.needs.clone(),
                crate::grants::grant_of(ext),
                self.deps.sql.clone(),
                state.clone(),
            ),
            this: this.clone(),
            announced: parking_lot::Mutex::new(None),
        }))
    }

    /// How many times `instance` has been disabled.
    fn disable_epoch(&self, instance: &str) -> u64 {
        self.disables.lock().get(instance).copied().unwrap_or(0)
    }

    /// The host of `instance`'s capability. Every capability a spec may
    /// name has one (`Services` builds them), so none is a wiring fault.
    fn host_of(&self, instance: &Instance) -> Result<&Arc<dyn CapabilityHost>, String> {
        self.hosts
            .get(instance.spec.capability.as_str())
            .ok_or_else(|| format!("nothing hosts `{}` providers", instance.spec.capability))
    }

    /// A run of `call` on the instance its input names: an `instance`
    /// field, else the instance its `ref` is of, else the provider's own.
    /// Its events are the instance's, its inverse a call of the command
    /// declared over the operation it names (with the instance, so an
    /// undo goes back to it).
    async fn run_op(
        &self,
        call: crate::commands::ProviderCall,
    ) -> Result<HandlerOutput, CommandError> {
        let crate::commands::ProviderCall {
            extension,
            provider,
            op,
            mut input,
            invocation,
        } = call;
        let named = input
            .as_object_mut()
            .and_then(|o| o.remove("instance"))
            .and_then(|v| v.as_str().map(str::to_string));
        let id = named
            .or_else(|| {
                input
                    .get("uri")
                    .and_then(Value::as_str)
                    .and_then(instance_of_ref)
            })
            .unwrap_or_else(|| provider.clone());
        let instance = self
            .running
            .lock()
            .await
            .values()
            .find(|i| i.ext.name == extension && i.spec.id == provider && i.id == id)
            .cloned()
            .ok_or_else(|| CommandError::Unavailable {
                message: format!("`{extension}/{provider}` has no running instance `{id}`"),
                retry_after_ms: None,
            })?;
        let out = instance
            .invoke(
                &invocation.run,
                &op,
                input,
                invocation.idempotency_key.clone(),
            )
            .await?;
        let events = out
            .events
            .into_iter()
            .map(|d| instance.envelope(invocation.actor(), d))
            .collect::<Result<Vec<_>, _>>()?;
        let inverse = match out.inverse {
            None => None,
            Some(c) if spec::contract_of(&instance.spec).verb(&c.command).is_some() => {
                let Some(family) = spec::contract_of(&instance.spec).dispatch else {
                    return Err(CommandError::Failed {
                        message: format!(
                            "provider `{}` returned an inverse `{}`, a {} verb nothing undoes \
                             through",
                            instance.name, c.command, instance.spec.capability
                        ),
                    });
                };
                Some(CommandCall {
                    name: format!("{family}.{}", c.command),
                    input: c.input,
                })
            }
            Some(c) => {
                let bus = self.bus.upgrade().ok_or_else(|| CommandError::Failed {
                    message: "the command bus is gone".into(),
                })?;
                let op = oxplow_domain::OpRef {
                    scope: oxplow_domain::contribution::ContributionId::new(
                        &instance.ext.namespace,
                        oxplow_domain::contribution::ContributionKind::Provider,
                        &provider,
                    )
                    .to_string(),
                    op: c.command.clone(),
                };
                let name = bus.command_for_op(&op).ok_or_else(|| CommandError::Failed {
                    message: format!(
                        "`{extension}` declares no command over `{provider}`'s `{}`, the inverse it returned",
                        c.command
                    ),
                })?;
                let mut input = c.input;
                if let Some(o) = input.as_object_mut() {
                    o.entry("instance")
                        .or_insert_with(|| Value::String(id.clone()));
                }
                Some(CommandCall { name, input })
            }
        };
        Ok(HandlerOutput {
            caller_result: None,
            result: out.result,
            inverse,
            events,
            after_commit: None,
            unchanged: false,
        })
    }

    /// Stop `instance`: its commands and capability provider go, and its
    /// process dies. `false` when it wasn't running.
    pub async fn stop(&self, instance: &str) -> bool {
        let running = {
            let mut instances = self.running.lock().await;
            let Some(current) = instances.get(instance) else {
                return false;
            };
            if current.is_stopped() {
                return false;
            }
            self.halt_locked(&mut instances, instance)
        };
        let Some(running) = running else {
            return false;
        };
        self.tear_down(running).await;
        true
    }

    /// Stop every running instance at once, each process shut down the
    /// orderly way: what the daemon does before it exits.
    pub async fn shutdown_all(&self) {
        let all: Vec<Arc<Instance>> = {
            let mut running = self.running.lock().await;
            let names: Vec<_> = running.keys().cloned().collect();
            names
                .iter()
                .filter_map(|name| self.halt_locked(&mut running, name))
                .collect()
        };
        let mut stopping = tokio::task::JoinSet::new();
        for running in all {
            stopping.spawn(async move {
                let ended = running.live.lock().await.take();
                running.end(ended).await;
            });
        }
        while stopping.join_next().await.is_some() {}
    }

    /// Unregister a stopped instance and end its process.
    async fn tear_down(&self, running: Arc<Instance>) {
        running
            .stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        running
            .admitted
            .store(false, std::sync::atomic::Ordering::Release);
        self.deps.catalog.changed();
        let ended = running.live.lock().await.take();
        running.end(ended).await;
    }

    /// A person's Check / Enable / Disable on Settings → Integrations:
    /// write `extensionInstances.<instance>` through `oxplow.config.set` and, to
    /// enable, run `oxplow.contribution.enable`. Enabling checks first: an
    /// unconfigured instance is refused and nothing is
    /// written.
    pub async fn set_instance(
        &self,
        actor: &Actor,
        instance: &str,
        enabled: bool,
        config: Value,
    ) -> Result<ProviderInstanceView, CommandError> {
        let Resolved {
            ext,
            spec,
            id,
            scope,
        } = self
            .resolve(instance)
            .map_err(|message| CommandError::Invalid {
                field: Some("/instance".into()),
                message,
            })?;
        if enabled {
            match self.check_as(&ext, &spec, &id, scope, config.clone()).await {
                Ok(()) => {}
                Err(HostError::Unconfigured { problems, .. }) => {
                    let first = problems.first();
                    return Err(CommandError::Invalid {
                        field: Some(format!(
                            "/config{}",
                            first.map(|p| p.path.as_str()).unwrap_or_default()
                        )),
                        message: problems
                            .iter()
                            .map(|p| format!("{} {}", p.path, p.message))
                            .collect::<Vec<_>>()
                            .join("; "),
                    });
                }
                Err(e) => {
                    return Err(CommandError::Failed {
                        message: e.to_string(),
                    });
                }
            }
        }
        let bus = self.bus.upgrade().ok_or_else(|| CommandError::Failed {
            message: "the command bus is gone".into(),
        })?;
        // Enable (clearing an automatic disable) before writing: a failed
        // enable writes nothing, so the config never says enabled for an
        // instance that wasn't. The write then starts it (a reconcile).
        if enabled {
            let key = contribution_key(instance);
            bus.run(
                actor,
                crate::contribution_health::ENABLE,
                json!({ "namespace": key.namespace, "kind": key.kind, "contribution": key.contribution }),
                false,
            )
            .await?;
        }
        {
            // The instances as they are now, not as they were before the
            // check: another row's change meanwhile stands.
            let gate = self.instances_gate.lock().await;
            let Resolved { scope, .. } =
                self.resolve(instance)
                    .map_err(|message| CommandError::Invalid {
                        field: Some("/instance".into()),
                        message,
                    })?;
            // It is written where it lives: the project's entry (its own,
            // or its replacement of a global one), else the machine's file.
            let home = if scope == Scope::Global && !self.project_instances().contains_key(instance)
            {
                Scope::Global
            } else {
                Scope::Project
            };
            self.write_instances(&gate, actor, home, |all| {
                let was = all.get(instance);
                let sync_minutes = was.and_then(|c| c.sync_minutes);
                let provider = was.and_then(|c| c.provider.clone());
                all.insert(
                    instance.to_string(),
                    oxplow_config::ExtensionInstanceConfig {
                        enabled,
                        config,
                        sync_minutes,
                        provider,
                    },
                );
                Ok(())
            })
            .await?;
        }
        self.reconcile().await;
        self.view(instance).await
    }

    /// A person adds another instance of `provider`: `instance`
    /// (`<extension>/<instance id>`), off and unconfigured until they set
    /// it up — the project's (written through `oxplow.config.set`:
    /// `extensionInstances` is a person's key, so an agent's is refused or
    /// proposed) or, with `Scope::Global`, their own on this machine
    /// (`global.yaml`, a person's only). Refused when
    /// the extension doesn't declare `provider`, or the id is taken — by
    /// another instance, or as another provider's own id.
    pub async fn add_instance(
        &self,
        actor: &Actor,
        instance: &str,
        provider: &str,
        scope: Scope,
    ) -> Result<ProviderInstanceView, CommandError> {
        let invalid = |message: String| CommandError::Invalid {
            field: Some("/instance".into()),
            message,
        };
        let Resolved { ext, id, .. } =
            self.resolve_as(instance, Some(provider)).map_err(invalid)?;
        if id != provider && ext.providers.iter().any(|p| p.id == id) {
            return Err(invalid(format!(
                "`{id}` is already the id of one of `{}`'s providers (its default instance)",
                ext.name
            )));
        }
        {
            let gate = self.instances_gate.lock().await;
            if self.instances_config().contains_key(instance) {
                return Err(invalid(format!("`{instance}` is already an instance")));
            }
            self.write_instances(&gate, actor, scope, |all| {
                if all.contains_key(instance) {
                    return Err(invalid(format!("`{instance}` is already an instance")));
                }
                all.insert(
                    instance.to_string(),
                    oxplow_config::ExtensionInstanceConfig {
                        enabled: false,
                        config: json!({}),
                        sync_minutes: None,
                        provider: (id != provider).then(|| provider.to_string()),
                    },
                );
                Ok(())
            })
            .await?;
        }
        self.reconcile().await;
        self.view(instance).await
    }

    /// A person turns the global instance `instance` off in this project
    /// only: the project gets its own entry of the same name —
    /// off, with the global one's config and provider — which replaces it
    /// here (and is the project's, credentials included); every
    /// other project keeps running it, and removing the entry brings it
    /// back here. Written through `oxplow.config.set`, so an agent's is refused
    /// or proposed.
    pub async fn off_here(
        &self,
        actor: &Actor,
        instance: &str,
    ) -> Result<ProviderInstanceView, CommandError> {
        let invalid = |message: String| CommandError::Invalid {
            field: Some("/instance".into()),
            message,
        };
        {
            let gate = self.instances_gate.lock().await;
            if self.project_instances().contains_key(instance) {
                return Err(invalid(format!(
                    "`{instance}` already has this project's own entry"
                )));
            }
            let Some(global) = self.global_instances().get(instance).cloned() else {
                return Err(invalid(format!(
                    "`{instance}` isn't one of your global instances"
                )));
            };
            self.write_instances(&gate, actor, Scope::Project, |all| {
                all.insert(
                    instance.to_string(),
                    oxplow_config::ExtensionInstanceConfig {
                        enabled: false,
                        ..global
                    },
                );
                Ok(())
            })
            .await?;
        }
        self.reconcile().await;
        self.view(instance).await
    }

    /// A person removes `instance`: it stops, its config entry and its
    /// credentials on this machine go. A project's replacement of a global
    /// instance is what goes first — with its own credentials; the global
    /// one then shows through, on its own.
    pub async fn remove_instance(&self, actor: &Actor, instance: &str) -> Result<(), CommandError> {
        // A sign-in under way would store a token for what's gone — or,
        // for a project's replacement of a global one, under the removed
        // entry's account.
        self.abandon_sign_ins(|(of, _)| of == instance).await;
        let missing = || CommandError::Invalid {
            field: Some("/instance".into()),
            message: format!("no provider instance `{instance}`"),
        };
        let (gone, home, still_there, credential_level) = {
            let gate = self.instances_gate.lock().await;
            let resolved = self.resolve(instance).ok();
            let in_project = self.project_instances().contains_key(instance);
            let in_global = self.global_instances().contains_key(instance);
            // A project's replacement of a global one: the global one stays.
            let home = match (in_project, in_global) {
                (true, _) => Scope::Project,
                (false, true) => Scope::Global,
                (false, false) => return Err(missing()),
            };
            let credential_level = match home {
                Scope::Project => self.project_level(),
                Scope::Global => oxplow_config::settings::Level::Global,
            };
            self.write_instances(&gate, actor, home, |all| {
                all.remove(instance).map(|_| ()).ok_or_else(missing)
            })
            .await?;
            (
                Gone::of(instance, resolved),
                home,
                in_project && in_global,
                credential_level,
            )
        };
        self.reconcile().await;
        // Its credentials go with it — a project's replacement's are its
        // own, never the global one's that now shows through —
        // named by the extension; one that no longer declares the
        // provider (when Remove is offered) has none left to name.
        let names = gone.credentials.clone().unwrap_or_default();
        for credential in &names {
            if credential.secret_ref.is_some() {
                continue;
            }
            let name = &credential.name;
            if credential.oauth.is_some() {
                let account = crate::collector_runner::instance_credential_account(
                    credential_scope(&self.deps, home),
                    &gone.namespace,
                    &gone.id,
                    name,
                );
                if self.deps.secrets.delete(&account).is_err() {
                    tracing::warn!(%instance, credential = %name, "removing an instance's sign-in failed");
                }
            } else if let Ok(store) = self.instance_settings() {
                let key = provider_credential_key(&gone.namespace, &gone.id, name);
                // The instance was removed from the registry inventory already.
                if store
                    .registry
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&key)
                    .is_none()
                {
                    store
                        .registry
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .register(provider_credential_definition(
                            &gone.namespace,
                            &gone.id,
                            name,
                        ))
                        .map_err(|_| CommandError::Failed {
                            message: "credential settings unavailable".into(),
                        })?;
                }
                if store.unset(&key, credential_level).is_err() {
                    tracing::warn!(%instance, credential = %name, "removing an instance's credential failed");
                }
            }
        }
        // The global one showing through keeps what it has.
        if still_there {
            return Ok(());
        }
        self.health.lock().remove(instance);
        if let Err(e) = self
            .contribution_health
            .forget(&contribution_key(instance))
            .await
        {
            tracing::warn!(%instance, error = %e, "forgetting an instance's health failed");
        }
        if let Err(e) = oxplow_db::SqliteProviderCollectorStore::new(self.deps.db.clone())
            .remove_instance(instance)
            .await
        {
            tracing::warn!(%instance, error = %e, "forgetting an instance's reads failed");
        }
        // Clear only preferences at the removed instance's own level.
        // Other capabilities and higher-level overrides inherit independently.
        let store = self
            .instance_settings()
            .map_err(|error| CommandError::Failed {
                message: error.to_string(),
            })?;
        for capability in oxplow_domain::capability::choosable() {
            let key = oxplow_config::core_settings::active_provider_key(capability.id);
            let chosen = store
                .snapshot()
                .and_then(|snapshot| snapshot.get(&key, Some(credential_level)))
                .map_err(|error| CommandError::Failed {
                    message: error.to_string(),
                })?;
            if chosen.value.as_ref().and_then(serde_json::Value::as_str) != Some(gone.id.as_str()) {
                continue;
            }
            let bus = self.bus.upgrade().ok_or_else(|| CommandError::Failed {
                message: "the command bus is gone".into(),
            })?;
            bus.run(
                actor,
                crate::commands::config_commands::UNSET,
                json!({ "key": key, "level": credential_level }),
                matches!(actor, Actor::Human),
            )
            .await?;
        }
        Ok(())
    }

    /// Change `scope`'s instances as `actor` by `edit`, which sees them as
    /// they are now — under the `instances_gate` the caller holds (`_gate`)
    /// and, for the machine's file, its cross-process lock: the project's
    /// through `oxplow.config.set` (`extensionInstances` is a person's key), the
    /// machine's file directly — a person's only: no command reaches it,
    /// so no agent or page can. The caller reconciles once it lets go of
    /// the gate.
    async fn write_instances(
        &self,
        _gate: &tokio::sync::MutexGuard<'_, ()>,
        actor: &Actor,
        scope: Scope,
        edit: impl FnOnce(
            &mut BTreeMap<String, oxplow_config::ExtensionInstanceConfig>,
        ) -> Result<(), CommandError>,
    ) -> Result<(), CommandError> {
        let bus = self.bus.upgrade().ok_or_else(|| CommandError::Failed {
            message: "the command bus is gone".into(),
        })?;
        let level = match scope {
            Scope::Project => self.project_level(),
            Scope::Global => oxplow_config::settings::Level::Global,
        };
        let mut all = self.instances_at(level);
        edit(&mut all)?;
        let (command, input) = if all.is_empty() {
            // Removing the last row removes this level's override. Generic
            // config.set of {} remains an explicit empty atomic map.
            (
                crate::commands::config_commands::UNSET,
                json!({ "key": "oxplow.extensionInstances", "level": level }),
            )
        } else {
            (
                crate::commands::config_commands::SET,
                json!({ "key": "oxplow.extensionInstances", "value": all, "level": level }),
            )
        };
        bus.run(actor, command, input, matches!(actor, Actor::Human))
            .await?;
        Ok(())
    }

    /// `instance`'s declared credential `name`: its keychain account on
    /// this machine, how it is declared, and the instance it is of. The
    /// instance must exist: a credential is an instance's own.
    fn credential(
        &self,
        instance: &str,
        name: &str,
    ) -> Result<(String, spec::CredentialDecl, Resolved), DomainError> {
        let resolved = self.resolve(instance).map_err(DomainError::Invalid)?;
        let Resolved {
            ext,
            spec,
            id,
            scope,
        } = &resolved;
        let Some(decl) = spec.credentials.iter().find(|c| c.name == name).cloned() else {
            let names = spec.credential_names();
            return Err(DomainError::Invalid(format!(
                "provider `{}` declares no credential `{name}` (it declares: {})",
                spec.approval_name(&ext.namespace),
                if names.is_empty() {
                    "none".to_string()
                } else {
                    names.join(", ")
                }
            )));
        };
        let account = crate::collector_runner::instance_credential_account(
            credential_scope(&self.deps, *scope),
            &ext.namespace,
            id,
            name,
        );
        Ok((account, decl, resolved))
    }

    /// Set (or, with `None`, forget) `instance`'s credential `name` in
    /// this machine's keychain. One the person signs in for is never
    /// given a value — forgetting it signs them out.
    pub fn set_credential(
        &self,
        instance: &str,
        name: &str,
        value: Option<&str>,
    ) -> Result<(), DomainError> {
        let (account, decl, resolved) = self.credential(instance, name)?;
        if decl.secret_ref.is_some() {
            return Err(DomainError::Invalid(
                "manage this credential through its host secret reference".into(),
            ));
        }
        if decl.oauth.is_some() && value.is_some() {
            return Err(DomainError::Invalid(format!(
                "`{name}` is a credential you sign in for (Settings → Integrations → Sign \
                 in); it isn't given a value"
            )));
        }
        if decl.oauth.is_some() {
            return self
                .deps
                .secrets
                .delete(&account)
                .map_err(|_| DomainError::Storage("credential storage unavailable".into()));
        }
        let level = match resolved.scope {
            Scope::Project => self.project_level(),
            Scope::Global => oxplow_config::settings::Level::Global,
        };
        let store = self
            .instance_settings()
            .map_err(|_| DomainError::Storage("settings unavailable".into()))?;
        let key = provider_credential_key(&resolved.ext.namespace, &resolved.id, name);
        match value {
            Some(value) => store.set(&key, json!(value), level),
            None => store.unset(&key, level),
        }
        .map_err(|_| DomainError::Storage("credential storage unavailable".into()))
    }

    /// `instance`'s credential changed: it restarts on the new value (a
    /// running one), or starts if the credential was what it lacked. A
    /// global instance's runs in every project: the change is counted
    /// where every other oxplow on the machine looks, and each restarts
    /// it on its next tick.
    pub async fn credential_changed(&self, instance: &str) {
        if let (Scope::Global, Some(dir)) = (self.scope_of(instance).0, &self.deps.global_dir) {
            match oxplow_config::CredentialGenerations::bump(dir, instance) {
                Ok(n) => {
                    self.global
                        .lock()
                        .credentials_seen
                        .insert(instance.to_string(), n);
                }
                Err(e) => {
                    tracing::warn!(%instance, error = %e, "telling other projects its credentials changed failed")
                }
            }
        }
        self.stop(instance).await;
        self.reconcile().await;
    }

    /// Human secret rotation/revocation stops every admitted consumer of the
    /// reference before reconciling. Instances never retain old authority.
    pub async fn extension_secret_changed(
        &self,
        extension: &str,
        reference: &oxplow_domain::extension_secret::SecretRef,
    ) {
        let names: Vec<_> = self
            .running
            .lock()
            .await
            .iter()
            .filter(|(_, instance)| {
                instance.ext.name == extension
                    && instance
                        .spec
                        .credentials
                        .iter()
                        .any(|credential| credential.secret_ref.as_ref() == Some(reference))
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in names {
            self.stop(&name).await;
        }
        self.reconcile().await;
    }

    /// Start signing in for `instance`'s credential `name` (one declared
    /// with `oauth:`), its redirect coming back to `redirect_port` on the
    /// person's machine, where the shell listens: where the person goes
    /// to do it. The shell hands the redirect back by
    /// [`Self::complete_sign_in`]. A sign-in already under way for it is
    /// abandoned; one never finished ends after [`oauth::SIGN_IN_WAIT`],
    /// and the renderer hears `CredentialChanged` saying so.
    pub async fn begin_sign_in(
        &self,
        instance: &str,
        name: &str,
        redirect_port: u16,
    ) -> Result<BegunSignIn, DomainError> {
        let (account, decl, resolved) = self.credential(instance, name)?;
        let Some(oauth_decl) = decl.oauth else {
            return Err(DomainError::Invalid(format!(
                "`{name}` isn't a credential you sign in for; paste its value instead"
            )));
        };
        // Where it signs in, and where the code, the verifier and the
        // client secret go, are its deployment's declaration: the
        // declaration kept below is the one finishing checks again.
        let client_secret = match &oauth_decl.client_secret {
            None => None,
            Some(secret) => {
                match pasted_credential(&self.deps, &resolved.ext.namespace, &resolved.id, secret)?
                {
                    Some(value) => Some(value),
                    None => {
                        return Err(DomainError::Invalid(format!(
                            "set `{secret}` first: `{name}`'s sign-in needs it"
                        )));
                    }
                }
            }
        };
        let sign_in = oauth::begin(&oauth_decl, client_secret, redirect_port)
            .map_err(|e| DomainError::Invalid(format!("signing in for `{name}`: {e}")))?;
        let key = (instance.to_string(), name.to_string());
        // The old one is gone before the new one is tracked, and no finish
        // is half done meanwhile.
        let gate = self.sign_in_gate(&key);
        let _gate = gate.lock().await;
        // The one it replaces is told — another window's row may be
        // waiting on it.
        for replaced in self.abandon_sign_ins_locked(|k| *k == key) {
            self.sign_in_news(&key, replaced, Some("a newer sign-in replaced it".into()));
        }
        let seq = self
            .sign_in_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let expiry = tokio::spawn({
            let (me, key) = (self.me.clone(), key.clone());
            async move {
                tokio::time::sleep(oauth::SIGN_IN_WAIT).await;
                if let Some(registry) = me.upgrade() {
                    registry.expire_sign_in(key, seq).await;
                }
            }
        });
        self.sign_ins.lock().insert(
            key,
            SignInUnderWay {
                seq,
                account,
                pending: sign_in.pending,
                expiry,
            },
        );
        Ok(BegunSignIn {
            url: sign_in.authorize_url,
            sign_in: seq,
        })
    }

    /// A person ends sign-in `sign_in` for `instance`'s `name` (the row was
    /// left, or its browser never opened): nothing of it is kept — its
    /// verifier and client secret go now, not in five minutes — and its
    /// news says so. One already over is nothing to cancel.
    pub async fn cancel_sign_in(&self, instance: &str, name: &str, sign_in: SignInId) {
        let key = (instance.to_string(), name.to_string());
        let gate = self.sign_in_gate(&key);
        let _gate = gate.lock().await;
        let cancelled = {
            let mut sign_ins = self.sign_ins.lock();
            if sign_ins.get(&key).is_some_and(|s| s.seq == sign_in) {
                sign_ins.remove(&key)
            } else {
                None
            }
        };
        if let Some(cancelled) = cancelled {
            cancelled.expiry.abort();
            self.sign_in_news(&key, sign_in, Some("the sign-in was cancelled".into()));
        }
    }

    /// Tell the renderer how sign-in `sign_in` for `key` went
    /// (`CredentialChanged`, naming it).
    fn sign_in_news(&self, key: &(String, String), sign_in: SignInId, error: Option<String>) {
        self.deps
            .events
            .emit(crate::events::OxplowEvent::CredentialChanged {
                instance: key.0.clone(),
                name: key.1.clone(),
                sign_in: Some(sign_in),
                error,
            });
    }

    /// The redirect the shell caught for `instance`'s sign-in for `name`:
    /// `redirect` is the path and query the browser asked for. One that
    /// isn't that sign-in's is refused and the sign-in waits on; one that
    /// is ends it — the code exchanged (the provider re-checked as
    /// approved, with the declaration it began with) and the token kept —
    /// and answers then, so the browser hears at once; the instance
    /// restarts on it afterwards and the renderer is told
    /// (`CredentialChanged`) when it has. Once the sign-in is
    /// taken off the waiting list the finish runs to its end even if the
    /// caller goes away (a dropped connection to a remote daemon): it is
    /// never left half done. With no sign-in under way (never begun,
    /// finished, expired, abandoned) it is an error.
    pub async fn complete_sign_in(
        &self,
        instance: &str,
        name: &str,
        redirect: &str,
    ) -> Result<SignInCompletion, DomainError> {
        let me = self
            .me
            .upgrade()
            .ok_or_else(|| DomainError::Invalid("oxplow is shutting down".into()))?;
        let (instance, name, redirect) =
            (instance.to_string(), name.to_string(), redirect.to_string());
        tokio::spawn(async move { me.finish_sign_in(instance, name, redirect).await })
            .await
            .map_err(|e| DomainError::Invariant(format!("finishing the sign-in: {e}")))?
    }

    /// [`Self::complete_sign_in`]'s work, on a task of its own.
    async fn finish_sign_in(
        self: Arc<Self>,
        instance: String,
        name: String,
        redirect: String,
    ) -> Result<SignInCompletion, DomainError> {
        let key = (instance.clone(), name.clone());
        let gate = self.sign_in_gate(&key);
        let gate = gate.lock().await;
        let redirected = {
            let sign_ins = self.sign_ins.lock();
            let Some(under_way) = sign_ins.get(&key) else {
                return Err(DomainError::Invalid(format!(
                    "no sign-in for `{name}` of `{instance}` is under way"
                )));
            };
            match under_way.pending.redirected(&redirect) {
                Ok(redirected) => redirected,
                Err(reason) => return Ok(SignInCompletion::NotThisSignIn { reason }),
            }
        };
        let Some(under_way) = self.sign_ins.lock().remove(&key) else {
            return Err(DomainError::Invalid(format!(
                "no sign-in for `{name}` of `{instance}` is under way"
            )));
        };
        under_way.expiry.abort();
        let outcome = match redirected {
            oauth::Redirected::Refused(why) => Err(why),
            oauth::Redirected::Code(code) => {
                match self.still_declared(&instance, &name, &under_way) {
                    Err(why) => Err(why),
                    Ok(()) => match under_way.pending.exchange(&code).await {
                        Ok(token) => {
                            oauth::store(self.deps.secrets.as_ref(), &under_way.account, &token)
                        }
                        Err(why) => Err(why),
                    },
                }
            }
        };
        drop(gate);
        // The restart and the renderer's news follow on their own: the
        // browser isn't kept waiting for a slow `check`.
        let (me, error, seq) = (self.clone(), outcome.clone().err(), under_way.seq);
        tokio::spawn(async move {
            if error.is_none() {
                me.credential_changed(&instance).await;
            }
            me.sign_in_news(&(instance, name), seq, error);
        });
        Ok(match outcome {
            Ok(()) => SignInCompletion::SignedIn,
            Err(error) => SignInCompletion::Failed { error },
        })
    }

    /// A sign-in being finished may send its code, verifier and client
    /// secret only where its provider still declares the sign-in it began
    /// with, and the
    /// instance still keeps its credentials where it did — a global one
    /// turned off here, or a project entry of its name arriving, moves
    /// them, and the token mustn't go to the old place.
    fn still_declared(
        &self,
        instance: &str,
        name: &str,
        under_way: &SignInUnderWay,
    ) -> Result<(), String> {
        let (account, decl, _) = self.credential(instance, name).map_err(|e| e.to_string())?;
        if account != under_way.account {
            return Err(format!(
                "`{instance}` keeps its credentials elsewhere since the sign-in began; sign in again"
            ));
        }
        if decl.oauth.as_ref() != Some(under_way.pending.decl()) {
            return Err(format!(
                "where `{name}` signs in changed since the sign-in began; sign in again"
            ));
        }
        Ok(())
    }

    /// Sign-in `seq` for `key` was never finished: end it, and tell the
    /// renderer.
    async fn expire_sign_in(&self, key: (String, String), seq: SignInId) {
        let gate = self.sign_in_gate(&key);
        let _gate = gate.lock().await;
        let expired = {
            let mut sign_ins = self.sign_ins.lock();
            if sign_ins.get(&key).is_some_and(|s| s.seq == seq) {
                sign_ins.remove(&key)
            } else {
                None
            }
        };
        if expired.is_some() {
            self.sign_in_news(
                &key,
                seq,
                Some(format!(
                    "the sign-in wasn't finished within {} minutes",
                    oauth::SIGN_IN_WAIT.as_secs() / 60
                )),
            );
        }
    }

    /// End the sign-ins `which` picks, keeping nothing; one being finished
    /// is waited for first (each picked credential's gate, in key order).
    async fn abandon_sign_ins(&self, which: impl Fn(&(String, String)) -> bool) {
        let gates: Vec<_> = self
            .sign_in_gates
            .lock()
            .iter()
            .filter(|(k, _)| which(k))
            .map(|(_, g)| g.clone())
            .collect();
        let mut held = Vec::with_capacity(gates.len());
        for gate in &gates {
            held.push(gate.lock().await);
        }
        self.abandon_sign_ins_locked(which);
    }

    /// The gate of the sign-in for `key` (`(instance, credential)`).
    fn sign_in_gate(&self, key: &(String, String)) -> SignInGate {
        self.sign_in_gates
            .lock()
            .entry(key.clone())
            .or_default()
            .clone()
    }

    /// [`Self::abandon_sign_ins`], the gates already held.
    /// The numbers of the sign-ins it ended.
    fn abandon_sign_ins_locked(&self, which: impl Fn(&(String, String)) -> bool) -> Vec<SignInId> {
        let mut sign_ins = self.sign_ins.lock();
        let keys: Vec<_> = sign_ins.keys().filter(|k| which(k)).cloned().collect();
        let mut ended = Vec::new();
        for key in keys {
            if let Some(abandoned) = sign_ins.remove(&key) {
                abandoned.expiry.abort();
                ended.push(abandoned.seq);
            }
        }
        ended
    }

    /// Check `instance` with `config` for a person (Settings' Check): its
    /// view with the outcome as its state; nothing is enabled or written.
    pub async fn check_instance(
        &self,
        instance: &str,
        config: Value,
    ) -> Result<ProviderInstanceView, CommandError> {
        let Resolved {
            ext,
            spec,
            id,
            scope,
        } = self
            .resolve(instance)
            .map_err(|message| CommandError::Invalid {
                field: Some("/instance".into()),
                message,
            })?;
        let mut view = self.view(instance).await?;
        view.health.state = match self.check_as(&ext, &spec, &id, scope, config).await {
            Ok(()) => InstanceState::Ready,
            Err(HostError::Unconfigured { problems, .. }) => InstanceState::Unconfigured {
                problems: problems
                    .into_iter()
                    .map(|p| ConfigProblem {
                        path: p.path,
                        message: p.message,
                    })
                    .collect(),
            },
            Err(e) => InstanceState::Failing {
                errors: vec![e.to_string()],
            },
        };
        Ok(view)
    }

    /// A person enabled `instance` again (`oxplow.contribution.enable`): its failure
    /// count and backoff start over.
    pub(crate) async fn reset(&self, instance: &str) {
        if let Some(h) = self.health.lock().get_mut(instance) {
            h.consecutive_failures = 0;
        }
        if let Some(i) = self.get(instance).await {
            *i.not_before.lock() = None;
        }
    }

    /// One instance's view.
    pub async fn view(&self, instance: &str) -> Result<ProviderInstanceView, CommandError> {
        self.list()
            .await
            .into_iter()
            .find(|v| v.instance == instance)
            .ok_or_else(|| CommandError::Invalid {
                field: Some("/instance".into()),
                message: format!("no provider instance `{instance}`"),
            })
    }

    /// A start failed: set the state it says, counting a failure.
    /// `made_by` is the running instance whose (re)start it was; a start
    /// of one no longer running is no one's, and changes nothing — never
    /// the state, health or enablement of the instance now running under
    /// its name. `None`: an enable's first start, before the
    /// instance runs.
    pub(super) async fn start_failed(
        &self,
        instance: &str,
        made_by: Option<&Instance>,
        e: HostError,
    ) {
        let unstarted = match e {
            HostError::Unconfigured { problems, .. } => InstanceState::Unconfigured {
                problems: problems
                    .into_iter()
                    .map(|p| ConfigProblem {
                        path: p.path,
                        message: p.message,
                    })
                    .collect(),
            },
            // It isn't what its deployment declares: off until a person looks.
            HostError::DeclarationsChanged { .. } => {
                return self.disable(instance, made_by, e.to_string()).await;
            }
            HostError::Failed { .. } => return self.failed(instance, made_by, e.to_string()).await,
        };
        if let Some(made_by) = made_by {
            let Some(running) = self.take_if_current(made_by).await else {
                return;
            };
            self.tear_down(running).await;
        }
        self.set_state(instance, unstarted);
    }

    /// Remove `made_by` from the running instances if it is the one running
    /// under its name.
    async fn take_if_current(&self, made_by: &Instance) -> Option<Arc<Instance>> {
        let mut running = self.running.lock().await;
        if !is_running(&running, made_by) {
            return None;
        }
        self.halt_locked(&mut running, &made_by.name)
    }

    /// A start or call failed: count it ([`crate::contribution_health`]); the
    /// verdict either backs the next start off or stops the instance.
    /// `made_by` as for [`Self::start_failed`]: the count, the health and
    /// any stop are its while it runs — checked and written under the
    /// lock a stop takes, so a successor never inherits them.
    pub(super) async fn failed(&self, instance: &str, made_by: Option<&Instance>, error: String) {
        let mut running = self.running.lock().await;
        if made_by.is_some_and(|i| !is_running(&running, i)) {
            return;
        }
        let verdict = match self
            .contribution_health
            .failed(&contribution_key(instance), &error)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(instance, error = %e, "recording a provider failure failed");
                crate::contribution_health::Verdict::Backoff { failures: 1 }
            }
        };
        let failures = {
            let mut health = self.health.lock();
            let h = health
                .entry(instance.to_string())
                .or_insert_with(|| InstanceHealth::new(InstanceState::Checking));
            let mut errors = match &h.state {
                InstanceState::Failing { errors } => errors.clone(),
                _ => Vec::new(),
            };
            errors.push(error.clone());
            let excess = errors.len().saturating_sub(ERRORS_KEPT);
            errors.drain(..excess);
            h.state = InstanceState::Failing { errors };
            if let crate::contribution_health::Verdict::Backoff { failures } = verdict {
                h.consecutive_failures = u32::try_from(failures).unwrap_or(u32::MAX);
            }
            h.consecutive_failures
        };
        match verdict {
            crate::contribution_health::Verdict::Disabled { reason } => {
                let removed = self.halt_locked(&mut running, instance);
                drop(running);
                self.halted(instance, removed, reason).await;
            }
            crate::contribution_health::Verdict::Backoff { .. } => {
                if let Some(i) = running.get(instance) {
                    let wait = self
                        .deps
                        .backoff
                        .saturating_mul(1 << failures.saturating_sub(1).min(6))
                        .min(MAX_BACKOFF);
                    *i.not_before.lock() = Some(Instant::now() + wait);
                }
            }
        }
    }

    /// Stop `instance` and keep it off on this machine until a person
    /// enables it, for `reason` (`contribution.disabled@1`) — when `made_by` is
    /// given, only while it is the one running.
    pub(super) async fn disable(&self, instance: &str, made_by: Option<&Instance>, reason: String) {
        let mut running = self.running.lock().await;
        if made_by.is_some_and(|i| !is_running(&running, i)) {
            return;
        }
        if let Err(e) = self
            .contribution_health
            .disable(&contribution_key(instance), &reason)
            .await
        {
            tracing::error!(instance, error = %e, "recording the disable failed");
        }
        let removed = self.halt_locked(&mut running, instance);
        drop(running);
        self.halted(instance, removed, reason).await;
    }

    /// Take a disabled `instance` out of the running ones, under their
    /// lock: a start under way (its epoch) won't admit it either.
    fn halt_locked(
        &self,
        running: &mut BTreeMap<String, Arc<Instance>>,
        instance: &str,
    ) -> Option<Arc<Instance>> {
        *self
            .disables
            .lock()
            .entry(instance.to_string())
            .or_default() += 1;
        let current = running.get(instance)?.clone();
        current
            .stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        current
            .admitted
            .store(false, std::sync::atomic::Ordering::Release);
        Some(current)
    }

    /// End what [`Self::halt_locked`] took, and show why.
    async fn halted(&self, instance: &str, removed: Option<Arc<Instance>>, reason: String) {
        if let Some(running) = removed {
            self.tear_down(running).await;
        }
        self.set_state(instance, InstanceState::Disabled { reason });
    }

    /// Its service said to wait (`wait`, when it said how long) — while
    /// `made_by` is the running instance.
    pub(super) async fn note_rate_limit(&self, made_by: &Instance, wait: Option<Duration>) {
        let until = oxplow_domain::Timestamp::from_unix_ms(
            oxplow_domain::Timestamp::now().unix_ms()
                + wait.unwrap_or(RATE_LIMIT_WAIT_MAX).as_millis() as i64,
        );
        let running = self.running.lock().await;
        if !is_running(&running, made_by) {
            return;
        }
        if let Some(h) = self.health.lock().get_mut(&made_by.name) {
            h.rate_limited_until = Some(until.to_string());
        }
    }

    /// What a read in progress says it's doing; `None` when it ends —
    /// while `made_by` is the running instance.
    pub(super) async fn set_activity(&self, made_by: &Instance, activity: Option<String>) {
        let running = self.running.lock().await;
        if !is_running(&running, made_by) {
            return;
        }
        if let Some(h) = self.health.lock().get_mut(&made_by.name) {
            h.activity = activity;
        }
    }

    /// Whether its service asked it to wait past now.
    pub(super) fn is_rate_limited(&self, instance: &str) -> bool {
        let now = oxplow_domain::Timestamp::now().unix_ms();
        self.health
            .lock()
            .get(instance)
            .and_then(|h| h.rate_limited_until.as_deref())
            .and_then(|t| oxplow_domain::Timestamp::parse(t).ok())
            .is_some_and(|t| t.unix_ms() > now)
    }

    /// A call `instance` made failed: counted like any failure, while it
    /// is the running instance. A call cut short by its own stop
    /// isn't one.
    pub(super) async fn call_failed(&self, instance: &Instance, error: String) {
        self.failed(&instance.name, Some(instance), error).await;
    }

    /// A call `instance` made succeeded: its health says so, while it is
    /// the running instance — checked and written under the lock a stop
    /// takes, so a stop either sees this and replaces it, or has already
    /// removed the instance.
    pub(super) async fn call_succeeded(&self, made_by: &Instance, took: Duration) {
        let running = self.running.lock().await;
        if !is_running(&running, made_by) {
            return;
        }
        let instance = made_by.name.as_str();
        if let Err(e) = self
            .contribution_health
            .succeeded(&contribution_key(instance), Some(took))
            .await
        {
            tracing::warn!(instance, error = %e, "recording its health failed");
        }
        let ms = took.as_secs_f64() * 1000.0;
        let mut health = self.health.lock();
        let h = health
            .entry(instance.to_string())
            .or_insert_with(|| InstanceHealth::new(InstanceState::Ready));
        h.state = InstanceState::Ready;
        h.consecutive_failures = 0;
        h.last_ok_at = Some(now());
        h.rate_limited_until = None;
        h.mean_invoke_ms = Some(match h.mean_invoke_ms {
            None => ms,
            Some(mean) => mean + (ms - mean) / 10.0,
        });
    }
}

/// A typed request that is cancelled (`$/cancel`) and fails if no reply
/// comes within `limit`.
async fn call_within<P: Serialize, R: serde::de::DeserializeOwned>(
    peer: &oxplow_provider_protocol::Peer,
    method: &str,
    params: &P,
    limit: Duration,
) -> Result<R, ProtocolError> {
    let params =
        serde_json::to_value(params).map_err(|e| ProtocolError::InvalidParams(e.to_string()))?;
    let call = peer.start(method, params).await?;
    let id = call.id;
    match tokio::time::timeout(limit, call.reply()).await {
        Ok(reply) => serde_json::from_value(reply?)
            .map_err(|e| ProtocolError::Internal(format!("`{method}` result: {e}"))),
        Err(_) => {
            let _ = peer.cancel(id).await;
            Err(ProtocolError::Internal(format!(
                "`{method}` timed out after {}s",
                limit.as_secs_f32()
            )))
        }
    }
}

/// `ext`'s provider `spec` in its deployment, read off the async workers.
async fn deployment_of(
    deps: &HostDeps,
    ext: &Extension,
    spec: &ProviderSpec,
) -> Result<host::Deployment, HostError> {
    let project = deps.project_dir().to_path_buf();
    let (ext, spec) = (ext.clone(), spec.clone());
    let name = spec.approval_name(&ext.namespace);
    tokio::task::spawn_blocking(move || host::deployment(&project, &ext, &spec))
        .await
        .map_err(|e| HostError::Failed {
            name,
            message: format!("reading its deployment: {e}"),
        })?
}

/// Whether `instance` is the one running under its name: a stopped
/// instance's late results — and those of the one a restart replaced —
/// aren't the running one's.
fn is_running(running: &BTreeMap<String, Arc<Instance>>, instance: &Instance) -> bool {
    running
        .get(&instance.name)
        .is_some_and(|r| std::ptr::eq(Arc::as_ptr(r), instance) && !r.is_stopped())
}

fn now() -> String {
    serde_json::to_value(oxplow_domain::Timestamp::now())
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

impl crate::commands::ProviderRouter for ProviderRegistry {
    fn run(&self, call: crate::commands::ProviderCall) -> crate::commands::ExternalFuture {
        let me = self.me.clone();
        Box::pin(async move {
            let registry = me.upgrade().ok_or_else(|| CommandError::Unavailable {
                message: "providers aren't running".into(),
                retry_after_ms: None,
            })?;
            registry.run_op(call).await
        })
    }
}

/// The instance a URI is of: one of the URIs a capability's instances
/// own (`oxplow:oxplow/task?id=ENG-12&provider=issues`).
fn instance_of_ref(r: &str) -> Option<String> {
    oxplow_domain::capability::CAPABILITIES
        .iter()
        .filter_map(|c| c.provider?.resource)
        .find_map(|resource| instance_in(resource, r))
}

impl HostError {
    /// The config problems, when that's why it isn't running.
    pub fn problems(&self) -> &[oxplow_provider_protocol::model::Problem] {
        match self {
            HostError::Unconfigured { problems, .. } => problems,
            _ => &[],
        }
    }
}

/// What a provider is told of the run an `invoke` is part of.
fn invoke_context(run: &RunContext) -> oxplow_provider_protocol::model::InvokeContext {
    oxplow_provider_protocol::model::InvokeContext {
        run: run.run().to_string(),
        actor: run.actor().source(),
        cause: run.cause().map(|c| c.to_string()),
        anchors: serde_json::to_value(run.anchors()).unwrap_or_default(),
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;
    use crate::test_fixtures::services_with_thread;

    /// Instance maps obey the shared settings service's atomic precedence;
    /// local definitions keep project-scoped credentials.
    #[tokio::test]
    async fn instance_maps_resolve_atomically_across_settings_levels() {
        use oxplow_config::settings::Level;

        let fx = services_with_thread().await;
        let project = &fx.svc.layout.project_dir;
        let global = fx.svc.layout.paths.state_dir().join("global-config");
        let store = crate::settings::store(
            &oxplow_config::layout::Layout::in_checkout(project),
            &global,
            fx.svc.secrets.clone(),
            &[],
        )
        .unwrap();
        store
            .set(
                "oxplow.extensionInstances",
                json!({"tracker/global": {"enabled": false}}),
                Level::Global,
            )
            .unwrap();
        let providers = &fx.svc.providers;
        assert_eq!(
            providers.scoped_instances()["tracker/global"].0,
            Scope::Global
        );
        store
            .set(
                "oxplow.extensionInstances",
                json!({"tracker/project": {"enabled": false}}),
                Level::Project,
            )
            .unwrap();
        let instances = providers.scoped_instances();
        assert_eq!(instances.len(), 1);
        assert_eq!(instances["tracker/project"].0, Scope::Project);
        store
            .set(
                "oxplow.extensionInstances",
                json!({"tracker/local": {"enabled": false}}),
                Level::Local,
            )
            .unwrap();
        assert_eq!(providers.project_level(), Level::Local);
        let instances = providers.scoped_instances();
        assert_eq!(instances.len(), 1);
        assert_eq!(instances["tracker/local"].0, Scope::Project);
        store
            .unset("oxplow.extensionInstances", Level::Local)
            .unwrap();
        store
            .unset("oxplow.extensionInstances", Level::Project)
            .unwrap();
        assert_eq!(
            providers.scoped_instances()["tracker/global"].0,
            Scope::Global
        );
        assert!(!global.join("instances.yaml").exists());
    }
}
