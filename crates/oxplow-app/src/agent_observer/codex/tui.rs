//! Relay the pane's native Codex connection to the shared daemon. Request
//! ids tie a conversation change to this TUI, even on a daemon that
//! broadcasts starts made by other clients.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use oxplow_harnesses::codex_app_server::{connect_wire, websocket_config};
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::{http, Message};
use uuid::Uuid;

use super::{thread_run, CodexConnection, Incoming, State};

pub const TOKEN_ENV: &str = "OXPLOW_CODEX_TUI_TOKEN";

#[derive(Clone)]
pub struct TuiEndpoint {
    pub url: String,
    pub token: String,
}

pub(super) struct Relay {
    endpoint: TuiEndpoint,
    task: JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl CodexConnection {
    pub async fn tui(self: &Arc<Self>) -> Result<TuiEndpoint, String> {
        let relay = self
            .tui
            .get_or_try_init(|| async {
                let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                    .await
                    .map_err(|e| format!("opening the Codex terminal connection: {e}"))?;
                let addr = listener.local_addr().map_err(|e| e.to_string())?;
                let endpoint = TuiEndpoint {
                    url: format!("ws://{addr}"),
                    token: Uuid::new_v4().to_string(),
                };
                let task = tokio::spawn(serve(
                    listener,
                    format!("Bearer {}", endpoint.token),
                    Arc::downgrade(self),
                ));
                Ok::<_, String>(Relay { endpoint, task })
            })
            .await?;
        Ok(relay.endpoint.clone())
    }

    async fn adopt(&self, opened: &Value, fresh: bool) -> Result<(), String> {
        let id = opened
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .ok_or("Codex opened no conversation")?;
        if self.thread() == id {
            return Ok(());
        }
        if fresh {
            self.persist(id).await?;
        }
        // Hold the new thread on the observer's connection before the TUI
        // can send its first prompt. The TUI already holds its config.
        self.server
            .request(
                "thread/resume",
                json!({"threadId": id, "excludeTurns": true}),
            )
            .await?;
        let name = opened
            .pointer("/thread/name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        let (ready, applied) = oneshot::channel();
        {
            // Put the switch between events of the old and new threads.
            let mut state = self.state.lock();
            let inject_unsupported = state.inject_unsupported;
            *state = State {
                thread: Some(id.to_string()),
                run: thread_run(opened),
                running: opened
                    .pointer("/thread/status/type")
                    .and_then(Value::as_str)
                    == Some("active"),
                inject_unsupported,
                ..State::default()
            };
            self.tx
                .send(Incoming::Switched {
                    id: id.into(),
                    name,
                    ready,
                })
                .map_err(|_| "the Codex observer is closing")?;
        }
        applied.await.map_err(|_| "the Codex observer is closing")?
    }
}

async fn serve(listener: TcpListener, authorization: String, conn: Weak<CodexConnection>) {
    // Keep ownership across terminal restarts. These threads stay subscribed
    // on the observer connection, so rejoining one keeps its session config.
    let mut owned = HashSet::new();
    while let Ok((stream, _)) = listener.accept().await {
        if let Err(error) = relay(stream, &authorization, &conn, &mut owned).await {
            tracing::debug!(%error, "Codex terminal connection ended");
        }
    }
}

async fn relay(
    stream: TcpStream,
    authorization: &str,
    conn: &Weak<CodexConnection>,
    owned: &mut HashSet<String>,
) -> Result<(), String> {
    // tungstenite's handshake `Callback` sets this return type, so the large
    // `ErrorResponse` can't be boxed.
    #[allow(clippy::result_large_err)]
    let authenticate = |request: &Request, response: Response| {
        if request
            .headers()
            .get(http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            == Some(authorization)
        {
            Ok(response)
        } else {
            let mut error = http::Response::new(None);
            *error.status_mut() = http::StatusCode::UNAUTHORIZED;
            Err(error)
        }
    };
    let mut tui = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::accept_hdr_async_with_config(
            stream,
            authenticate,
            Some(websocket_config()),
        ),
    )
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;

    let socket = {
        let conn = conn.upgrade().ok_or("the Codex observer is closing")?;
        owned.insert(conn.thread());
        conn.open.socket.clone()
    };
    let stream = UnixStream::connect(socket)
        .await
        .map_err(|e| e.to_string())?;
    let mut daemon = connect_wire(stream).await?;
    let mut opening = HashMap::new();
    loop {
        tokio::select! {
            frame = tui.next() => {
                let Some(frame) = frame else { break };
                let frame = frame.map_err(|e| e.to_string())?;
                let Message::Text(text) = frame else {
                    if frame.is_close() { break }
                    continue;
                };
                let mut request: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
                let conn = conn.upgrade().ok_or("the Codex observer is closing")?;
                match prepare(&conn, &mut request, owned).await {
                    Ok(Some((id, fresh))) => {
                        opening.insert(id, fresh);
                        daemon.send(message(request)).await.map_err(|e| e.to_string())?;
                    }
                    Ok(None) => daemon.send(Message::Text(text)).await.map_err(|e| e.to_string())?,
                    Err(error) => {
                        tui.send(rejected(&request["id"], &error)).await.map_err(|e| e.to_string())?;
                    }
                }
            }
            frame = daemon.next() => {
                let Some(frame) = frame else { break };
                let frame = frame.map_err(|e| e.to_string())?;
                let Message::Text(text) = frame else {
                    if frame.is_close() { break }
                    continue;
                };
                let reply: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
                let opened = if reply.get("method").is_none() {
                    opening.remove(&reply["id"]).zip(reply.get("result"))
                } else {
                    None
                };
                if let Some((fresh, opened)) = opened {
                    let conn = conn.upgrade().ok_or("the Codex observer is closing")?;
                    if let Err(error) = conn.adopt(opened, fresh).await {
                        tui.send(rejected(&reply["id"], &error)).await.map_err(|e| e.to_string())?;
                        continue;
                    }
                    owned.insert(conn.thread());
                }
                tui.send(Message::Text(text)).await.map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

fn message(value: Value) -> Message {
    Message::Text(value.to_string().into())
}

fn rejected(id: &Value, error: &str) -> Message {
    message(json!({"id": id, "error": {"code": -32000, "message": error}}))
}

/// Configure the root conversations the pane starts or chooses to resume.
/// Side chats and subagent attachments do not replace the pane's root.
async fn prepare(
    conn: &CodexConnection,
    request: &mut Value,
    owned: &HashSet<String>,
) -> Result<Option<(Value, bool)>, String> {
    let Some(id) = request.get("id").cloned() else {
        return Ok(None);
    };
    let method = match request["method"].as_str() {
        Some(method @ ("thread/start" | "thread/resume" | "thread/fork")) => method,
        _ => return Ok(None),
    };
    let params = &request["params"];
    if (method != "thread/start" && params["ephemeral"] == true)
        || params["attachToSource"] == true
        || params["threadSource"]
            .as_str()
            .is_some_and(|source| source != "user")
    {
        return Ok(None);
    }
    if method != "thread/start" {
        let native = params["threadId"]
            .as_str()
            .ok_or("Codex sent no conversation id")?;
        if method == "thread/resume" && native == conn.thread() {
            return Ok(None);
        }
        if !owned.contains(native) {
            let read = conn
                .server
                .request(
                    "thread/read",
                    json!({"threadId": native, "includeTurns": false}),
                )
                .await?;
            let thread = &read["thread"];
            if thread["source"].get("subAgent").is_some()
                || !thread["parentThreadId"].is_null()
                || !thread["attachedToThreadId"].is_null()
                || thread["ephemeral"] == true
            {
                return Ok(None);
            }
            if thread["cwd"] != conn.open.params["cwd"] {
                return Err("Choose a Codex conversation from this Oxplow worktree.".into());
            }
            if method == "thread/resume" && thread["status"]["type"] != "notLoaded" {
                return Err("This Codex conversation is loaded elsewhere. Close it there before resuming it here.".into());
            }
        }
        if method == "thread/resume" {
            conn.host.check_resume(native).await?;
        }
    }
    let fresh = method == "thread/start";
    if fresh {
        request["params"]["ephemeral"] = json!(false);
    }
    configure(&mut request["params"], &conn.open.params);
    Ok(Some((id, fresh)))
}

fn configure(params: &mut Value, launch: &Value) {
    params["cwd"] = launch["cwd"].clone();
    if let Some(params) = params.as_object_mut() {
        params.remove("permissions");
        params.remove("runtimeWorkspaceRoots");
    }
    params["sandbox"] = json!("workspace-write");
    if let Some(model) = launch.get("model") {
        params["model"] = model.clone();
    }
    if let Some(prompt) = launch["developerInstructions"].as_str() {
        let prompt = match params["developerInstructions"].as_str() {
            Some(extra) if !extra.is_empty() => format!("{prompt}\n\n{extra}"),
            _ => prompt.to_string(),
        };
        params["developerInstructions"] = json!(prompt);
    }
    let config = &mut params["config"];
    config["mcp_servers"]["oxplow"] = launch["config"]["mcp_servers"]["oxplow"].clone();
    if let Some(effort) = launch["config"].get("model_reasoning_effort") {
        config["model_reasoning_effort"] = effort.clone();
    }
}
