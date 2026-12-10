//! One run of extension code, and what every host hands it
//! (`.context/extensions-permissions.md` "The run context"): who it runs as, which
//! contribution at which version and catalog generation, what caused it
//! and where it sits (anchors, subject), whether it may call out, its
//! budget and the flag that cancels it. A host builds one at the start of
//! a run with a named constructor; nested work gets a [`RunContext::child`],
//! which can narrow the budget but never change who runs or what was
//! granted. What the run doesn't have is `None`, never made up.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::commands::Actor;
use crate::contribution::ContributionId;
use crate::events::{Anchors, EventId};
use crate::scope::ScopeTrace;

/// A run's identity: a UUIDv7, so ids sort by when the run began.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RunId(pub String);

impl RunId {
    pub fn generate() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Asks a run to stop: a script's worker is killed at its next tick, a
/// provider call is cancelled, and nested work sharing the flag stops too.
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// A run's time limits. Past either, it is stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    /// The script's own time: what it spends outside waiting on its host
    /// (a command's `scope(…)`, a collector's `ai_*`).
    pub timeout: Duration,
    /// Wall-clock time, waiting included: what stops a per-row loop of
    /// model calls from running for hours.
    pub ceiling: Duration,
}

/// The default [`Budget::ceiling`]. A run past it keeps the model answers
/// it recorded (`ai_result`), so its next run gets further.
const CEILING: Duration = Duration::from_secs(600);

impl Default for Budget {
    fn default() -> Self {
        Budget {
            // A runaway catch, not a latency target: a real whole-workspace
            // report runs several seconds in the debug build the app ships
            // to developers, and nothing waits on a collector's run.
            timeout: Duration::from_secs(120),
            ceiling: CEILING,
        }
    }
}

impl Budget {
    /// A budget with a custom timeout (and a ceiling no lower than it).
    pub const fn with_timeout(timeout: Duration) -> Self {
        let ceiling = if timeout.as_nanos() > CEILING.as_nanos() {
            timeout
        } else {
            CEILING
        };
        Budget { timeout, ceiling }
    }

    /// This budget with a custom ceiling.
    pub fn with_ceiling(self, ceiling: Duration) -> Self {
        Budget { ceiling, ..self }
    }

    /// The tighter of the two, field by field.
    pub fn min(self, other: Budget) -> Budget {
        Budget {
            timeout: self.timeout.min(other.timeout),
            ceiling: self.ceiling.min(other.ceiling),
        }
    }
}

/// How a run may act.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Deterministic, no I/O but its scope reads: a command's composer, an
    /// effect's or policy's script, an upcast. It may be run again.
    Pure,
    /// Inside the run's database transaction: a command's `Tx` handler.
    Transactional,
    /// May call out — a program, a provider, a model — outside any
    /// transaction.
    External,
}

/// What a run used, as it went: the scopes it called, what its scripts
/// cost, the model calls it made. Nested work of the same contribution
/// adds to it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub scopes: std::collections::BTreeMap<String, u32>,
    /// Its scripts' CPU time, summed.
    pub cpu_ms: u64,
    /// The most any one of its scripts held live at once.
    pub peak_bytes: u64,
    pub ai_calls: u32,
    /// Wall time supplied by a fixture. Hosts measure their own elapsed time.
    pub observed_wall_time: Option<Duration>,
}

#[derive(Debug, Default)]
struct RunAccounting {
    usage: Usage,
    children: Vec<RunContext>,
    rolled_back: Option<(Outcome, Option<String>)>,
    /// Why oxplow itself couldn't do the run's work (its script worker
    /// didn't start): a failure that isn't the contribution's.
    oxplows_failure: Option<String>,
}

impl RunAccounting {
    fn totals(&self) -> Usage {
        let mut usage = self.usage.clone();
        for child in &self.children {
            let child = child.usage();
            usage.cpu_ms = usage.cpu_ms.saturating_add(child.cpu_ms);
            usage.peak_bytes = usage.peak_bytes.max(child.peak_bytes);
            usage.ai_calls = usage.ai_calls.saturating_add(child.ai_calls);
        }
        usage
    }
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Skipped,
    Failed,
    Denied,
    Cancelled,
    Invalid,
    Interrupted,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Skipped => "skipped",
            Outcome::Failed => "failed",
            Outcome::Denied => "denied",
            Outcome::Cancelled => "cancelled",
            Outcome::Invalid => "invalid",
            Outcome::Interrupted => "interrupted",
        }
    }
}

impl std::str::FromStr for Outcome {
    type Err = crate::DomainError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "ok" => Ok(Self::Ok),
            "skipped" => Ok(Self::Skipped),
            "failed" => Ok(Self::Failed),
            "denied" => Ok(Self::Denied),
            "cancelled" => Ok(Self::Cancelled),
            "invalid" => Ok(Self::Invalid),
            "interrupted" => Ok(Self::Interrupted),
            _ => Err(crate::DomainError::Invalid(format!(
                "unknown run outcome {value:?}"
            ))),
        }
    }
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Pure => "pure",
            Mode::Transactional => "transactional",
            Mode::External => "external",
        }
    }
}

/// What a run may do: what its contribution declares, the grant it runs
/// on when a person's approval is what lets it run, and where this
/// machine can hold it to that (`crate::grant`).
#[derive(Debug, Clone)]
pub struct Authority {
    pub declared: crate::grant::GrantRequest,
    pub grant: crate::grant::Grant,
    pub enforcement: crate::grant::Enforcement,
}

/// A host-owned live check, inherited by nested work without exposing it
/// to extension code. It rechecks consent/version at sensitive calls.
#[derive(Clone)]
pub struct AuthorityGuard(Arc<dyn Fn() -> Result<(), String> + Send + Sync>);

impl std::fmt::Debug for AuthorityGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthorityGuard")
    }
}

/// Opaque host-owned lifetime pin. Possessing this value grants no authority;
/// the host must validate its concrete type and owning boundary before use.
#[derive(Clone)]
struct HostGenerationPin(Arc<dyn Any + Send + Sync>);

impl std::fmt::Debug for HostGenerationPin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostGenerationPin")
    }
}

/// Which contribution a run belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContributionRef {
    /// Its id, named in its namespace.
    pub id: ContributionId,
    /// The extension that declares it: whose grants, credentials and
    /// deployment the run runs under.
    pub extension: String,
    /// The extension's declared `version`, when it has one.
    pub version: Option<String>,
    /// The extension catalog's generation the run was built against.
    pub generation: Option<String>,
    /// The hash of the deployment whose files the run executes (shipped or
    /// deployed); `None` for a source load (a check, a test). A redeploy is
    /// another deployment whatever its version says.
    #[serde(default)]
    pub deployment: Option<String>,
}

/// One run of extension (or core) code. Built by a named constructor;
/// cheap to clone (clones share the cancel flag and the trace).
#[derive(Debug, Clone)]
pub struct RunContext {
    run: RunId,
    parent: Option<RunId>,
    contribution: Option<ContributionRef>,
    /// The contribution whose script composed this run, when another
    /// contribution's command (a core command it composes) runs under it.
    composed_by: Option<ContributionRef>,
    actor: Actor,
    anchors: Anchors,
    subject: Vec<String>,
    cause: Option<EventId>,
    mode: Mode,
    budget: Budget,
    started: Instant,
    /// When it began, as a timestamp (the record's `started_at`).
    began: crate::time::Timestamp,
    cancel: Cancel,
    trace: Arc<ScopeTrace>,
    usage: Arc<std::sync::Mutex<RunAccounting>>,
    authority: Option<Arc<Authority>>,
    authority_guard: Option<AuthorityGuard>,
    host_generation: Option<HostGenerationPin>,
    decided: Arc<std::sync::Mutex<Vec<crate::grant::Decided>>>,
    /// An undo replaying an inverse the bus recorded: what its children
    /// write was authorized when the run it undoes was composed.
    replaying: bool,
    /// Accounting for a native command must preserve the actual composer.
    core_command: bool,
    /// Who asked, when a person's request started it: their device and the
    /// page load (`crate::client`). Its children inherit it; the command run
    /// record keeps the device.
    caller: Option<crate::client::Caller>,
    /// The secrets any run of its tree read.
    secrets: crate::secrets_read::SecretsRead,
}

impl RunContext {
    fn new(actor: Actor, contribution: Option<ContributionRef>, mode: Mode) -> Self {
        RunContext {
            run: RunId::generate(),
            parent: None,
            contribution,
            composed_by: None,
            replaying: false,
            core_command: false,
            anchors: actor.anchors(),
            actor,
            subject: Vec::new(),
            cause: None,
            mode,
            budget: Budget::default(),
            started: Instant::now(),
            began: crate::time::Timestamp::now(),
            cancel: Cancel::default(),
            trace: Arc::new(ScopeTrace::default()),
            usage: Arc::default(),
            authority: None,
            authority_guard: None,
            host_generation: None,
            decided: Arc::default(),
            caller: None,
            secrets: Default::default(),
        }
    }

    /// This run as asked by `caller`: a person's request from a device and
    /// page load. Its children keep it.
    pub fn with_caller(mut self, caller: Option<crate::client::Caller>) -> Self {
        self.caller = caller;
        self
    }

    /// Who asked, when a person's request started this run.
    pub fn caller(&self) -> Option<&crate::client::Caller> {
        self.caller.as_ref()
    }

    /// Core's own work, for `actor`: no extension behind it.
    pub fn core(actor: Actor, mode: Mode) -> Self {
        Self::new(actor, None, mode)
    }

    /// A contribution's run, for `actor`.
    pub fn contribution(contribution: ContributionRef, actor: Actor, mode: Mode) -> Self {
        Self::new(actor, Some(contribution), mode)
    }

    /// Fresh host job execution. Persisted scheduling context supplies
    /// attribution only: actor, cancellation, authority and budgets are new.
    /// No service is authorized until the dispatcher attaches live authority.
    pub fn job(
        contribution: ContributionRef,
        identity: &crate::job_run_context::JobExecutionIdentity,
        provenance: &crate::job_run_context::JobInvocationContext,
    ) -> Result<Self, crate::job_run_context::JobContextError> {
        provenance.validate()?;
        let actor = Actor::job(
            identity,
            provenance.anchors().thread_id,
            provenance.anchors().stream_id,
        );
        let mut run = Self::contribution(contribution, actor, Mode::External)
            .anchored(provenance.anchors().clone())
            .about(provenance.subject().to_vec())
            .authorized(Authority {
                declared: crate::grant::GrantRequest::default(),
                grant: crate::grant::Grant::none(),
                enforcement: crate::grant::Enforcement { hosts: false },
            });
        run.parent = Some(provenance.originating_run_id().clone());
        run.cause = provenance.cause().cloned();
        Ok(run)
    }

    /// Preserve the identity allocated at claim after authorizing the same
    /// job attempt again. All authority and accounting come from the fresh
    /// context.
    pub fn continue_job_attempt(
        mut self,
        claimed: &Self,
    ) -> Result<Self, crate::job_run_context::JobContextError> {
        if !matches!(&self.actor, Actor::Job { .. })
            || self.actor != claimed.actor
            || self.contribution != claimed.contribution
            || self.parent != claimed.parent
        {
            return Err(crate::job_run_context::JobContextError::Invalid);
        }
        self.run = claimed.run.clone();
        self.started = claimed.started;
        self.began = claimed.began;
        Ok(self)
    }

    /// Caused by `event` (its trigger).
    pub fn caused_by(mut self, event: EventId) -> Self {
        self.cause = Some(event);
        self
    }

    /// Where it sits: these anchors, the actor's filling what they lack.
    pub fn anchored(mut self, anchors: Anchors) -> Self {
        let own = self.actor.anchors();
        self.anchors = Anchors {
            stream_id: anchors.stream_id.or(own.stream_id),
            thread_id: anchors.thread_id.or(own.thread_id),
            agent_session_id: anchors.agent_session_id.or(own.agent_session_id),
            ..anchors
        };
        self
    }

    /// What it's about.
    pub fn about(mut self, subject: Vec<String>) -> Self {
        self.subject = subject;
        self
    }

    /// May do what `authority` says (its declaration, and its grant when
    /// it runs on one).
    pub fn authorized(mut self, authority: Authority) -> Self {
        self.authority = Some(Arc::new(authority));
        self
    }

    pub fn guarded(mut self, check: Arc<dyn Fn() -> Result<(), String> + Send + Sync>) -> Self {
        self.authority_guard = Some(match self.authority_guard.take() {
            None => AuthorityGuard(check),
            Some(previous) => AuthorityGuard(Arc::new(move || {
                (previous.0)()?;
                check()
            })),
        });
        self
    }

    /// Attach an opaque host-owned generation pin to this live run.
    ///
    /// The pin may keep a host reader alive while this context, a child, or
    /// spawned work retains it. It grants no authority; the host must
    /// downcast and validate the pin at its owning boundary. Fresh contexts,
    /// including jobs, do not inherit pins.
    pub fn with_host_generation<T: Any + Send + Sync>(mut self, pin: Arc<T>) -> Self {
        self.host_generation = Some(HostGenerationPin(pin));
        self
    }

    /// This run without the host generation pin it carried: work that must
    /// not hold a generation while it runs.
    pub fn without_host_generation(mut self) -> Self {
        self.host_generation = None;
        self
    }

    /// Read a host-owned generation pin of `T`. The caller must validate
    /// that the pin belongs to its own host boundary; this is not authority.
    pub fn host_generation<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.host_generation
            .as_ref()?
            .0
            .as_ref()
            .downcast_ref::<T>()
    }

    /// Whether nothing bounds it: core's own work, which has no authority
    /// because no extension's code is behind it. A contribution's run nobody
    /// authorized is the opposite: it may do nothing.
    fn unbounded(&self) -> bool {
        self.authority.is_none() && (self.contribution.is_none() || self.core_command)
    }

    /// A bounded SQL grant needs a policy at preparation, before any rows
    /// are evaluated. Bare `sql.read` explicitly grants the whole layer.
    pub fn has_dataset_bounds(&self) -> bool {
        match &self.authority {
            Some(a) => !a.declared.scopes.contains("sql.read"),
            None => !self.unbounded(),
        }
    }

    pub fn has_path_bounds(&self) -> bool {
        match &self.authority {
            Some(a) => !a.declared.scopes.contains("tree.read"),
            None => !self.unbounded(),
        }
    }

    /// Filtering a captured tree is not an attempted read of every
    /// excluded file. Record service use, without a denial per hidden path.
    pub fn permits_path(&self, path: &str) -> bool {
        crate::service::valid_path(path)
            && match &self.authority {
                Some(a) => matches!(
                    crate::grant::decide(
                        &crate::grant::Need::Path(path.into()),
                        &a.declared,
                        &a.grant,
                        a.enforcement
                    ),
                    crate::grant::Decision::Allowed
                ),
                None => self.unbounded(),
            }
    }

    pub fn check_authority(&self) -> Result<(), String> {
        if self.cancel.is_cancelled() {
            return Err("the run was cancelled".into());
        }
        if let Some(guard) = &self.authority_guard {
            if let Err(reason) = (guard.0)() {
                self.cancel.cancel();
                return Err(reason);
            }
        }
        Ok(())
    }

    /// Within `budget`.
    pub fn within(mut self, budget: Budget) -> Self {
        self.budget = budget;
        self
    }

    /// Execute a handler in its mode while keeping the enclosing run's identity.
    pub fn in_mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    /// This run, started by `parent`'s (a person's `oxplow.effect.retry`
    /// of an effect's reaction): linked to it as its parent and stopped
    /// with it, still run as its own actor.
    pub fn under(mut self, parent: &RunContext) -> Self {
        self.parent = Some(parent.run.clone());
        self.cancel = parent.cancel.clone();
        if let Some(guard) = &parent.authority_guard {
            self = self.guarded(guard.0.clone());
        }
        self
    }

    /// This run with its agent placed in `stream` (its transport carried
    /// the thread but not the stream): the same actor, its stream filled.
    pub fn placed_in(mut self, stream: crate::ids::StreamId) -> Self {
        self.actor = self.actor.in_stream(stream);
        self.anchors.stream_id = self.anchors.stream_id.or(Some(stream));
        self
    }

    /// Nested work of this run: a new run id whose parent is this one,
    /// the same actor, cancel flag and generation, `contribution` when it
    /// is another one's (an effect's reaction a person's retry started),
    /// and a budget no larger than what this run has left. Work of the
    /// same contribution adds to this run's usage; another's keeps its own.
    pub fn child(&self, contribution: Option<ContributionRef>, mode: Mode) -> Self {
        let left = self.budget.ceiling.saturating_sub(self.started.elapsed());
        let (usage, authority, decided) = match &contribution {
            None => (
                self.usage.clone(),
                self.authority.clone(),
                self.decided.clone(),
            ),
            Some(_) => (Arc::default(), None, Arc::default()),
        };
        RunContext {
            run: RunId::generate(),
            parent: Some(self.run.clone()),
            composed_by: match &contribution {
                Some(_) if self.core_command => self.composed_by.clone(),
                Some(_) => self.contribution.clone(),
                None => self.composed_by.clone(),
            },
            core_command: contribution.is_none() && self.core_command,
            contribution: contribution.or_else(|| self.contribution.clone()),
            actor: self.actor.clone(),
            anchors: self.anchors.clone(),
            subject: self.subject.clone(),
            cause: self.cause.clone(),
            mode,
            budget: self.budget.min(Budget {
                timeout: self.budget.timeout,
                ceiling: left,
            }),
            started: Instant::now(),
            began: crate::time::Timestamp::now(),
            cancel: self.cancel.clone(),
            trace: Arc::new(ScopeTrace::default()),
            usage,
            authority,
            authority_guard: self.authority_guard.clone(),
            host_generation: self.host_generation.clone(),
            decided,
            replaying: self.replaying,
            caller: self.caller.clone(),
            secrets: self.secrets.clone(),
        }
    }

    /// A command implemented in core owns a run while keeping the sender's authority.
    pub fn core_command_child(&self, contribution: ContributionRef, mode: Mode) -> Self {
        let mut child = self.child(Some(contribution), mode);
        child.authority = self.authority.clone();
        child.core_command = true;
        child
    }

    /// Count the child's use separately and include its cost in this run.
    pub fn track_child(&self, child: &Self) {
        if child.parent() == Some(self.run()) && !Arc::ptr_eq(&self.usage, &child.usage) {
            // The accounting record outlives command admission. Only the
            // context that executes the child may retain a catalog reader.
            self.accounting()
                .children
                .push(child.clone().without_host_generation());
        }
    }

    /// Child rows that may have landed before this parent was recorded.
    pub fn recorded_children(&self) -> Vec<RunId> {
        self.accounting()
            .children
            .iter()
            .map(|child| child.run.clone())
            .collect()
    }

    /// It read a secret setting, which is `value` now (`None`: not set).
    /// What it records leaves the value out.
    pub fn read_secret(&self, value: Option<&serde_json::Value>) {
        self.trace.count("config.secret");
        if let Some(value) = value {
            self.secrets.add(value);
        }
    }

    /// The secrets this run, the runs under it and those above it read.
    pub fn secrets_read(&self) -> &crate::secrets_read::SecretsRead {
        &self.secrets
    }

    pub fn used_private_config(&self) -> bool {
        self.trace.summary().contains_key("config.secret")
            || self
                .accounting()
                .children
                .iter()
                .any(Self::used_private_config)
    }

    /// The status to record if this child's transaction rolls back.
    pub fn observe_rollback_outcome(&self, outcome: Outcome, error: Option<String>) {
        self.accounting().rolled_back = Some((outcome, error));
    }

    /// Attempted descendants, with children before their parents so the
    /// store can link them as it records the enclosing runs.
    pub fn rollback_observations(&self) -> Vec<(RunContext, Outcome, Option<String>)> {
        let mut observed = Vec::new();
        self.collect_rollback_observations(&mut observed);
        observed
    }

    fn collect_rollback_observations(
        &self,
        observed: &mut Vec<(RunContext, Outcome, Option<String>)>,
    ) {
        for child in &self.accounting().children {
            child.collect_rollback_observations(observed);
            if let Some((outcome, error)) = &child.accounting().rolled_back {
                observed.push((child.clone(), *outcome, error.clone()));
            }
        }
    }

    /// This run replays an inverse the bus recorded (an undo): its
    /// children are trusted as the run they undo was.
    pub fn replaying_inverse(mut self) -> Self {
        self.replaying = true;
        self
    }

    /// Whether this run is an undo's replay of a recorded inverse.
    pub fn is_replaying_inverse(&self) -> bool {
        self.replaying
    }

    pub fn run(&self) -> &RunId {
        &self.run
    }

    pub fn parent(&self) -> Option<&RunId> {
        self.parent.as_ref()
    }

    pub fn contribution_ref(&self) -> Option<&ContributionRef> {
        self.contribution.as_ref()
    }

    /// The contribution whose script composed this run's command, for a
    /// command that acts for its composer (an extension writing its own file).
    /// `None` for a command run directly.
    pub fn composed_by(&self) -> Option<&ContributionRef> {
        self.composed_by.as_ref()
    }

    /// The extension it belongs to.
    pub fn extension(&self) -> Option<&str> {
        self.contribution.as_ref().map(|c| c.extension.as_str())
    }

    /// The namespace its contribution is named in: what its own names
    /// (an AI profile, a collector) are qualified with.
    pub fn namespace(&self) -> Option<&str> {
        self.contribution.as_ref().map(|c| c.id.namespace.as_str())
    }

    /// Whether a host attached an explicit declaration for this scope.
    /// Core's unrestricted context is not an extension service declaration.
    pub fn declares_scope(&self, scope: &str) -> bool {
        self.authority.as_ref().is_some_and(|authority| {
            authority
                .declared
                .scopes
                .iter()
                .any(|need| crate::service::need_scope(need) == scope)
        })
    }

    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    pub fn anchors(&self) -> &Anchors {
        &self.anchors
    }

    pub fn subject(&self) -> &[String] {
        &self.subject
    }

    pub fn cause(&self) -> Option<&EventId> {
        self.cause.as_ref()
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn budget(&self) -> Budget {
        self.budget
    }

    pub fn cancel(&self) -> &Cancel {
        &self.cancel
    }

    /// The scopes it called, counted (the command run record's `scopes`).
    pub fn trace(&self) -> &ScopeTrace {
        &self.trace
    }

    /// How long it has run.
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// When it began.
    pub fn began(&self) -> crate::time::Timestamp {
        self.began
    }

    /// It began at `at`, not now: a run recorded after the fact.
    pub fn began_at(mut self, at: crate::time::Timestamp) -> Self {
        self.began = at;
        self
    }

    /// Supply the observations of a run made by a fixture. These decisions
    /// describe past checks and do not grant authority.
    pub fn with_observed_result(
        mut self,
        usage: Usage,
        decisions: Vec<crate::grant::Decided>,
    ) -> Self {
        self.usage = Arc::new(std::sync::Mutex::new(RunAccounting {
            usage,
            ..RunAccounting::default()
        }));
        self.decided = Arc::new(std::sync::Mutex::new(decisions));
        self
    }

    /// It called scope `id`.
    pub fn used_scope(&self, id: &str) {
        *self
            .accounting()
            .usage
            .scopes
            .entry(id.to_string())
            .or_insert(0) += 1;
    }

    /// One of its scripts ran, costing `cpu_ms` and holding `peak_bytes`.
    pub fn used_cpu(&self, cpu_ms: u64, peak_bytes: u64) {
        let mut accounting = self.accounting();
        let usage = &mut accounting.usage;
        usage.cpu_ms += cpu_ms;
        usage.peak_bytes = usage.peak_bytes.max(peak_bytes);
    }

    /// oxplow itself couldn't do this run's work, for `reason` (its
    /// script worker didn't start). The run still fails, but its
    /// contribution's health doesn't count it. Marks the run's
    /// same-contribution work with it, not another contribution's.
    pub fn failed_in_oxplow(&self, reason: impl Into<String>) {
        self.accounting().oxplows_failure = Some(reason.into());
    }

    /// Why oxplow itself couldn't do this run's work, when it couldn't.
    pub fn oxplows_failure(&self) -> Option<String> {
        self.accounting().oxplows_failure.clone()
    }

    /// It called a model.
    pub fn used_ai(&self) {
        self.accounting().usage.ai_calls += 1;
    }

    /// Decide `need` against its authority and record it. Core's own work
    /// has none and is allowed what it does; a contribution's run that was
    /// never authorized is refused everything.
    pub fn decide(&self, need: crate::grant::Need) -> crate::grant::Decision {
        let decision = match self.check_authority() {
            Err(reason) => crate::grant::Decision::Denied(reason),
            Ok(()) => match &self.authority {
                Some(a) => crate::grant::decide(&need, &a.declared, &a.grant, a.enforcement),
                None if self.unbounded() => crate::grant::Decision::Allowed,
                None => crate::grant::Decision::Denied(format!(
                    "`{}` runs with no authority: nothing said what it may do",
                    self.contribution
                        .as_ref()
                        .map(|c| c.id.to_string())
                        .unwrap_or_default()
                )),
            },
        };
        if !self.unbounded() {
            self.decided
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(crate::grant::Decided {
                    need,
                    decision: decision.clone(),
                });
        }
        decision
    }

    /// Decide its use of service `scope` (`crate::service`): refused when
    /// this run's mode may not use it (a pure run asking a model), else
    /// decided by its authority — recorded either way.
    pub fn decide_service(&self, scope: &str) -> crate::grant::Decision {
        let need = crate::grant::Need::Scope(scope.to_string());
        if let Some(service) = crate::service::service(scope) {
            if !service.modes.contains(&self.mode) {
                let decision = crate::grant::Decision::Denied(format!(
                    "a {} run can't use `{scope}` ({}): only a run that may call out can",
                    self.mode.as_str(),
                    service.title.to_lowercase()
                ));
                self.decided.lock().unwrap_or_else(|e| e.into_inner()).push(
                    crate::grant::Decided {
                        need,
                        decision: decision.clone(),
                    },
                );
                return decision;
            }
        }
        self.decide(need)
    }

    /// What its authority decided, in order.
    pub fn decisions(&self) -> Vec<crate::grant::Decided> {
        self.decided
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Whether anything it did was denied.
    pub fn was_denied(&self) -> bool {
        self.decisions()
            .iter()
            .any(|d| matches!(d.decision, crate::grant::Decision::Denied(_)))
    }

    /// What it has used so far.
    pub fn usage(&self) -> Usage {
        self.accounting().totals()
    }

    fn accounting(&self) -> std::sync::MutexGuard<'_, RunAccounting> {
        self.usage.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What a record or a provider is told about it: everything but the
    /// handles, `null` where absent.
    pub fn describe(&self) -> RunDescription {
        RunDescription {
            run: self.run.clone(),
            parent: self.parent.clone(),
            contribution: self.contribution.as_ref().map(|c| c.id.to_string()),
            version: self.contribution.as_ref().and_then(|c| c.version.clone()),
            generation: self
                .contribution
                .as_ref()
                .and_then(|c| c.generation.clone()),
            actor: self.actor.clone(),
            anchors: self.anchors.clone(),
            subject: self.subject.clone(),
            cause: self.cause.clone(),
            mode: self.mode,
        }
    }
}

/// A run as data: what a usage record keeps and a provider is sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunDescription {
    pub run: RunId,
    pub parent: Option<RunId>,
    /// its ref (`<kind>:<extension>/<id>`, `command:<bus id>`).
    pub contribution: Option<String>,
    pub version: Option<String>,
    pub generation: Option<String>,
    pub actor: Actor,
    pub anchors: Anchors,
    pub subject: Vec<String>,
    pub cause: Option<EventId>,
    pub mode: Mode,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contribution::ContributionKind;
    use crate::ids::ThreadId;

    fn effect(generation: &str) -> ContributionRef {
        ContributionRef {
            id: ContributionId::new("acme_tools", ContributionKind::Effect, "note"),
            extension: "acme-tools".into(),
            version: Some("1.2.0".into()),
            generation: Some(generation.into()),
            deployment: None,
        }
    }

    /// A person's run knows the device and page load that asked, and so does
    /// all of its work.
    #[test]
    fn a_run_carries_who_asked_to_its_children() {
        let caller = crate::client::Caller {
            device: crate::client::DeviceId::generate(),
            connection: crate::client::ConnectionId::generate(),
        };
        let run = RunContext::core(Actor::Human, Mode::External).with_caller(Some(caller.clone()));
        assert_eq!(run.caller(), Some(&caller));
        assert_eq!(
            run.child(Some(effect("g1")), Mode::External).caller(),
            Some(&caller)
        );
        assert_eq!(
            RunContext::core(Actor::Human, Mode::External).caller(),
            None
        );
    }

    /// A child is the same run's work: same actor, same cancel flag, a
    /// parent link, and no more budget than the parent has left.
    #[test]
    fn a_child_shares_cancel_and_cant_widen() {
        let parent = RunContext::contribution(effect("g1"), Actor::Human, Mode::External).within(
            Budget::with_timeout(Duration::from_secs(5)).with_ceiling(Duration::from_secs(5)),
        );
        let child = parent.child(None, Mode::Pure);
        assert_eq!(child.parent(), Some(parent.run()));
        assert_ne!(child.run(), parent.run());
        assert_eq!(child.actor(), &Actor::Human);
        assert!(child.budget().ceiling <= Duration::from_secs(5));
        // The extension that declares it, not the namespace it is named in.
        assert_eq!(child.extension(), Some("acme-tools"));
        parent.cancel().cancel();
        assert!(child.cancel().is_cancelled());
        assert!(child.check_authority().is_err());
    }

    /// A failure of oxplow's own (its script worker couldn't start) marks
    /// the run and its same-contribution work, not another contribution's.
    #[test]
    fn oxplows_own_failure_marks_the_contributions_run() {
        let run = RunContext::contribution(effect("g1"), Actor::System, Mode::External);
        let composing = run.child(None, Mode::Pure);
        let other = run.child(Some(effect("g2")), Mode::External);
        assert_eq!(run.oxplows_failure(), None);
        composing.failed_in_oxplow("no worker");
        assert_eq!(run.oxplows_failure().as_deref(), Some("no worker"));
        assert_eq!(other.oxplows_failure(), None);
    }

    /// Same-contribution nested work adds to the run's usage; another
    /// contribution's keeps its own.
    #[test]
    fn usage_follows_the_contribution() {
        let run = RunContext::contribution(effect("g1"), Actor::System, Mode::External);
        run.child(None, Mode::Pure).used_scope("sql.read");
        run.used_cpu(5, 100);
        run.child(None, Mode::Pure).used_cpu(3, 50);
        let other = run.child(Some(effect("g1")), Mode::External);
        other.used_ai();
        let u = run.usage();
        assert_eq!(u.scopes.get("sql.read"), Some(&1));
        assert_eq!((u.cpu_ms, u.peak_bytes, u.ai_calls), (8, 100, 0));
        assert_eq!(other.usage().ai_calls, 1);
    }

    /// A pure run may not ask a model, whatever it declares; it may read.
    #[test]
    fn a_pure_run_may_not_use_a_service_that_calls_out() {
        let declared = crate::grant::GrantRequest {
            scopes: ["ai.compute".to_string(), "tree.read".to_string()].into(),
            ..Default::default()
        };
        let authority = |mode| {
            RunContext::contribution(effect("g1"), Actor::System, mode).authorized(Authority {
                declared: declared.clone(),
                grant: crate::grant::Grant::from_permissions(
                    "g",
                    &crate::permissions::Permissions {
                        ai: true,
                        files: Some(crate::permissions::FilesAccess::Read),
                        ..Default::default()
                    },
                ),
                enforcement: crate::grant::Enforcement { hosts: true },
            })
        };
        let pure = authority(Mode::Pure);
        assert!(matches!(
            pure.decide_service("ai.compute"),
            crate::grant::Decision::Denied(why) if why.contains("a pure run can't use `ai.compute`")
        ));
        assert_eq!(
            pure.decide_service("tree.read"),
            crate::grant::Decision::Allowed
        );
        assert_eq!(pure.decisions().len(), 2, "both recorded");
        assert_eq!(
            authority(Mode::External).decide_service("ai.compute"),
            crate::grant::Decision::Allowed
        );
    }

    /// The description has every field, `null` where the run has none, and
    /// anchors filled from the actor where the event gave none.
    #[test]
    fn a_description_fills_nothing_it_wasnt_given() {
        let agent = Actor::Agent {
            session_id: None,
            thread_id: Some(ThreadId::new(3)),
            stream_id: None,
        };
        let ctx = RunContext::core(agent, Mode::External).anchored(Anchors {
            turn_id: Some(7),
            ..Anchors::default()
        });
        let json = serde_json::to_value(ctx.describe()).unwrap();
        for absent in ["parent", "contribution", "version", "generation", "cause"] {
            assert_eq!(json[absent], serde_json::Value::Null, "{absent}");
        }
        assert_eq!(json["anchors"]["thread_id"], "thr3");
        assert_eq!(json["anchors"]["turn_id"], 7);
        assert_eq!(json["mode"], "external");
    }

    /// Only core's own work goes without an authority: a contribution's run
    /// nobody authorized, and another contribution's nested one, may do
    /// nothing, whatever its parent may.
    #[test]
    fn a_contributions_run_without_authority_may_do_nothing() {
        use crate::grant::{Decision, Need};
        let refused = |run: &RunContext| {
            assert!(matches!(
                run.decide(Need::Scope("sql.read".into())),
                Decision::Denied(_)
            ));
            assert!(run.was_denied());
            assert!(run.has_dataset_bounds() && run.has_path_bounds());
            assert!(!run.permits_path("src/a.rs"));
        };
        let core = RunContext::core(Actor::System, Mode::External);
        refused(&RunContext::contribution(
            effect("g1"),
            Actor::System,
            Mode::External,
        ));
        refused(&core.child(Some(effect("g1")), Mode::External));
        for run in [
            core.child(None, Mode::External),
            core.core_command_child(effect("g1"), Mode::External),
            core,
        ] {
            assert_eq!(
                run.decide(Need::Scope("sql.read".into())),
                Decision::Allowed
            );
            assert!(!run.has_dataset_bounds() && !run.has_path_bounds());
            assert!(run.permits_path("src/a.rs"));
        }
    }
}
