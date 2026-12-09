//! The window as a command host (`.context/commands.md` "Where a command
//! runs"): a command backed by a scope the window hosts
//! (`Host::Window`: `tabs.write`, …) runs in the window — and one the
//! app shell hosts (`Host::Shell`: `projects.write`), which the window
//! reaches. The window's own
//! runs never come here; a run on the daemon — an agent's, a script's —
//! reaches the window through [`ClientHost::call`]: an
//! `OxplowEvent::ClientCall` to the project's one window, answered with
//! `answer_client_call`, which the command waits for.
//!
//! An agent's call acts in its own thread's tabs (never another thread's
//! or stream's); a person's in the thread the window shows. A call goes to
//! one window that hosts it — the window of the device its run was asked
//! from, else the one the person used last, else the last registered — and
//! only that window answers. The command a window runs to answer it runs as
//! the call's actor, with that device ([`ClientHost::run_for`]). With no window open, one that closed (`unregister`) or one
//! that doesn't answer in time (then forgotten, and its socket closed so a live page registers again),
//! the run is refused. What the window runs on the daemon to answer a call
//! (Save's `oxplow.file.save`) runs as the call's actor ([`ClientHost::caller`]).

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use oxplow_db::tab_queue_store::TabQueueStore;
use oxplow_domain::{Actor, CommandError, DeviceId};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::commands::ops::Op;
use crate::commands::util::{schema, ServicesSlot};
use crate::commands::{Handler, HandlerOutput, Invocation};
use crate::events::{EventBus, OxplowEvent};

/// Where an agent's call to a named device went.
#[derive(Debug, Clone, PartialEq)]
pub enum Sent {
    /// The device's window did it, and answered.
    Answered(Value),
    /// The device is away: the tab waits for it.
    Queued(DeviceId),
}

impl Sent {
    /// What a tool answers: the window's answer, or that the tab waits.
    pub fn into_json(self) -> Value {
        match self {
            Sent::Answered(v) => v,
            Sent::Queued(device) => serde_json::json!({ "queued": true, "device": device }),
        }
    }
}

/// What an agent's `client` names now.
enum Target {
    /// A connected device, and its page load.
    Window(DeviceId, oxplow_domain::ConnectionId),
    Away(DeviceId),
}

/// The thread and page of a call that can wait for a device: an agent on a
/// thread opening a page (`uri`). A stream or a thread is where a window
/// goes, not a tab, so it can't wait.
fn queueable(
    run: &oxplow_domain::run::RunContext,
    scope: &str,
    input: &Value,
) -> Result<(oxplow_domain::ThreadId, String), CommandError> {
    let invalid = |field: &str, message: String| CommandError::Invalid {
        field: Some(field.into()),
        message,
    };
    let Actor::Agent {
        thread_id: Some(thread),
        ..
    } = run.actor()
    else {
        return Err(invalid(
            "/client",
            "a tab waits in a thread: only an agent on one leaves it for a device that is away"
                .into(),
        ));
    };
    let uri = input
        .get("uri")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("/uri", "a tab that waits needs the `uri` to open".into()))?;
    let resource = oxplow_domain::uri::build::resource_of(uri);
    if matches!(
        resource.as_deref(),
        Some(oxplow_domain::uri::resources::STREAM | oxplow_domain::uri::resources::THREAD)
    ) {
        return Err(invalid(
            "/uri",
            format!("`{uri}` is a place to go, not a tab: it can't wait for a device that is away (`{scope}`)"),
        ));
    }
    Ok((*thread, uri.to_string()))
}

/// How long a call waits for the window's answer.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a call that waits on a person (a folder picker) waits for the
/// window: the person may look for a while. A window that is gone ends the
/// wait sooner (its socket closing drops its calls).
pub const PERSON_TIMEOUT: Duration = Duration::from_secs(600);

/// Whether the window answers `scope`'s `op` only after a person did: the
/// folder pickers of `projects.write` (an `open` with no path, `create`).
fn waits_on_person(scope: &str, op: &str, input: &Value) -> bool {
    scope == "projects.write"
        && (op == "create" || (op == "open" && !input.get("path").is_some_and(Value::is_string)))
}

type Answer = tokio::sync::oneshot::Sender<Result<Value, String>>;

/// An open window: its id (the window's id for one page load, the one its
/// event socket and tab reports carry) and the scopes it hosts.
struct Window {
    client: String,
    hosted: BTreeSet<String>,
}

/// A call waiting for its window: who ran it (and the device they asked
/// from), and where the answer goes.
struct Pending {
    client: String,
    actor: Actor,
    caller: Option<oxplow_domain::Caller>,
    answer: Answer,
}

/// The daemon's line to its window.
/// How many expired calls are remembered: enough for any window's backlog.
const EXPIRED_KEPT: usize = 256;

struct Expired {
    client: String,
    call: String,
    at: std::time::Instant,
}

/// An answer that came after its call's wait ran out.
#[derive(Debug)]
pub struct Late {
    /// `<scope> <op>`.
    pub call: String,
    /// How long after the wait ran out.
    pub by: Duration,
}

pub struct ClientHost {
    events: EventBus,
    /// The open windows, the most recently registered last: a call goes
    /// to the last one that hosts its scope.
    windows: parking_lot::Mutex<Vec<Window>>,
    pending: parking_lot::Mutex<HashMap<String, Pending>>,
    /// The calls whose wait ran out, by id: an answer that comes for one
    /// was late, not lost (`late`). The newest `EXPIRED_KEPT`.
    expired: parking_lot::Mutex<HashMap<String, Expired>>,
    timeout: Duration,
    /// The wait for a call that waits on a person (a folder picker).
    person_timeout: Duration,
    /// Which device the person used last: where a call no device asked for
    /// goes.
    devices: Arc<crate::client_reports::devices::ClientDevices>,
}

impl ClientHost {
    pub fn new(
        events: EventBus,
        devices: Arc<crate::client_reports::devices::ClientDevices>,
    ) -> Self {
        Self::with_timeout(events, devices, ANSWER_TIMEOUT)
    }

    pub fn with_timeout(
        events: EventBus,
        devices: Arc<crate::client_reports::devices::ClientDevices>,
        timeout: Duration,
    ) -> Self {
        Self {
            events,
            windows: parking_lot::Mutex::default(),
            pending: parking_lot::Mutex::default(),
            expired: parking_lot::Mutex::default(),
            timeout,
            person_timeout: PERSON_TIMEOUT,
            devices,
        }
    }

    /// The wait for a call that waits on a person (tests).
    pub fn with_person_timeout(mut self, wait: Duration) -> Self {
        self.person_timeout = wait;
        self
    }

    /// Window `client` is open and hosts `scopes` (it says so when
    /// it starts, and again when it reconnects). It takes the calls from
    /// now on.
    pub fn register(&self, client: &str, scopes: Vec<String>) {
        let mut windows = self.windows.lock();
        windows.retain(|w| w.client != client);
        windows.push(Window {
            client: client.into(),
            hosted: scopes.into_iter().collect(),
        });
    }

    /// Window `client` closed: it takes no more calls, and the ones it
    /// hadn't answered are refused now rather than when they time out.
    /// Whether window `client` hosts the daemon's calls now.
    pub fn hosts(&self, client: &str) -> bool {
        self.windows.lock().iter().any(|w| w.client == client)
    }

    pub fn unregister(&self, client: &str) {
        self.windows.lock().retain(|w| w.client != client);
        // Dropping a waiting call's sender answers it "closed".
        self.pending.lock().retain(|_, p| p.client != client);
    }

    /// Window `client` answers call `id`: its result, or why it couldn't.
    /// `false` when no call of that window's is waiting under `id` (it
    /// timed out, or went to another window).
    pub fn answer(&self, client: &str, id: &str, answer: Result<Value, String>) -> bool {
        let mut pending = self.pending.lock();
        if pending.get(id).is_none_or(|p| p.client != client) {
            drop(pending);
            if let Some(late) = self.late(client, id) {
                tracing::warn!(
                    %client, call = %late.call, late_ms = late.by.as_millis() as u64,
                    "a window answered after the daemon stopped waiting"
                );
            }
            return false;
        }
        let waiting = pending.remove(id).expect("checked above");
        waiting.answer.send(answer).is_ok()
    }

    /// Call `id` to window `client` whose wait ran out, and how long ago:
    /// once, when its answer comes.
    pub fn late(&self, client: &str, id: &str) -> Option<Late> {
        let mut expired = self.expired.lock();
        if expired.get(id).is_none_or(|e| e.client != client) {
            return None;
        }
        let e = expired.remove(id).expect("checked above");
        Some(Late {
            call: e.call,
            by: e.at.elapsed(),
        })
    }

    /// Who ran call `id`, while it waits for window `client`'s answer: a
    /// command the window runs to answer it runs as them
    /// (`run_command_for_call`), never as the person at the window.
    pub fn caller(&self, client: &str, id: &str) -> Result<Actor, CommandError> {
        match self.pending.lock().get(id) {
            Some(p) if p.client == client => Ok(p.actor.clone()),
            _ => Err(CommandError::Invalid {
                field: Some("/call".into()),
                message: format!("no call `{id}` is waiting for this window"),
            }),
        }
    }

    /// The run a window runs a waiting call's command in: the call's actor,
    /// and the device its run was asked from.
    pub fn run_for(
        &self,
        client: &str,
        id: &str,
    ) -> Result<oxplow_domain::run::RunContext, CommandError> {
        match self.pending.lock().get(id) {
            Some(p) if p.client == client => Ok(oxplow_domain::run::RunContext::core(
                p.actor.clone(),
                oxplow_domain::run::Mode::External,
            )
            .with_caller(p.caller.clone())),
            _ => Err(CommandError::Invalid {
                field: Some("/call".into()),
                message: format!("no call `{id}` is waiting for this window"),
            }),
        }
    }

    /// Have a window do `scope`'s `op` with `input` for `run`'s actor: the
    /// window of the device the run was asked from (refused when it has none
    /// that hosts it), else, for a run with no device, the one the person
    /// used last, else the last registered that hosts it.
    pub async fn call(
        &self,
        run: &oxplow_domain::run::RunContext,
        scope: &str,
        op: &str,
        input: Value,
    ) -> Result<Value, CommandError> {
        self.call_on(run, None, scope, op, input).await
    }

    /// [`ClientHost::call`] to the window of page load `target` when one is
    /// named: refused when that window is not open or does not host `scope`.
    pub async fn call_on(
        &self,
        run: &oxplow_domain::run::RunContext,
        target: Option<&oxplow_domain::ConnectionId>,
        scope: &str,
        op: &str,
        input: Value,
    ) -> Result<Value, CommandError> {
        let actor = run.actor();
        if scope == "terminal_process.write" && !matches!(actor, Actor::Human) {
            return Err(CommandError::Denied {
                reason: "only a person can restart a terminal".into(),
            });
        }
        let refused = |message: String| CommandError::Unavailable {
            message,
            retry_after_ms: None,
        };
        let client = {
            let windows = self.windows.lock();
            if windows.is_empty() {
                return Err(refused("no window is open".into()));
            }
            let hosting: Vec<&Window> = windows
                .iter()
                .filter(|w| w.hosted.contains(scope))
                .collect();
            let at = |connection: &oxplow_domain::ConnectionId| {
                hosting
                    .iter()
                    .find(|w| w.client == connection.as_str())
                    .map(|w| w.client.clone())
            };
            if let Some(target) = target {
                match at(target) {
                    Some(client) => client,
                    None if windows.iter().any(|w| w.client == target.as_str()) => {
                        return Err(refused(format!(
                            "that device's window doesn't host `{scope}`"
                        )))
                    }
                    None => return Err(refused("that device's window isn't open".into())),
                }
            } else {
                match run.caller() {
                    // A person's run acts on their own device: its page load
                    // (or the newer one of the same device), never another
                    // device's window.
                    Some(c) => match at(&c.connection).or_else(|| {
                        self.devices
                            .connection_of(&c.device)
                            .and_then(|current| at(&current))
                    }) {
                        Some(client) => client,
                        None => {
                            return Err(refused(format!(
                                "your window doesn't host `{scope}` (it may still be loading)"
                            )))
                        }
                    },
                    None => {
                        let used = || self.devices.last_used().and_then(|(_, c)| at(&c));
                        match used().or_else(|| hosting.last().map(|w| w.client.clone())) {
                            Some(client) => client,
                            None => {
                                return Err(refused(format!("the window doesn't host `{scope}`")))
                            }
                        }
                    }
                }
            }
        };
        let thread_id = match actor.agent_thread() {
            // An agent acts in its own thread; one without a thread has no
            // tabs to act in.
            Some(None) => {
                return Err(CommandError::Invalid {
                    field: None,
                    message: format!("`{scope}` acts in a thread's tabs; this agent has none"),
                })
            }
            Some(thread) => thread,
            None => None,
        };
        let wait = if waits_on_person(scope, op, &input) {
            self.person_timeout
        } else {
            self.timeout
        };
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.lock().insert(
            id.clone(),
            Pending {
                client: client.clone(),
                actor: actor.clone(),
                caller: run.caller().cloned(),
                answer: tx,
            },
        );
        self.events.emit(OxplowEvent::ClientCall {
            id: id.clone(),
            client: client.clone(),
            thread_id,
            actor: actor.source(),
            scope: scope.into(),
            op: op.into(),
            input: oxplow_domain::Json(input),
        });
        let answered = tokio::time::timeout(wait, rx).await;
        self.pending.lock().remove(&id);
        match answered {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(message))) => Err(CommandError::Failed { message }),
            Ok(Err(_)) => Err(refused("the window closed before it answered".into())),
            Err(_) => {
                tracing::warn!(%client, call = %format!("{scope} {op}"), wait_s = wait.as_secs(), "a window didn't answer in time");
                {
                    let mut expired = self.expired.lock();
                    if expired.len() >= EXPIRED_KEPT {
                        expired.clear();
                    }
                    expired.insert(
                        id.clone(),
                        Expired {
                            client: client.clone(),
                            call: format!("{scope} {op}"),
                            at: std::time::Instant::now(),
                        },
                    );
                }
                // A window that doesn't answer is taken as gone until it
                // registers again, so the next call is refused at once
                // instead of waiting out the timeout too. Its socket is
                // closed: a live page reconnects and registers again, and a
                // frozen one is then away, not a host that never answers.
                self.windows.lock().retain(|w| w.client != client);
                self.devices.close(&client);
                Err(refused("the window didn't answer".into()))
            }
        }
    }

    /// The device an agent's `client` names: a device id (`dev-…`), or the
    /// name of a connected device. A name two devices share is refused.
    fn resolve(&self, client: &str) -> Result<Target, CommandError> {
        let invalid = |message: String| CommandError::Invalid {
            field: Some("/client".into()),
            message,
        };
        let connected = |device: DeviceId| match self.devices.connection_of(&device) {
            Some(connection) => Target::Window(device, connection),
            None => Target::Away(device),
        };
        if client.starts_with("dev-") {
            let id = DeviceId::parse(client)
                .map_err(|_| invalid(format!("`{client}` isn't a device id")))?;
            return Ok(connected(id));
        }
        let named: Vec<_> = self
            .devices
            .list()
            .into_iter()
            .filter(|d| d.name == client)
            .collect();
        match named.as_slice() {
            [one] => Ok(connected(one.id.clone())),
            [] => Err(invalid(format!(
                "no connected device is named `{client}`: give its id (`dev-…`) or the name `oxplow_list_tabs` shows"
            ))),
            many => Err(invalid(format!(
                "{} connected devices are named `{client}`: give one's id ({})",
                many.len(),
                many.iter()
                    .map(|d| d.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    /// An agent's call to the device `client` names (none: [`ClientHost::call`]).
    /// A connected device's window does it. A device named by id that is not
    /// connected gets the tab when it next connects (`queue`), for a call
    /// that opens a page (`uri` in its input).
    pub async fn call_for(
        &self,
        queue: &TabQueueStore,
        run: &oxplow_domain::run::RunContext,
        client: Option<&str>,
        scope: &str,
        op: &str,
        input: Value,
    ) -> Result<Sent, CommandError> {
        let Some(client) = client else {
            return Ok(Sent::Answered(self.call(run, scope, op, input).await?));
        };
        match self.resolve(client)? {
            Target::Window(device, connection) => {
                // A connected device whose window does not host yet (it is
                // loading, or was closed after a missed answer) is away for
                // a tab that can wait: it takes its queue once it hosts.
                if !self.hosts_scope(connection.as_str(), scope) {
                    if let Ok((thread, uri)) = queueable(run, scope, &input) {
                        return self.queue_for(queue, &device, &thread, &uri).await;
                    }
                }
                Ok(Sent::Answered(
                    self.call_on(run, Some(&connection), scope, op, input)
                        .await?,
                ))
            }
            Target::Away(device) => {
                let (thread, uri) = queueable(run, scope, &input)?;
                self.queue_for(queue, &device, &thread, &uri).await
            }
        }
    }

    /// Whether window `client` is open and hosts `scope`.
    fn hosts_scope(&self, client: &str, scope: &str) -> bool {
        self.windows
            .lock()
            .iter()
            .any(|w| w.client == client && w.hosted.contains(scope))
    }

    /// Leave `uri` for `device`, which this project knows; when the device is
    /// connected after all (it came in since the call began), its window is
    /// told to take its queue.
    async fn queue_for(
        &self,
        queue: &TabQueueStore,
        device: &DeviceId,
        thread: &oxplow_domain::ThreadId,
        uri: &str,
    ) -> Result<Sent, CommandError> {
        let unknown = self.devices.get(device).is_none()
            && !queue
                .knows(device)
                .await
                .map_err(crate::commands::util::failed)?;
        if unknown {
            return Err(CommandError::Invalid {
                field: Some("/client".into()),
                message: format!(
                    "no device `{device}` is known to this project: give the id `oxplow_list_tabs` shows"
                ),
            });
        }
        queue
            .queue(device, thread, uri)
            .await
            .map_err(crate::commands::util::failed)?;
        // It may have connected and taken its (empty) queue just before.
        if let Some(connection) = self.devices.connection_of(device) {
            self.events.emit(OxplowEvent::TabsQueued {
                client: connection.to_string(),
            });
        }
        Ok(Sent::Queued(device.clone()))
    }

    /// `scope`'s operation `op` on the daemon: its runs go to the
    /// window.
    pub fn op(
        host: &Arc<ClientHost>,
        scope: &'static str,
        op: &'static str,
        input_schema: Value,
    ) -> Op {
        let host = host.clone();
        Op::new(
            scope,
            op,
            input_schema,
            false,
            Handler::External(Arc::new(move |invocation: Invocation, input: Value| {
                let host = host.clone();
                Box::pin(async move {
                    let result = host.call(&invocation.run, scope, op, input).await?;
                    Ok(HandlerOutput {
                        result,
                        ..HandlerOutput::default()
                    })
                })
            })),
        )
    }

    /// [`ClientHost::op`] whose input may name a `client` (a device id or a
    /// connected device's name): the window of that device does it, and a
    /// device that is away gets the tab when it connects.
    pub fn op_to_client(
        host: &Arc<ClientHost>,
        services: ServicesSlot,
        scope: &'static str,
        op: &'static str,
        input_schema: Value,
    ) -> Op {
        let host = host.clone();
        Op::new(
            scope,
            op,
            input_schema,
            false,
            Handler::External(Arc::new(move |invocation: Invocation, mut input: Value| {
                let host = host.clone();
                let services = services.clone();
                Box::pin(async move {
                    // The window gets the input without the device it is for.
                    let client = input
                        .as_object_mut()
                        .and_then(|o| o.remove("client"))
                        .and_then(|c| c.as_str().map(str::to_string));
                    let svc = services.get()?;
                    let sent = host
                        .call_for(
                            &svc.tab_queue_store,
                            &invocation.run,
                            client.as_deref(),
                            scope,
                            op,
                            input,
                        )
                        .await?;
                    Ok(HandlerOutput {
                        result: sent.into_json(),
                        ..HandlerOutput::default()
                    })
                })
            })),
        )
    }

    /// [`ClientHost::op`] that only a person (or a page or script acting
    /// for one) runs: it reaches past the window, into the person's own
    /// browser or clipboard, which an agent never does for them.
    pub fn person_op(
        host: &Arc<ClientHost>,
        scope: &'static str,
        op: &'static str,
        input_schema: Value,
    ) -> Op {
        let host = host.clone();
        Op::new(
            scope,
            op,
            input_schema,
            false,
            Handler::External(Arc::new(move |invocation: Invocation, input: Value| {
                let host = host.clone();
                Box::pin(async move {
                    if matches!(invocation.actor(), Actor::Agent { .. }) {
                        return Err(CommandError::Denied {
                            reason: format!(
                                "`{scope}` `{op}` reaches the person's own browser or clipboard: a person's, not an agent's"
                            ),
                        });
                    }
                    let result = host.call(&invocation.run, scope, op, input).await?;
                    Ok(HandlerOutput {
                        result,
                        ..HandlerOutput::default()
                    })
                })
            })),
        )
    }
}

/// `window.show` `open_url`'s input: an http(s) URL, opened in the
/// person's own browser.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenUrlInput {
    /// `https://…` or `http://…`.
    pub url: String,
}

/// `window.show` `copy_text`'s input: the text put on the person's
/// clipboard.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CopyTextInput {
    pub text: String,
}

/// `tabs.write`'s operations' input: the tab (its id, `oxplow:oxplow/file?path=src/a.rs`,
/// `oxplow:oxplow/page?page=git-dashboard`).
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TabInput {
    /// The tab's id: a page's ref (`oxplow:oxplow/file?path=src/a.rs`, `oxplow:oxplow/task?id=tsk3&provider=oxtask`,
    /// `oxplow:oxplow/page?page=git-dashboard`).
    pub uri: String,
}

/// `editor.write` `save`'s input: the file (its tab id, `oxplow:oxplow/file?path=src/a.rs`);
/// none saves the one the thread shows.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveInput {
    #[serde(default)]
    pub uri: Option<String>,
}

/// `agent_input.write` `draft`'s input: the text to put in the agent's
/// input, unsent.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DraftInput {
    pub text: String,
}

/// `projects.write` `open`'s input: the folder (none asks the person to
/// pick one), and whether it opens in a new window.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenProjectInput {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub new_window: bool,
}

/// `window.show` `navigate`'s input: the URI to take the person to, as a
/// browser follows a link (in the shown tab, Back returning), and the
/// stream to show it in (none: the URI's own, else the one shown).
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NavigateInput {
    /// What to show: a page's URI (`oxplow:oxplow/file?path=src/a.rs#lines=12`,
    /// `oxplow:oxplow/task?id=tsk3&provider=oxtask`,
    /// `oxplow:oxplow/knowledge?id=…&store=…`, `oxplow:oxplow/page?page=<route>`), a stream's or a
    /// thread's URI to select it, or a web URL (`https://…`), which opens in
    /// the person's browser. Its `#` is the page's view (a line, a
    /// filter): the same page in another view keeps its tab.
    pub uri: String,
    /// The stream to switch to first (`str1`).
    #[serde(default)]
    pub stream: Option<String>,
    /// In the shown tab, in place of its page (Back skips what it
    /// replaced); without it, the shown tab goes there and Back returns.
    #[serde(default)]
    pub replace: bool,
    /// In a tab of its own — the tab already showing the page, else a new
    /// one — leaving the shown page as it is.
    #[serde(default)]
    pub new_tab: bool,
    /// The device to show it on: its id (`dev-…`) or a connected device's
    /// name (`oxplow_list_tabs` shows `device`). Without it, the window the
    /// person used last. A device that is not connected, named by id, gets
    /// the page as a tab of your thread when it next connects.
    #[serde(default)]
    pub client: Option<String>,
}

/// An operation that takes nothing.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoInput {}

/// `quick_open`: the search box, optionally starting on a query.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuickOpenInput {
    /// What the box starts with (a Find Usages for a file's name).
    #[serde(default)]
    pub query: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestartTerminalInput {
    /// The terminal's or agent session's URI; none: the agent session the
    /// window shows.
    pub uri: Option<String>,
}

/// The window's operations, run through `host` when the daemon runs them.
pub fn ops(host: &Arc<ClientHost>, services: ServicesSlot) -> Vec<Op> {
    // An agent's in its own thread; a person's anywhere.
    let mut ops: Vec<Op> = ["open", "close", "focus"]
        .into_iter()
        .map(|op| ClientHost::op(host, "tabs.write", op, schema::<TabInput>()))
        .collect();
    ops.push(ClientHost::op(
        host,
        "editor.write",
        "save",
        schema::<SaveInput>(),
    ));
    // The window's own chrome: a person's.
    ops.push(ClientHost::op(
        host,
        "window.show",
        "find",
        schema::<NoInput>(),
    ));
    ops.push(ClientHost::op(
        host,
        "window.show",
        "quick_open",
        schema::<QuickOpenInput>(),
    ));
    ops.push(ClientHost::op(
        host,
        "terminal_process.write",
        "restart",
        schema::<RestartTerminalInput>(),
    ));
    // Takes the person to a ref: open to an agent, which is how it shows them
    // what it found.
    ops.push(ClientHost::op_to_client(
        host,
        services,
        "window.show",
        "navigate",
        schema::<NavigateInput>(),
    ));
    // Past the window, the person's own browser and clipboard (a page's
    // Open In ▸ GitHub, Copy Revision Link): a person's.
    ops.push(ClientHost::person_op(
        host,
        "window.show",
        "open_url",
        schema::<OpenUrlInput>(),
    ));
    ops.push(ClientHost::person_op(
        host,
        "window.show",
        "copy_text",
        schema::<CopyTextInput>(),
    ));
    // A person's, through a page too: oxplow never types for the agent.
    ops.push(ClientHost::op(
        host,
        "agent_input.write",
        "draft",
        schema::<DraftInput>(),
    ));
    // The shell's, reached through the window: a person's.
    ops.push(ClientHost::op(
        host,
        "projects.write",
        "create",
        schema::<NoInput>(),
    ));
    ops.push(ClientHost::op(
        host,
        "projects.write",
        "open",
        schema::<OpenProjectInput>(),
    ));
    ops
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxplow_domain::ThreadId;
    use serde_json::json;

    /// A run of `actor` with no device: an agent's, a job's.
    fn run_of(actor: Actor) -> oxplow_domain::run::RunContext {
        oxplow_domain::run::RunContext::core(actor, oxplow_domain::run::Mode::External)
    }

    /// A device this project has stored tabs of, which is not connected.
    async fn known_device(svc: &crate::Services, thread: ThreadId) -> DeviceId {
        let device = DeviceId::generate();
        svc.tab_session_store
            .save(&device, &thread, "{}".into(), None)
            .await
            .unwrap();
        device
    }

    fn agent(thread: Option<i64>) -> Actor {
        Actor::Agent {
            session_id: None,
            thread_id: thread.map(ThreadId::new),
            stream_id: None,
        }
    }

    /// A person's run reaches that person's own window, though another
    /// registered after it; an agent's reaches the window used last; the
    /// command the window runs for a call carries the device of the run that
    /// made it.
    #[tokio::test]
    async fn a_call_reaches_the_asking_device_else_the_one_used_last() {
        use crate::client_reports::devices::ClientDevices;
        use oxplow_domain::run::{Mode, RunContext};
        use oxplow_domain::{Caller, ConnectionId, DeviceDescriptor, DeviceId, DeviceKind};
        let events = EventBus::new();
        let seen = events.subscribe_ui();
        let devices = Arc::new(ClientDevices::default());
        let host = Arc::new(ClientHost::new(events, devices.clone()));
        let window = |name: &str| {
            let device = DeviceDescriptor {
                id: DeviceId::generate(),
                name: name.into(),
                kind: DeviceKind::Desktop,
            };
            let connection = ConnectionId::generate();
            devices
                .connected(device.clone(), connection.clone())
                .unwrap();
            host.register(connection.as_str(), vec!["tabs.write".into()]);
            Caller {
                device: device.id,
                connection,
            }
        };
        let (mac, tablet) = (window("Mac"), window("Tab S9"));
        let answer_as = |expected: String| {
            let host = host.clone();
            let mut seen = seen.resubscribe();
            tokio::spawn(async move {
                let OxplowEvent::ClientCall { id, client, .. } = seen.recv().await.unwrap() else {
                    panic!("a client call")
                };
                let run = host.run_for(&client, &id).unwrap();
                assert!(host.answer(&client, &id, Ok(json!(client))));
                assert_eq!(client, expected);
                run.caller().cloned()
            })
        };

        let person = RunContext::core(Actor::Human, Mode::External).with_caller(Some(mac.clone()));
        let answering = answer_as(mac.connection.to_string());
        host.call(&person, "tabs.write", "open", json!({}))
            .await
            .unwrap();
        assert_eq!(
            answering.await.unwrap(),
            Some(mac.clone()),
            "the call's run keeps the device"
        );

        devices.used(&tablet.device);
        let agent_run = RunContext::core(agent(Some(3)), Mode::External);
        let answering = answer_as(tablet.connection.to_string());
        host.call(&agent_run, "tabs.write", "open", json!({}))
            .await
            .unwrap();
        assert_eq!(
            answering.await.unwrap(),
            None,
            "an agent's call names no device"
        );
    }

    /// A call that names a window reaches it, whoever asked and whichever
    /// was used last; a window that is not open, or does not host the scope,
    /// is refused, and the answer says so.
    #[tokio::test]
    async fn a_call_that_names_a_window_reaches_it_or_is_refused() {
        use crate::client_reports::devices::ClientDevices;
        use oxplow_domain::{ConnectionId, DeviceDescriptor, DeviceKind};
        let events = EventBus::new();
        let mut seen = events.subscribe_ui();
        let devices = Arc::new(ClientDevices::default());
        let host = Arc::new(ClientHost::new(events, devices.clone()));
        let window = |name: &str, scope: &str| {
            let device = DeviceDescriptor {
                id: DeviceId::generate(),
                name: name.into(),
                kind: DeviceKind::Desktop,
            };
            let connection = ConnectionId::generate();
            devices
                .connected(device.clone(), connection.clone())
                .unwrap();
            host.register(connection.as_str(), vec![scope.into()]);
            (device.id, connection)
        };
        let (mac, on_mac) = window("Mac", "tabs.write");
        let (_, on_tablet) = window("Tab S9", "tabs.write");
        let (_, on_editor) = window("Editor", "editor.write");
        devices.used(&mac);
        let run = run_of(agent(Some(3)));
        let answering = {
            let host = host.clone();
            tokio::spawn(async move {
                let OxplowEvent::ClientCall { id, client, .. } = seen.recv().await.unwrap() else {
                    panic!("a client call")
                };
                assert!(host.answer(&client, &id, Ok(json!(client))));
            })
        };
        let out = host
            .call_on(&run, Some(&on_tablet), "tabs.write", "open", json!({}))
            .await
            .unwrap();
        assert_eq!(out, json!(on_tablet.to_string()), "not the one used last");
        answering.await.unwrap();

        let err = host
            .call_on(&run, Some(&on_editor), "tabs.write", "open", json!({}))
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::Unavailable { .. }), "{err:?}");
        assert!(
            err.to_string().contains("doesn't host `tabs.write`"),
            "{err}"
        );
        let err = host
            .call_on(
                &run,
                Some(&ConnectionId::generate()),
                "tabs.write",
                "open",
                json!({}),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::Unavailable { .. }), "{err:?}");
        assert!(err.to_string().contains("isn't open"), "{err}");
        let _ = on_mac;
    }

    /// An agent's `client` is a device id or a connected device's name: a
    /// connected one's window does it, a name two devices share or nobody
    /// has is refused, and a device away (by id) gets the tab queued in the
    /// agent's thread.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_agent_names_the_device_to_open_a_tab_on() {
        use oxplow_domain::{ConnectionId, DeviceDescriptor, DeviceKind};
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let mut seen = svc.events.subscribe_ui();
        let connect = |name: &str| {
            let device = DeviceDescriptor {
                id: DeviceId::generate(),
                name: name.into(),
                kind: DeviceKind::Tablet,
            };
            let connection = ConnectionId::generate();
            svc.client_devices
                .connected(device.clone(), connection.clone())
                .unwrap();
            svc.client_host
                .register(connection.as_str(), vec!["tabs.write".into()]);
            (device.id, connection)
        };
        let (_, on_mac) = connect("Mac");
        let (tablet, on_tablet) = connect("Tab S9");
        connect("Twin");
        connect("Twin");
        let run = run_of(Actor::Agent {
            session_id: None,
            thread_id: Some(fx.thread),
            stream_id: None,
        });
        let input = || json!({ "uri": "oxplow:oxplow/file?path=a.rs" });
        let call = |client: &str, run: &oxplow_domain::run::RunContext| {
            let client = client.to_string();
            let run = run.clone();
            async move {
                svc.client_host
                    .call_for(
                        &svc.tab_queue_store,
                        &run,
                        Some(&client),
                        "tabs.write",
                        "open",
                        input(),
                    )
                    .await
            }
        };
        for name in [tablet.to_string(), "Tab S9".to_string()] {
            let host = svc.client_host.clone();
            let mut rx = seen.resubscribe();
            let answering = tokio::spawn(async move {
                let OxplowEvent::ClientCall { id, client, .. } = rx.recv().await.unwrap() else {
                    panic!("a client call")
                };
                assert!(host.answer(&client, &id, Ok(json!(client))));
            });
            assert_eq!(
                call(&name, &run).await.unwrap(),
                Sent::Answered(json!(on_tablet.to_string())),
                "{name}"
            );
            answering.await.unwrap();
        }
        let _ = (&mut seen, on_mac);
        for (name, wanted) in [
            ("Twin", "2 connected devices"),
            ("Nobody", "no connected device"),
        ] {
            let err = call(name, &run).await.unwrap_err();
            assert!(
                matches!(&err, CommandError::Invalid { field: Some(f), .. } if f == "/client"),
                "{err:?}"
            );
            assert!(err.to_string().contains(wanted), "{err}");
        }
        // A device id nobody used is a wrong id, not a device that is away.
        let stranger = DeviceId::generate();
        let err = call(stranger.as_str(), &run).await.unwrap_err();
        assert!(
            matches!(&err, CommandError::Invalid { field: Some(f), .. } if f == "/client"),
            "{err:?}"
        );
        assert!(svc
            .tab_queue_store
            .take(&stranger)
            .await
            .unwrap()
            .is_empty());
        let away = known_device(svc, fx.thread).await;
        assert_eq!(
            call(away.as_str(), &run).await.unwrap(),
            Sent::Queued(away.clone())
        );
        let waiting = svc.tab_queue_store.take(&away).await.unwrap();
        assert_eq!(
            (waiting[0].thread, waiting[0].uri.as_str()),
            (fx.thread, "oxplow:oxplow/file?path=a.rs")
        );
        let person = run_of(Actor::Human);
        let err = call(away.as_str(), &person).await.unwrap_err();
        assert!(matches!(err, CommandError::Invalid { .. }), "{err:?}");
        // A stream or a thread is where a window goes, not a tab to leave.
        let err = svc
            .client_host
            .call_for(
                &svc.tab_queue_store,
                &run,
                Some(away.as_str()),
                "window.show",
                "navigate",
                json!({ "uri": format!("oxplow:oxplow/thread?id={}", fx.thread) }),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&err, CommandError::Invalid { field: Some(f), .. } if f == "/uri"),
            "{err:?}"
        );
    }

    /// The window answers a call it got as an event; the call carries the
    /// agent's own thread.
    #[tokio::test]
    async fn a_call_goes_to_the_window_with_the_agents_thread() {
        let events = EventBus::new();
        let mut seen = events.subscribe_ui();
        let host = Arc::new(ClientHost::new(events, Arc::default()));
        host.register("w1", vec!["tabs.write".into()]);
        let window = {
            let host = host.clone();
            tokio::spawn(async move {
                let OxplowEvent::ClientCall {
                    id,
                    client,
                    thread_id,
                    actor,
                    scope,
                    op,
                    input,
                } = seen.recv().await.unwrap()
                else {
                    panic!("a client call")
                };
                assert_eq!(
                    (thread_id, actor.as_str(), scope.as_str(), op.as_str()),
                    (Some(ThreadId::new(3)), "agent:thr3", "tabs.write", "open")
                );
                assert_eq!(client, "w1");
                assert!(host.answer("w1", &id, Ok(json!({ "opened": input.0["uri"] }))));
            })
        };
        let out = host
            .call(
                &run_of(agent(Some(3))),
                "tabs.write",
                "open",
                json!({ "uri": "oxplow:oxplow/file?path=a.rs" }),
            )
            .await
            .unwrap();
        assert_eq!(out, json!({ "opened": "oxplow:oxplow/file?path=a.rs" }));
        window.await.unwrap();
    }

    /// An agent runs `oxplow.tab.open` (declared in oxplow-foundation over
    /// the window's `tabs.write`): it reaches the window, in the agent's
    /// thread, and the window's answer is the run's result. A view isn't
    /// recorded.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_agent_opens_a_tab_in_its_own_thread() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let spec = fx.svc.commands.spec("oxplow.tab.open").unwrap();
        assert_eq!(
            spec.op,
            Some(oxplow_domain::OpRef {
                scope: "tabs.write".into(),
                op: "open".into()
            })
        );
        assert_eq!(spec.access, oxplow_domain::Access::View);
        let mut seen = fx.svc.events.subscribe_ui();
        fx.svc.client_host.register("w1", vec!["tabs.write".into()]);
        let host = fx.svc.client_host.clone();
        let window = tokio::spawn(async move {
            loop {
                if let OxplowEvent::ClientCall {
                    id,
                    thread_id,
                    input,
                    ..
                } = seen.recv().await.unwrap()
                {
                    return (
                        thread_id,
                        input.0,
                        host.answer("w1", &id, Ok(json!({ "open": true }))),
                    );
                }
            }
        });
        let out = fx
            .svc
            .commands
            .run(
                &Actor::Agent {
                    session_id: None,
                    thread_id: Some(fx.thread),
                    stream_id: None,
                },
                "oxplow.tab.open",
                json!({ "uri": "oxplow:oxplow/file?path=src/a.rs" }),
                false,
            )
            .await
            .unwrap();
        let (thread, input, answered) = window.await.unwrap();
        assert_eq!(thread, Some(fx.thread));
        assert_eq!(input, json!({ "uri": "oxplow:oxplow/file?path=src/a.rs" }));
        assert!(answered);
        assert_eq!(out.result, json!({ "open": true }));
        assert_eq!(out.command_run_id, None);
    }

    /// An agent runs `oxplow.window.navigate`: the window gets the ref (and
    /// the stream, when named) as given and its answer is the result.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_agent_takes_the_person_to_a_ref() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let spec = fx.svc.commands.spec("oxplow.window.navigate").unwrap();
        assert_eq!(
            spec.op,
            Some(oxplow_domain::OpRef {
                scope: "window.show".into(),
                op: "navigate".into()
            })
        );
        assert_eq!(spec.access, oxplow_domain::Access::View);
        let mut seen = fx.svc.events.subscribe_ui();
        fx.svc
            .client_host
            .register("w1", vec!["window.show".into()]);
        let host = fx.svc.client_host.clone();
        let window = tokio::spawn(async move {
            loop {
                if let OxplowEvent::ClientCall {
                    id,
                    scope,
                    op,
                    input,
                    ..
                } = seen.recv().await.unwrap()
                {
                    let answer = json!({ "opened": input.0["uri"], "stream": "str2" });
                    return (scope, op, input.0, host.answer("w1", &id, Ok(answer)));
                }
            }
        });
        let agent = Actor::Agent {
            session_id: None,
            thread_id: Some(fx.thread),
            stream_id: None,
        };
        let input = json!({ "uri": "oxplow:oxplow/file?path=src/auth.rs", "stream": "str2" });
        let out = fx
            .svc
            .commands
            .run(&agent, "oxplow.window.navigate", input.clone(), false)
            .await
            .unwrap();
        let (scope, op, got, answered) = window.await.unwrap();
        assert_eq!((scope.as_str(), op.as_str()), ("window.show", "navigate"));
        assert_eq!(got, input);
        assert!(answered);
        assert_eq!(
            out.result,
            json!({ "opened": "oxplow:oxplow/file?path=src/auth.rs", "stream": "str2" })
        );
        assert_eq!(out.command_run_id, None);
    }

    /// A command waiting for its window's answer holds no generation: an
    /// activation goes ahead, and so do the window's own reads behind it,
    /// which it may need before it can answer. Held, the three waited on
    /// one another until the call ran out of time.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_activation_does_not_wait_for_a_windows_answer() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = fx.svc.clone();
        let mut seen = svc.events.subscribe_ui();
        svc.client_host.register("w1", vec!["window.show".into()]);
        let navigating = {
            let svc = svc.clone();
            tokio::spawn(async move {
                svc.commands
                    .run(
                        &Actor::Human,
                        "oxplow.window.navigate",
                        json!({ "uri": "oxplow:oxplow/file?path=src/auth.rs" }),
                        false,
                    )
                    .await
            })
        };
        let id = loop {
            if let OxplowEvent::ClientCall { id, .. } = seen.recv().await.unwrap() {
                break id;
            }
        };
        let readers = svc.extension_activation.readers();
        assert!(
            !readers.iter().any(|r| r.held_by.starts_with("human")),
            "{readers:?}"
        );
        // Shorter than the window's wait, so a held pin can't pass by the
        // call running out of time.
        tokio::time::timeout(
            ANSWER_TIMEOUT / 2,
            svc.extension_activation.activate(svc.clone()),
        )
        .await
        .expect("the activation goes ahead before the window answers")
        .unwrap();
        assert!(svc
            .client_host
            .answer("w1", &id, Ok(json!({ "opened": true }))));
        let out = navigating.await.unwrap().unwrap();
        assert_eq!(out.result, json!({ "opened": true }));
    }

    /// Opening a web page in the person's browser or putting text on their
    /// clipboard is a person's (or a page's): the window does it; an agent
    /// is refused before any window is asked.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_browser_and_the_clipboard_are_a_persons() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let mut seen = fx.svc.events.subscribe_ui();
        fx.svc
            .client_host
            .register("w1", vec!["window.show".into()]);
        let host = fx.svc.client_host.clone();
        let window = tokio::spawn(async move {
            let mut asked = Vec::new();
            while asked.len() < 2 {
                if let OxplowEvent::ClientCall { id, op, input, .. } = seen.recv().await.unwrap() {
                    asked.push((op.clone(), input.0.clone()));
                    host.answer("w1", &id, Ok(json!(null)));
                }
            }
            asked
        });
        for (id, input) in [
            (
                "oxplow.window.open_url",
                json!({ "url": "https://example.com/a" }),
            ),
            (
                "oxplow.window.copy_text",
                json!({ "text": "https://example.com/a" }),
            ),
        ] {
            fx.svc
                .commands
                .run(&Actor::Human, id, input.clone(), false)
                .await
                .unwrap();
            let agent = Actor::Agent {
                session_id: None,
                thread_id: Some(fx.thread),
                stream_id: None,
            };
            let refused = fx
                .svc
                .commands
                .run(&agent, id, input, false)
                .await
                .unwrap_err();
            assert!(
                matches!(refused, CommandError::Denied { .. }),
                "{id}: {refused:?}"
            );
        }
        let asked = window.await.unwrap();
        assert_eq!(
            asked,
            vec![
                (
                    "open_url".to_string(),
                    json!({ "url": "https://example.com/a" })
                ),
                (
                    "copy_text".to_string(),
                    json!({ "text": "https://example.com/a" })
                ),
            ]
        );
    }

    /// No window, one that doesn't host it, one that doesn't answer, an
    /// agent with no thread: each is refused, saying why.
    #[tokio::test]
    async fn a_call_nothing_can_answer_is_refused() {
        let events = EventBus::new();
        let host = ClientHost::with_timeout(events, Arc::default(), Duration::from_millis(50));
        let call = |actor| {
            let host = &host;
            async move {
                host.call(&run_of(actor), "tabs.write", "open", json!({}))
                    .await
                    .unwrap_err()
                    .to_string()
            }
        };
        assert!(call(agent(Some(1))).await.contains("no window is open"));
        host.register("w1", vec!["editor.write".into()]);
        assert!(call(agent(Some(1)))
            .await
            .contains("doesn't host `tabs.write`"));
        host.register("w1", vec!["tabs.write".into()]);
        assert!(call(agent(None)).await.contains("this agent has none"));
        assert!(call(agent(Some(1))).await.contains("didn't answer"));
        // Taken as gone: the next call is refused at once, not after
        // another timeout.
        assert!(call(agent(Some(1))).await.contains("no window is open"));
        assert!(!host.answer("w1", "gone", Ok(json!(null))));
    }

    /// An answer that comes after the daemon stopped waiting is told
    /// apart from one for no call: it was late (queued in the window, the
    /// window busy), not lost, and the daemon says by how much.
    #[tokio::test]
    async fn an_answer_after_the_wait_is_known_as_late() {
        let events = EventBus::new();
        let mut seen = events.subscribe_ui();
        let host = ClientHost::with_timeout(events, Arc::default(), Duration::from_millis(50));
        host.register("w1", vec!["tabs.write".into()]);
        let err = host
            .call(&run_of(agent(Some(1))), "tabs.write", "open", json!({}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("didn't answer"), "{err}");
        let OxplowEvent::ClientCall { id, .. } = seen.recv().await.unwrap() else {
            panic!("a client call")
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        let late = host.late("w1", &id).expect("known as late");
        assert_eq!(late.call, "tabs.write open");
        assert!(late.by >= Duration::from_millis(20), "{:?}", late.by);
        assert!(host.late("w1", &id).is_none(), "told once");
        assert!(host.late("w1", "never").is_none());
    }

    /// The window that registered last takes the calls, and only it may
    /// answer one; the call's actor is readable while it waits, by that
    /// window only.
    #[tokio::test]
    async fn a_call_goes_to_one_window_and_only_it_answers() {
        let events = EventBus::new();
        let mut seen = events.subscribe_ui();
        let host = Arc::new(ClientHost::new(events, Arc::default()));
        host.register("w1", vec!["tabs.write".into()]);
        host.register("w2", vec!["tabs.write".into()]);
        let window = {
            let host = host.clone();
            tokio::spawn(async move {
                let OxplowEvent::ClientCall { id, client, .. } = seen.recv().await.unwrap() else {
                    panic!("a client call")
                };
                assert_eq!(client, "w2");
                assert_eq!(host.caller("w2", &id).unwrap(), agent(Some(3)));
                assert!(host.caller("w1", &id).is_err(), "another window's call");
                assert!(!host.answer("w1", &id, Ok(json!("w1"))));
                assert!(host.answer("w2", &id, Ok(json!("w2"))));
                assert!(host.caller("w2", &id).is_err(), "answered");
            })
        };
        let out = host
            .call(&run_of(agent(Some(3))), "tabs.write", "open", json!({}))
            .await
            .unwrap();
        assert_eq!(out, json!("w2"));
        window.await.unwrap();
    }

    /// A window that closes takes no more calls, and the one it hadn't
    /// answered is refused then, not when it would have timed out.
    #[tokio::test]
    async fn a_closed_windows_calls_are_refused_at_once() {
        let events = EventBus::new();
        let mut seen = events.subscribe_ui();
        let host = Arc::new(ClientHost::new(events, Arc::default()));
        host.register("w1", vec!["tabs.write".into()]);
        let closer = {
            let host = host.clone();
            tokio::spawn(async move {
                let _ = seen.recv().await.unwrap();
                host.unregister("w1");
            })
        };
        let started = std::time::Instant::now();
        let err = host
            .call(&run_of(agent(Some(3))), "tabs.write", "open", json!({}))
            .await
            .unwrap_err()
            .to_string();
        closer.await.unwrap();
        assert!(err.contains("closed before it answered"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5));
        let err = host
            .call(&run_of(agent(Some(3))), "tabs.write", "open", json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("no window is open"), "{err}");
    }

    /// A call that waits on a person (a folder picker) is not a window that
    /// stopped answering: it gets the long wait, and the window's socket
    /// stays open while the picker is on screen.
    #[tokio::test]
    async fn a_call_that_waits_on_a_person_outlives_the_answer_timeout() {
        let events = EventBus::new();
        let mut seen = events.subscribe_ui();
        let host = Arc::new(
            ClientHost::with_timeout(events, Arc::default(), Duration::from_millis(50))
                .with_person_timeout(Duration::from_secs(5)),
        );
        host.register("w1", vec!["projects.write".into()]);
        let window = {
            let host = host.clone();
            tokio::spawn(async move {
                let OxplowEvent::ClientCall { id, .. } = seen.recv().await.unwrap() else {
                    panic!("a client call")
                };
                // The person is still choosing a folder.
                tokio::time::sleep(Duration::from_millis(300)).await;
                assert!(host.answer("w1", &id, Ok(json!(null))));
            })
        };
        // No path: the window opens a picker.
        let run = run_of(Actor::Human);
        host.call(&run, "projects.write", "open", json!({}))
            .await
            .expect("the window answered after its picker closed");
        window.await.unwrap();
        // With a path nothing waits on a person: the short wait applies.
        let err = host
            .call(&run, "projects.write", "open", json!({ "path": "/x" }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("didn't answer"), "{err}");
    }

    /// A window that misses an answer is forgotten and its socket is asked
    /// to close (a normal close): a live page then reconnects and registers
    /// again; another device's socket stays.
    #[tokio::test]
    async fn a_call_that_times_out_closes_the_windows_socket() {
        use crate::client_reports::devices::ClientDevices;
        use oxplow_domain::{ConnectionId, DeviceDescriptor, DeviceKind};
        let devices = Arc::new(ClientDevices::default());
        let host =
            ClientHost::with_timeout(EventBus::new(), devices.clone(), Duration::from_millis(50));
        let connect = |name: &str| {
            let descriptor = DeviceDescriptor {
                id: DeviceId::generate(),
                name: name.into(),
                kind: DeviceKind::Tablet,
            };
            let connection = ConnectionId::generate();
            let opened = devices.connected(descriptor, connection.clone()).unwrap();
            host.register(connection.as_str(), vec!["tabs.write".into()]);
            (opened.socket, connection)
        };
        let (tablet, on_tablet) = connect("Tab S9");
        let (mac, _) = connect("Mac");
        devices.used(
            &devices
                .list()
                .iter()
                .find(|d| d.name == "Tab S9")
                .unwrap()
                .id,
        );
        let err = host
            .call(&run_of(agent(Some(1))), "tabs.write", "open", json!({}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("didn't answer"), "{err}");
        assert!(!host.hosts(on_tablet.as_str()));
        tokio::time::timeout(Duration::from_secs(1), tablet.closing())
            .await
            .expect("the silent window's socket is asked to close");
        assert!(!tablet.is_replaced(), "a normal close, not a replacement");
        assert!(
            tokio::time::timeout(Duration::from_millis(50), mac.closing())
                .await
                .is_err(),
            "another window's socket stays"
        );
    }

    /// A person's run never goes to another device's window: when its own
    /// window doesn't host, it is refused; a reload of the same device is
    /// still its own.
    #[tokio::test]
    async fn a_persons_run_is_refused_when_its_window_does_not_host() {
        use crate::client_reports::devices::ClientDevices;
        use oxplow_domain::run::{Mode, RunContext};
        use oxplow_domain::{Caller, ConnectionId, DeviceDescriptor, DeviceKind};
        let events = EventBus::new();
        let mut seen = events.subscribe_ui();
        let devices = Arc::new(ClientDevices::default());
        let host = Arc::new(ClientHost::new(events, devices.clone()));
        let connect = |name: &str, register: bool| {
            let descriptor = DeviceDescriptor {
                id: DeviceId::generate(),
                name: name.into(),
                kind: DeviceKind::Tablet,
            };
            let connection = ConnectionId::generate();
            devices
                .connected(descriptor.clone(), connection.clone())
                .unwrap();
            if register {
                host.register(connection.as_str(), vec!["tabs.write".into()]);
            }
            Caller {
                device: descriptor.id,
                connection,
            }
        };
        let mac = connect("Mac", true);
        let tablet = connect("Tab S9", false);
        devices.used(&mac.device);
        let person =
            RunContext::core(Actor::Human, Mode::External).with_caller(Some(tablet.clone()));
        let err = host
            .call(&person, "tabs.write", "open", json!({}))
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::Unavailable { .. }), "{err:?}");
        assert!(seen.try_recv().is_err(), "nothing reached the Mac's window");

        // The same device's newer page load hosts: the person's old id finds it.
        let reload = ConnectionId::generate();
        devices
            .connected(
                DeviceDescriptor {
                    id: tablet.device.clone(),
                    name: "Tab S9".into(),
                    kind: DeviceKind::Tablet,
                },
                reload.clone(),
            )
            .unwrap();
        host.register(reload.as_str(), vec!["tabs.write".into()]);
        let answering = {
            let host = host.clone();
            tokio::spawn(async move {
                let OxplowEvent::ClientCall { id, client, .. } = seen.recv().await.unwrap() else {
                    panic!("a client call")
                };
                assert!(host.answer(&client, &id, Ok(json!(client))));
            })
        };
        let out = host
            .call(&person, "tabs.write", "open", json!({}))
            .await
            .unwrap();
        assert_eq!(out, json!(reload.to_string()));
        answering.await.unwrap();
    }

    /// A named device that is connected but whose window does not host yet
    /// is away for a tab that can wait: it waits, the device's window is
    /// told to take its queue, and an unknown device is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_tab_for_a_connected_device_that_does_not_host_waits() {
        use oxplow_domain::{ConnectionId, DeviceDescriptor, DeviceKind};
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let mut seen = svc.events.subscribe_ui();
        let device = known_device(svc, fx.thread).await;
        let connection = ConnectionId::generate();
        svc.client_devices
            .connected(
                DeviceDescriptor {
                    id: device.clone(),
                    name: "Tab S9".into(),
                    kind: DeviceKind::Tablet,
                },
                connection.clone(),
            )
            .unwrap();
        let run = run_of(Actor::Agent {
            session_id: None,
            thread_id: Some(fx.thread),
            stream_id: None,
        });
        let sent = svc
            .client_host
            .call_for(
                &svc.tab_queue_store,
                &run,
                Some(device.as_str()),
                "tabs.write",
                "open",
                json!({ "uri": "oxplow:oxplow/file?path=a.rs" }),
            )
            .await
            .unwrap();
        assert_eq!(sent, Sent::Queued(device.clone()));
        assert_eq!(svc.tab_queue_store.take(&device).await.unwrap().len(), 1);
        let OxplowEvent::TabsQueued { client } = seen.recv().await.unwrap() else {
            panic!("its window is told")
        };
        assert_eq!(client, connection.to_string());
    }

    /// A run with no device goes to the window used last; when that device's
    /// window hosts nothing, to the last registered one.
    #[tokio::test]
    async fn a_run_with_no_device_falls_back_to_the_last_registered_window() {
        use crate::client_reports::devices::ClientDevices;
        use oxplow_domain::{ConnectionId, DeviceDescriptor, DeviceKind};
        let events = EventBus::new();
        let mut seen = events.subscribe_ui();
        let devices = Arc::new(ClientDevices::default());
        let host = Arc::new(ClientHost::new(events, devices.clone()));
        let connect = |name: &str, register: bool| {
            let descriptor = DeviceDescriptor {
                id: DeviceId::generate(),
                name: name.into(),
                kind: DeviceKind::Desktop,
            };
            let connection = ConnectionId::generate();
            devices
                .connected(descriptor.clone(), connection.clone())
                .unwrap();
            if register {
                host.register(connection.as_str(), vec!["tabs.write".into()]);
            }
            (descriptor.id, connection)
        };
        let (_, on_mac) = connect("Mac", true);
        let (tablet, _) = connect("Tab S9", false);
        devices.used(&tablet);
        let answering = {
            let host = host.clone();
            tokio::spawn(async move {
                let OxplowEvent::ClientCall { id, client, .. } = seen.recv().await.unwrap() else {
                    panic!("a client call")
                };
                assert!(host.answer(&client, &id, Ok(json!(client))));
            })
        };
        let out = host
            .call(&run_of(agent(Some(1))), "tabs.write", "open", json!({}))
            .await
            .unwrap();
        assert_eq!(out, json!(on_mac.to_string()));
        answering.await.unwrap();
    }
}
