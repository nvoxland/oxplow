use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};
use tracing::{debug, warn};

use crate::codec::{self, CodecError};

#[derive(Debug, Error)]
pub enum LspError {
    #[error("spawn failed: {0}")]
    Spawn(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("server returned error {code}: {message}")]
    Server { code: i64, message: String },
    #[error("server closed before responding")]
    ServerClosed,
    #[error("codec: {0}")]
    Codec(#[from] CodecError),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("dropped")]
    Dropped,
    #[error("the server did not answer within {0:?}")]
    TimedOut(std::time::Duration),
}

/// How long a request waits for its answer unless told otherwise: a server
/// that never answers fails the request, it doesn't hold it for ever.
pub const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Spawn parameters for a language server.
#[derive(Debug, Clone)]
pub struct SpawnConfig {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

/// Server-originated message: either a notification or a request the
/// server is making *of* the client (e.g.
/// `workspace/configuration`). The proxy itself doesn't answer these
/// — the consumer (oxplow-app) does.
#[derive(Debug, Clone)]
pub enum ServerEvent {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    /// Stream closed; the proxy is no longer usable.
    Closed,
}

type PendingMap = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, LspError>>>>>;

/// Active LSP proxy. Drop, or [`LspProxy::kill`], to terminate.
pub struct LspProxy {
    next_id: AtomicI64,
    write_tx: mpsc::Sender<String>,
    pending: PendingMap,
    events: broadcast::Sender<ServerEvent>,
    child: std::sync::Mutex<Child>,
    pid: Option<u32>,
    request_timeout: std::time::Duration,
    /// True once the server is killed or its output ends: no answer can
    /// come, so a request waiting or made then fails at once.
    closed: Arc<watch::Sender<bool>>,
}

impl LspProxy {
    pub fn spawn(cfg: SpawnConfig) -> Result<Self, LspError> {
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Its own process group, so a kill reaches what it started too.
        #[cfg(unix)]
        cmd.process_group(0);
        if let Some(cwd) = cfg.cwd.as_ref() {
            cmd.current_dir(cwd);
        }
        let mut child = cmd.spawn().map_err(|e| LspError::Spawn(e.to_string()))?;
        let stdin = child.stdin.take().expect("stdin piped");
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");

        let (write_tx, write_rx) = mpsc::channel::<String>(64);
        let (event_tx, _) = broadcast::channel::<ServerEvent>(256);
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(watch::channel(false).0);

        // Writer task.
        tokio::spawn(writer_task(stdin, write_rx));

        // Reader task.
        tokio::spawn(reader_task(
            stdout,
            pending.clone(),
            event_tx.clone(),
            closed.clone(),
        ));

        // Stderr drain so the child doesn't block on a full pipe.
        tokio::spawn(stderr_drain(stderr));

        Ok(Self {
            next_id: AtomicI64::new(1),
            write_tx,
            pending,
            events: event_tx,
            pid: child.id(),
            child: std::sync::Mutex::new(child),
            request_timeout: REQUEST_TIMEOUT,
            closed,
        })
    }

    /// Change how long a request waits for its answer.
    pub fn with_request_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// The server's OS process id, when it had one at spawn.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Kill the server and what it started now, though others still hold
    /// this proxy; their requests then fail as for a server that closed,
    /// even while a child it left keeps its output open.
    pub fn kill(&self) {
        self.closed.send_replace(true);
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        // Only a group whose leader is not reaped is still ours to signal.
        #[cfg(unix)]
        if let (Some(pid), Ok(None)) = (self.pid, child.try_wait()) {
            // SAFETY: a plain signal to the process group spawn made.
            unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
        }
        let _ = child.start_kill();
    }

    /// Send a JSON-RPC request and await the response.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, LspError> {
        self.request_within(method, params, self.request_timeout)
            .await
    }

    /// [`LspProxy::request`], giving up after `timeout`.
    pub async fn request_within(
        &self,
        method: &str,
        params: Value,
        timeout: std::time::Duration,
    ) -> Result<Value, LspError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string();
        let mut closed = self.closed.subscribe();
        if *closed.borrow() {
            return Err(LspError::ServerClosed);
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().await;
            pending.insert(id, tx);
        }
        self.write_tx
            .send(frame)
            .await
            .map_err(|_| LspError::Dropped)?;
        let ended = tokio::select! {
            answer = tokio::time::timeout(timeout, rx) => match answer {
                Ok(Ok(result)) => return result,
                Ok(Err(_)) => return Err(LspError::ServerClosed),
                Err(_) => LspError::TimedOut(timeout),
            },
            _ = closed.wait_for(|c| *c) => LspError::ServerClosed,
        };
        // Its answer, if it comes late, has nobody to go to.
        self.pending.lock().await.remove(&id);
        Err(ended)
    }

    /// Send a JSON-RPC notification (no reply expected).
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), LspError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        })
        .to_string();
        self.write_tx
            .send(frame)
            .await
            .map_err(|_| LspError::Dropped)?;
        Ok(())
    }

    /// Answer a server-originated request (`ServerEvent::Request`).
    /// `id` must be the id the server sent; `result` is the response
    /// payload (use `Value::Null` when the method has no meaningful
    /// answer).
    pub async fn respond(&self, id: Value, result: Value) -> Result<(), LspError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        })
        .to_string();
        self.write_tx
            .send(frame)
            .await
            .map_err(|_| LspError::Dropped)?;
        Ok(())
    }

    /// Subscribe to server-originated events. Multiple subscribers
    /// allowed; events emitted before subscription are dropped.
    pub fn events(&self) -> broadcast::Receiver<ServerEvent> {
        self.events.subscribe()
    }
}

async fn writer_task(mut stdin: tokio::process::ChildStdin, mut rx: mpsc::Receiver<String>) {
    while let Some(frame) = rx.recv().await {
        if let Err(e) = codec::write_framed(&mut stdin, &frame).await {
            warn!("lsp writer task error: {e}");
            break;
        }
    }
    let _ = stdin.shutdown().await;
}

async fn reader_task(
    mut stdout: tokio::process::ChildStdout,
    pending: PendingMap,
    events: broadcast::Sender<ServerEvent>,
    closed: Arc<watch::Sender<bool>>,
) {
    let mut buf = bytes::BytesMut::with_capacity(8192);
    let mut chunk = vec![0u8; 8192];
    let mut codec = crate::codec::LspCodec;

    loop {
        let read = match stdout.read(&mut chunk).await {
            Ok(0) => break, // EOF
            Ok(n) => n,
            Err(e) => {
                warn!("lsp reader io error: {e}");
                break;
            }
        };
        buf.extend_from_slice(&chunk[..read]);

        loop {
            use tokio_util::codec::Decoder;
            let msg = match codec.decode(&mut buf) {
                Ok(Some(m)) => m,
                Ok(None) => break,
                Err(e) => {
                    warn!("lsp codec error: {e}");
                    break;
                }
            };
            handle_message(msg, &pending, &events).await;
        }
    }

    debug!("lsp reader exiting");
    // No answer can come now: fail what waits (dropping the sender reads as
    // `ServerClosed`), so no caller waits for ever.
    closed.send_replace(true);
    pending.lock().await.clear();
    let _ = events.send(ServerEvent::Closed);
}

async fn handle_message(
    raw: String,
    pending: &PendingMap,
    events: &broadcast::Sender<ServerEvent>,
) {
    let v: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            warn!("lsp received non-json: {e}");
            return;
        }
    };

    if let Some(id_val) = v.get("id") {
        // Either a server response (has result/error and id is a number
        // we issued) or a server-originated request (has method).
        if v.get("method").is_some() {
            let method = v["method"].as_str().unwrap_or("").to_string();
            let params = v.get("params").cloned().unwrap_or(Value::Null);
            let _ = events.send(ServerEvent::Request {
                id: id_val.clone(),
                method,
                params,
            });
            return;
        }

        let Some(id_num) = id_val.as_i64() else {
            warn!("lsp response had non-integer id: {id_val}");
            return;
        };
        let mut map = pending.lock().await;
        let Some(tx) = map.remove(&id_num) else {
            warn!("lsp response for unknown id {id_num}");
            return;
        };
        if let Some(err) = v.get("error") {
            let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
            let message = err
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("(no message)")
                .to_string();
            let _ = tx.send(Err(LspError::Server { code, message }));
        } else {
            let result = v.get("result").cloned().unwrap_or(Value::Null);
            let _ = tx.send(Ok(result));
        }
        return;
    }

    if let Some(method) = v.get("method").and_then(|m| m.as_str()) {
        let params = v.get("params").cloned().unwrap_or(Value::Null);
        let _ = events.send(ServerEvent::Notification {
            method: method.to_string(),
            params,
        });
    }
}

async fn stderr_drain(mut stderr: tokio::process::ChildStderr) {
    let mut buf = vec![0u8; 4096];
    loop {
        match stderr.read(&mut buf).await {
            Ok(0) => break,
            Ok(_) => {} // discard
            Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    /// A server that never answers fails the request after its timeout, and
    /// its late answer finds nothing waiting.
    #[tokio::test]
    async fn a_request_to_a_silent_server_times_out() {
        let proxy = LspProxy::spawn(SpawnConfig {
            command: "sh".into(),
            args: vec!["-c".into(), "sleep 30".into()],
            cwd: None,
        })
        .unwrap()
        .with_request_timeout(Duration::from_millis(200));
        let answer = timeout(Duration::from_secs(5), proxy.request("x", json!({})))
            .await
            .expect("the proxy's own timeout fires first");
        assert!(matches!(answer, Err(LspError::TimedOut(_))), "{answer:?}");
        assert!(proxy.pending.lock().await.is_empty());
        proxy.kill();
    }

    /// A server that exits while a request waits fails it: the caller isn't
    /// left waiting for ever on an answer that can't come.
    #[tokio::test]
    async fn a_request_to_a_server_that_exits_fails() {
        let proxy = LspProxy::spawn(SpawnConfig {
            command: "sh".into(),
            args: vec!["-c".into(), "sleep 0.2".into()],
            cwd: None,
        })
        .unwrap();
        let answer = timeout(
            Duration::from_secs(5),
            proxy.request("initialize", json!({})),
        )
        .await
        .expect("the request must not hang");
        assert!(answer.is_err());
    }

    /// A server whose own child holds its output open (a wrapper such as a
    /// shell or `npx` that runs the real server): killing the server fails
    /// a request that waits at once, though the output never closes.
    #[tokio::test]
    async fn a_kill_fails_a_waiting_request_though_a_child_keeps_the_output_open() {
        // `; true` keeps the shell from replacing itself with `sleep`, as
        // dash, Linux's `sh`, never does: `sleep` is the shell's child.
        let proxy = Arc::new(
            LspProxy::spawn(SpawnConfig {
                command: "sh".into(),
                args: vec!["-c".into(), "sleep 30; true".into()],
                cwd: None,
            })
            .unwrap(),
        );
        let waiting = {
            let proxy = proxy.clone();
            tokio::spawn(async move {
                proxy
                    .request_within("initialize", json!({}), Duration::from_secs(30))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        proxy.kill();
        let answer = timeout(Duration::from_secs(2), waiting)
            .await
            .expect("the request must end with the kill")
            .unwrap();
        assert!(matches!(answer, Err(LspError::ServerClosed)), "{answer:?}");
        let after = timeout(Duration::from_secs(2), proxy.request("x", json!({})))
            .await
            .expect("a request after the kill must not wait");
        assert!(matches!(after, Err(LspError::ServerClosed)), "{after:?}");
    }

    /// Killing a server kills the processes it started too: none of them
    /// outlives it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_kill_ends_the_servers_children() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let proxy = LspProxy::spawn(SpawnConfig {
            command: "sh".into(),
            args: vec![
                "-c".into(),
                format!("sleep 30 & echo $! > {}; wait", pid_file.display()),
            ],
            cwd: None,
        })
        .unwrap();
        let child: i32 = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|t| t.trim().parse().ok())
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        proxy.kill();
        let gone = async {
            // SAFETY: signal 0 only asks whether the process is there.
            while unsafe { libc::kill(child, 0) } == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(5), gone)
            .await
            .expect("the server's child outlived the kill");
    }

    /// Spawn a fake LSP server using a one-off shell script. The script
    /// reads framed JSON-RPC, identifies the `initialize` method, and
    /// sends back a minimal initialize result.
    fn fake_server_cfg() -> SpawnConfig {
        // Use python3 — present on every test runner we care about and
        // gives us a small portable script.
        let script = r#"
import sys
import json

def read_message():
    headers = b""
    while b"\r\n\r\n" not in headers:
        ch = sys.stdin.buffer.read(1)
        if not ch:
            return None
        headers += ch
    length = 0
    for line in headers.split(b"\r\n"):
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":", 1)[1].strip())
    body = sys.stdin.buffer.read(length)
    return json.loads(body.decode("utf-8"))

def write_message(payload):
    body = json.dumps(payload).encode("utf-8")
    sys.stdout.buffer.write(b"Content-Length: " + str(len(body)).encode() + b"\r\n\r\n")
    sys.stdout.buffer.write(body)
    sys.stdout.buffer.flush()

while True:
    msg = read_message()
    if msg is None:
        break
    if "id" in msg and msg.get("method") == "initialize":
        write_message({"jsonrpc": "2.0", "id": msg["id"], "result": {"capabilities": {}}})
    elif "id" in msg and msg.get("method") == "shutdown":
        write_message({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    elif msg.get("method") == "exit":
        break
    elif msg.get("method") == "ping":
        write_message({"jsonrpc": "2.0", "method": "pong", "params": msg.get("params")})
    elif msg.get("method") == "ask":
        # Server -> client request; once the client answers, echo the
        # answer back as a notification so the test can observe it.
        write_message({"jsonrpc": "2.0", "id": 999, "method": "client/ask", "params": {}})
    elif "id" in msg and "method" not in msg:
        write_message({"jsonrpc": "2.0", "method": "answered", "params": msg.get("result")})
"#;
        SpawnConfig {
            command: "python3".into(),
            args: vec!["-c".into(), script.to_string()],
            cwd: None,
        }
    }

    #[tokio::test]
    async fn initialize_round_trip() {
        let proxy = LspProxy::spawn(fake_server_cfg()).expect("spawn");
        let result = timeout(
            Duration::from_secs(5),
            proxy.request("initialize", json!({})),
        )
        .await
        .expect("timely")
        .expect("ok");
        assert!(result.get("capabilities").is_some());
    }

    #[tokio::test]
    async fn notification_emitted_to_event_stream() {
        let proxy = LspProxy::spawn(fake_server_cfg()).expect("spawn");
        let mut events = proxy.events();
        // Initialize first so the proxy is in a known state.
        proxy.request("initialize", json!({})).await.unwrap();
        // Send a "ping" notification — server replies with a "pong"
        // notification we should receive on the event channel.
        proxy.notify("ping", json!({"hi": 1})).await.unwrap();
        let evt = timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("timely")
            .expect("ok");
        match evt {
            ServerEvent::Notification { method, params } => {
                assert_eq!(method, "pong");
                assert_eq!(params, json!({"hi": 1}));
            }
            other => panic!("expected Notification, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn respond_answers_server_request() {
        let proxy = LspProxy::spawn(fake_server_cfg()).expect("spawn");
        let mut events = proxy.events();
        proxy.request("initialize", json!({})).await.unwrap();
        // Ask the server to issue a request *of* the client.
        proxy.notify("ask", json!({})).await.unwrap();
        let req = timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("timely")
            .expect("ok");
        let (id, method) = match req {
            ServerEvent::Request { id, method, .. } => (id, method),
            other => panic!("expected Request, got {other:?}"),
        };
        assert_eq!(method, "client/ask");
        proxy.respond(id, json!({"answer": 42})).await.unwrap();
        // The fake server echoes our response back as an `answered`
        // notification carrying the result payload.
        let evt = timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("timely")
            .expect("ok");
        match evt {
            ServerEvent::Notification { method, params } => {
                assert_eq!(method, "answered");
                assert_eq!(params, json!({"answer": 42}));
            }
            other => panic!("expected Notification, got {other:?}"),
        }
    }
}
