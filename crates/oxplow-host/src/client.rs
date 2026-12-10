//! The host as the Mac app uses it. The app's host is a child of the app,
//! as a daemon is a child of the host: the app starts its own
//! ([`start_own_host`], `serve --for-app`) with a token made for this run,
//! and the host's stdin is its lifeline, so it ends when the app quits,
//! crashes or is killed, every device's projects with it. The app never
//! finds, adopts or shares a host. A window holds its project while it is
//! open ([`HostClient::open`], [`HostClient::release`]) and drives the
//! project's daemon at `<host>/p/<id>` with the token. See `.context/host.md`
//! "The Mac app".

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

use crate::host::{DaemonState, ProjectView};
use crate::registry::Project;

/// How long the app's host gets to say where it listens: past the wait for
/// the previous host's lock (`serve` waits up to 15 s for it after a quit).
pub const HOST_START_TIMEOUT: Duration = Duration::from_secs(30);
/// How long an open waits for the project's daemon: past the daemon's own
/// boot timeout, plus the boots queued before it (one at a time).
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(180);
const POLL: Duration = Duration::from_millis(100);
/// The host's last stderr lines kept for an error that says why it ended.
const STDERR_KEPT: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("the host did not start: {0}")]
    NoHost(String),
    /// The host does not know this token: the device was removed there.
    #[error("the host refused this device's token")]
    Unauthorized,
    #[error("{0}")]
    Refused(String),
    #[error("the backend for {name} did not start{}", .reason.as_deref().map(|r| format!(": {r}")).unwrap_or_default())]
    Crashed {
        name: String,
        reason: Option<String>,
    },
    #[error("the backend for {0} is still not running after {1:?}")]
    Slow(String, Duration),
    #[error("the host could not be reached: {0}")]
    Http(#[from] reqwest::Error),
    /// The person must answer this before the project opens
    /// ([`HostClient::open_answering`]).
    #[error("{}", .0.text)]
    Ask(Box<oxplow_config::local_state::Question>),
}

/// A project the app opened: its id and the base its window drives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedProject {
    pub id: String,
    pub name: String,
    /// `<host>/p/<id>`: the daemon's routes, through the host.
    pub base: String,
}

/// One host, reached with the app's token.
#[derive(Clone)]
pub struct HostClient {
    base: String,
    token: String,
    http: reqwest::Client,
}

/// The app's own host: the child process and its lifeline. Dropping it
/// closes the lifeline, and the host ends (it does not wait for that).
pub struct OwnHost {
    pub client: HostClient,
    _lifeline: ChildStdin,
    child: Child,
}

impl OwnHost {
    /// Whether the host has ended (it crashed: every project with it).
    pub fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
}

/// The `oxplow-host` beside the running executable: the app bundle's
/// sidecar, or `target/<profile>/oxplow-host` in a checkout.
pub fn binary_beside_exe() -> PathBuf {
    let name = if cfg!(windows) {
        "oxplow-host.exe"
    } else {
        "oxplow-host"
    };
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Start `host` (a command for the `oxplow-host` binary, usually
/// [`binary_beside_exe`]) as the app's host (`serve --for-app`, loopback
/// only) with a token made for this run on stdin, and wait for its
/// `listening on` line. It inherits the environment, so it serves the app's
/// `OXPLOW_HOME`. A host that cannot start (another host has the home) ends,
/// and its last stderr lines are the error. **Blocking.**
/// `extra` are more `serve` flags (the app's own `--device-port`).
pub fn start_own_host(mut host: Command, extra: &[String]) -> Result<OwnHost, ClientError> {
    let token = new_token();
    let program = PathBuf::from(host.get_program());
    let no_host = |e: std::io::Error| ClientError::NoHost(format!("{}: {e}", program.display()));
    let mut child = host
        .args([
            "serve",
            "--bind",
            "127.0.0.1:0",
            "--token-stdin",
            "--for-app",
        ])
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(no_host)?;
    let mut lifeline = child.stdin.take().expect("stdin was piped");
    writeln!(lifeline, "{token}").map_err(no_host)?;
    lifeline.flush().map_err(no_host)?;

    let (said, heard) = std::sync::mpsc::channel::<String>();
    let stdout = child.stdout.take().expect("stdout was piped");
    std::thread::Builder::new()
        .name("oxplow-host-stdout".into())
        .spawn(move || {
            // The first line says where it listens; the rest is drained so
            // the host never blocks on a full pipe.
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(url) = line.strip_prefix("oxplow-host listening on ") {
                    let _ = said.send(url.trim().to_string());
                }
            }
        })
        .map_err(no_host)?;
    let last_errors = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    let kept = last_errors.clone();
    let stderr = child.stderr.take().expect("stderr was piped");
    std::thread::Builder::new()
        .name("oxplow-host-stderr".into())
        .spawn(move || {
            // Passed on as it comes (the host's log is also in its file).
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("{line}");
                let mut kept = kept.lock().unwrap_or_else(|e| e.into_inner());
                if kept.len() == STDERR_KEPT {
                    kept.pop_front();
                }
                kept.push_back(line);
            }
        })
        .map_err(no_host)?;

    let started = Instant::now();
    loop {
        if let Ok(base) = heard.recv_timeout(POLL) {
            return Ok(OwnHost {
                client: HostClient::new(&base, &token),
                _lifeline: lifeline,
                child,
            });
        }
        let ended = child.try_wait().ok().flatten();
        if ended.is_some() || started.elapsed() >= HOST_START_TIMEOUT {
            if ended.is_none() {
                let _ = child.kill();
            }
            // Let the stderr reader take the last lines.
            std::thread::sleep(POLL);
            let said: Vec<String> = last_errors
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect();
            return Err(ClientError::NoHost(match ended {
                Some(status) if !said.is_empty() => {
                    format!("it ended ({status}): {}", said.join(" "))
                }
                Some(status) => format!("it ended ({status}); see logs/host.*.log"),
                None => format!("it said nothing in {HOST_START_TIMEOUT:?}; see logs/host.*.log"),
            }));
        }
    }
}

fn new_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

impl HostClient {
    pub fn new(base: &str, token: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(2))
                .timeout(Duration::from_secs(10))
                .build()
                .expect("an HTTP client"),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// The token a window sends to the host (until pairing gives the app its
    /// own device token).
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Open `dir` for `device`: register it, hold it, and wait until its
    /// daemon runs. A daemon that does not start is let go of again.
    pub async fn open(&self, dir: &Path, device: &str) -> Result<OpenedProject, ClientError> {
        self.open_with(device, serde_json::json!({ "path": dir }))
            .await
    }

    /// [`open`](Self::open) with the person's answer to the question an
    /// earlier open was refused with ([`ClientError::Ask`]).
    pub async fn open_answering(
        &self,
        dir: &Path,
        device: &str,
        asked: &oxplow_config::local_state::Question,
        answer: oxplow_config::local_state::Answer,
    ) -> Result<OpenedProject, ClientError> {
        let body = serde_json::json!({
            "path": dir,
            "answer": { "question": asked, "answer": answer },
        });
        self.open_with(device, body).await
    }

    async fn open_with(
        &self,
        device: &str,
        body: serde_json::Value,
    ) -> Result<OpenedProject, ClientError> {
        let project: Project = self
            .send(self.http.post(self.url("/host/projects")).json(&body))
            .await?
            .json()
            .await?;
        self.open_held(&project.id, device).await
    }

    /// Hold the registered project `id` for `device` (a paired device's own:
    /// the host makes it so) and wait until its daemon runs. One that does not
    /// start is let go of again.
    pub async fn open_held(&self, id: &str, device: &str) -> Result<OpenedProject, ClientError> {
        self.hold(device, id).await?;
        let started = Instant::now();
        loop {
            let view = match self.project(id).await {
                Ok(view) => view,
                Err(e) => {
                    // The host failed while it was awaited: no hold stays.
                    let _ = self.release(id, device).await;
                    return Err(e);
                }
            };
            match view.state {
                DaemonState::Running => {
                    return Ok(OpenedProject {
                        base: format!("{}/p/{}", self.base, view.id),
                        id: view.id,
                        name: view.name,
                    })
                }
                DaemonState::Crashed { message, .. } => {
                    let _ = self.release(id, device).await;
                    return Err(ClientError::Crashed {
                        name: view.name,
                        reason: message,
                    });
                }
                _ if started.elapsed() >= OPEN_TIMEOUT => {
                    let _ = self.release(id, device).await;
                    return Err(ClientError::Slow(view.name, OPEN_TIMEOUT));
                }
                _ => tokio::time::sleep(POLL).await,
            }
        }
    }

    /// As a paired device: hold `id` (its daemon starts).
    pub async fn hold_project(&self, id: &str) -> Result<(), ClientError> {
        self.hold("", id).await
    }

    /// The host's projects, as this caller sees them (`held_by_you` for a
    /// device).
    pub async fn projects(&self) -> Result<Vec<serde_json::Value>, ClientError> {
        Ok(self
            .send(self.http.get(self.url("/host/projects")))
            .await?
            .json()
            .await?)
    }

    /// The host's version (`/host/status`).
    pub async fn version(&self) -> Result<String, ClientError> {
        let status: serde_json::Value = self
            .send(self.http.get(self.url("/host/status")))
            .await?
            .json()
            .await?;
        Ok(status["version"].as_str().unwrap_or_default().to_string())
    }

    pub(crate) async fn delete_me(&self) -> Result<(), ClientError> {
        self.send(self.http.delete(self.url("/host/me"))).await?;
        Ok(())
    }

    /// Pair the device that shows `code` (the owner typed it).
    pub async fn approve_pairing(
        &self,
        code: &str,
    ) -> Result<crate::devices::PairedDevice, ClientError> {
        Ok(self
            .send(
                self.http
                    .post(self.url("/host/pair/approve"))
                    .json(&serde_json::json!({ "code": code })),
            )
            .await?
            .json()
            .await?)
    }

    pub async fn devices(&self) -> Result<Vec<crate::devices::PairedDevice>, ClientError> {
        Ok(self
            .send(self.http.get(self.url("/host/devices")))
            .await?
            .json()
            .await?)
    }

    pub async fn rename_device(
        &self,
        id: &str,
        name: &str,
    ) -> Result<crate::devices::PairedDevice, ClientError> {
        Ok(self
            .send(
                self.http
                    .patch(self.url(&format!("/host/devices/{id}")))
                    .json(&serde_json::json!({ "name": name })),
            )
            .await?
            .json()
            .await?)
    }

    /// Forget a paired device: its token stops working, its holds go and its
    /// pages ask to pair again.
    pub async fn remove_device(&self, id: &str) -> Result<(), ClientError> {
        self.send(self.http.delete(self.url(&format!("/host/devices/{id}"))))
            .await?;
        Ok(())
    }

    /// The devices with an open window on this host now.
    pub async fn connected(&self) -> Result<Vec<crate::access::Connected>, ClientError> {
        Ok(self.status_parts().await?.0)
    }

    /// Who has a window open now, and where other devices reach this host
    /// (or why they cannot).
    pub async fn status_parts(
        &self,
    ) -> Result<(Vec<crate::access::Connected>, crate::access::PublicListener), ClientError> {
        let status: serde_json::Value = self
            .send(self.http.get(self.url("/host/status")))
            .await?
            .json()
            .await?;
        Ok((
            serde_json::from_value(status["connected"].clone()).unwrap_or_default(),
            serde_json::from_value(status["public"].clone()).unwrap_or_default(),
        ))
    }

    /// `device` lets go of `project`: the last release stops its daemon.
    pub async fn release(&self, project: &str, device: &str) -> Result<(), ClientError> {
        self.send(
            self.http
                .delete(self.url("/host/holds"))
                .json(&serde_json::json!({ "device": device, "project": project })),
        )
        .await?;
        Ok(())
    }

    async fn hold(&self, device: &str, project: &str) -> Result<(), ClientError> {
        self.send(
            self.http
                .post(self.url("/host/holds"))
                .json(&serde_json::json!({ "device": device, "project": project })),
        )
        .await?;
        Ok(())
    }

    async fn project(&self, id: &str) -> Result<ProjectView, ClientError> {
        let projects: Vec<ProjectView> = self
            .send(self.http.get(self.url("/host/projects")))
            .await?
            .json()
            .await?;
        projects
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| ClientError::Refused(format!("the host lost the project {id}")))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// Send with the token; an answer that is not a success is `Refused`
    /// with the host's own words.
    async fn send(&self, req: reqwest::RequestBuilder) -> Result<reqwest::Response, ClientError> {
        let res = req.bearer_auth(&self.token).send().await?;
        if res.status().is_success() {
            return Ok(res);
        }
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        if status == reqwest::StatusCode::CONFLICT {
            #[derive(serde::Deserialize)]
            struct Asked {
                question: oxplow_config::local_state::Question,
            }
            if let Ok(asked) = serde_json::from_str::<Asked>(&text) {
                return Err(ClientError::Ask(Box::new(asked.question)));
            }
        }
        // The host says why in `error`; anything else as it came.
        let said = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|body| body["error"].as_str().map(str::to_owned));
        // Another's 401 (something in front of the host) says nothing of
        // the token.
        if status == reqwest::StatusCode::UNAUTHORIZED
            && said.as_deref() == Some(crate::api::UNAUTHORIZED)
        {
            return Err(ClientError::Unauthorized);
        }
        Err(ClientError::Refused(match said {
            Some(why) => why,
            None if text.is_empty() => status.to_string(),
            None => text,
        }))
    }
}

/// A device's ask to pair with a host: the code it shows for the owner to
/// type, and its secret request, which collects its key.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct PairAsk {
    pub request: String,
    pub code: String,
    pub expires_in: u64,
}

fn pairing_http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        // A collect waits for the owner (20 s at most).
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())
}

/// The host's words for a refusal.
async fn refusal(answer: reqwest::Response, otherwise: &str) -> String {
    let body: serde_json::Value = answer.json().await.unwrap_or_default();
    body["error"].as_str().unwrap_or(otherwise).to_string()
}

/// Ask the host at `origin` to pair this device, as `name` (a `kind`:
/// `desktop`, `tablet`, `phone`).
pub async fn ask_to_pair(origin: &str, name: &str, kind: &str) -> Result<PairAsk, String> {
    let answer = pairing_http()?
        .post(format!("{origin}/host/pair"))
        .json(&serde_json::json!({ "name": name, "kind": kind }))
        .send()
        .await
        .map_err(|e| format!("{origin} did not answer: {e}"))?;
    if !answer.status().is_success() {
        return Err(refusal(answer, "the host would not take the ask").await);
    }
    answer.json().await.map_err(|e| e.to_string())
}

/// Collect an ask: the device and its token once the owner approved it,
/// none while it still waits (after a while), an error once it ended.
pub async fn collect_pairing(
    origin: &str,
    request: &str,
) -> Result<Option<(crate::devices::PairedDevice, String)>, String> {
    let answer = pairing_http()?
        .get(format!("{origin}/host/pair/{request}"))
        .send()
        .await
        .map_err(|e| format!("{origin} did not answer: {e}"))?;
    if answer.status() == reqwest::StatusCode::ACCEPTED {
        return Ok(None);
    }
    if !answer.status().is_success() {
        return Err(refusal(answer, "the ask ended; ask again").await);
    }
    #[derive(serde::Deserialize)]
    struct Paired {
        device: crate::devices::PairedDevice,
        token: String,
    }
    let paired: Paired = answer.json().await.map_err(|e| e.to_string())?;
    Ok(Some((paired.device, paired.token)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::host::tests::{Fixture, RUNS};
    use std::sync::Arc;

    const TOKEN: &str = "app-token";

    /// A host for `fx`'s home in this process, as `serve` runs one.
    pub(crate) async fn run_host(fx: &Fixture, token: &str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(tokio::sync::Notify::new());
        let app = crate::web::app(crate::web::ServeConfig {
            host: fx.host.clone(),
            access: crate::access::Access::new(token.into(), fx.db.clone(), Default::default()),
            listener: crate::access::Listener::Loopback,
            ui_dir: None,
            allow_hosts: Default::default(),
            boot_wait: Duration::from_secs(5),
            client_beat: crate::web::CLIENT_BEAT,
            stop: stop.clone(),
            scheme: Default::default(),
            root_pem: Default::default(),
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move { stop.notified().await })
                .await;
        });
        url
    }

    /// A device asks and waits; the owner types the code it shows; the
    /// device collects its key. Then the owner's calls: the paired devices,
    /// a rename, a removal, and who is connected.
    #[tokio::test]
    async fn a_device_asks_the_owner_approves_and_keeps_the_devices() {
        let fx = Fixture::new(RUNS);
        let url = run_host(&fx, TOKEN).await;
        let client = HostClient::new(&url, TOKEN);
        let ask = ask_to_pair(&url, "Tab", "tablet").await.unwrap();
        assert_eq!(ask.code.len(), 9, "{}", ask.code);
        assert!(ask.expires_in > 500, "{}", ask.expires_in);
        let wrong = client.approve_pairing("AAAA-AAAA").await.unwrap_err();
        assert!(
            wrong.to_string().contains("no device is waiting"),
            "{wrong}"
        );
        let approved = client.approve_pairing(&ask.code).await.unwrap();
        assert_eq!(approved.name, "Tab");
        let (device, token) = collect_pairing(&url, &ask.request).await.unwrap().unwrap();
        assert_eq!(device, approved);
        assert!(!token.is_empty());
        assert!(collect_pairing(&url, &ask.request).await.is_err(), "once");
        let id = device.id.as_str();
        assert_eq!(client.devices().await.unwrap()[0].name, "Tab");
        assert_eq!(
            client.rename_device(id, "Kitchen").await.unwrap().name,
            "Kitchen"
        );
        assert!(
            client.connected().await.unwrap().is_empty(),
            "no window open"
        );
        client.remove_device(id).await.unwrap();
        assert!(client.devices().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn opening_a_folder_holds_it_until_its_daemon_runs_and_releasing_lets_go() {
        let fx = Fixture::new(RUNS);
        let url = run_host(&fx, TOKEN).await;
        let dir = fx.dir.path().join("alpha");
        std::fs::create_dir_all(dir.join(".oxplow")).unwrap();
        std::fs::write(dir.join(".oxplow/project.yaml"), "").unwrap();
        let client = HostClient::new(&url, TOKEN);

        let opened = client.open(&dir, "dev-mac").await.unwrap();
        assert_eq!(opened.name, "alpha");
        assert_eq!(opened.base, format!("{url}/p/{}", opened.id));
        assert_eq!(fx.state(&opened.id), DaemonState::Running);

        client.release(&opened.id, "dev-mac").await.unwrap();
        assert!(fx.host.holds().is_empty());
    }

    #[tokio::test]
    async fn a_daemon_that_does_not_start_is_said_and_let_go_of() {
        let fx = Fixture::new("echo 'cannot take the project lock' >&2; exit 3");
        let url = run_host(&fx, TOKEN).await;
        let dir = fx.dir.path().join("alpha");
        std::fs::create_dir_all(dir.join(".oxplow")).unwrap();
        std::fs::write(dir.join(".oxplow/project.yaml"), "").unwrap();
        let err = HostClient::new(&url, TOKEN)
            .open(&dir, "dev-mac")
            .await
            .err()
            .unwrap();
        assert!(matches!(err, ClientError::Crashed { .. }), "{err}");
        assert!(err.to_string().contains("alpha"), "{err}");
        assert!(fx.host.holds().is_empty(), "the hold went with it");
    }

    /// A host that fails while its daemon is awaited doesn't leave the hold
    /// behind: the open that errors lets go of it.
    #[tokio::test]
    async fn an_open_that_fails_while_waiting_lets_go_of_its_hold() {
        use axum::{routing::get, Router};
        let released = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = released.clone();
        let app = Router::new()
            .route(
                "/host/holds",
                axum::routing::post(|| async { "{}" }).delete(move || {
                    let count = count.clone();
                    async move {
                        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        "{}"
                    }
                }),
            )
            .route(
                "/host/projects",
                get(|| async { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "down") }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let err = HostClient::new(&url, TOKEN)
            .open_held("p1", "dev-mac")
            .await
            .err()
            .unwrap();
        assert!(!err.to_string().is_empty());
        assert_eq!(released.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_folder_that_is_not_a_project_is_refused_with_the_hosts_words() {
        let fx = Fixture::new(RUNS);
        let url = run_host(&fx, TOKEN).await;
        let err = HostClient::new(&url, TOKEN)
            .open(fx.dir.path(), "dev-mac")
            .await
            .err()
            .unwrap();
        assert!(err.to_string().contains("not an oxplow project"), "{err}");
    }
}
