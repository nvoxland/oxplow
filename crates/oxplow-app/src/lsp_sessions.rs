//! LSP session manager.
//!
//! Owns every language-server process: one `LspProxy` per
//! `(stream, language)`, shared by the renderer (via the `lsp_request`
//! / `lsp_notify` RPCs) and the MCP tools. Initialization is lazy:
//! the first request for a pair spawns the server and runs the LSP
//! `initialize` handshake with real client capabilities.
//!
//! Beyond caching, the manager:
//!   - pumps server-originated messages: notifications are re-emitted
//!     as [`LspSessionEvent::ServerNotification`] on a broadcast the
//!     transports forward to the renderer; server→client *requests*
//!     (`workspace/configuration`, `window/workDoneProgress/create`,
//!     …) are auto-answered so servers like rust-analyzer don't stall;
//!   - mirrors open documents (`didOpen`/`didChange`/`didClose`
//!     full-text sync) so a crashed or restarted server can be
//!     respawned with every open buffer replayed;
//!   - surfaces lifecycle transitions as
//!     [`LspSessionEvent::SessionStatus`].
//!
//! Session lookup uses the `oxplow.lsp.servers` setting first, then the
//! Mason-installed registry; if neither matches, the error message is
//! self-describing (suggests the Mason package to install).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use specta::Type;
use thiserror::Error;
use tokio::sync::{broadcast, Mutex};
use tracing::{info, warn};

use oxplow_config::{LspServerConfig, OxplowConfig};
use oxplow_lsp::{LspError, LspProxy, ServerEvent, SpawnConfig};

#[derive(Debug, Error)]
pub enum LspSessionError {
    /// No server for `language`; `suggestion` is the Mason package its
    /// language's extension names.
    #[error("{}", no_config_message(.language, .suggestion.as_deref()))]
    NoConfig {
        language: String,
        suggestion: Option<String>,
    },
    #[error("lsp: {0}")]
    Lsp(#[from] LspError),
    #[error("lsp not initialized for language `{0}`")]
    NotInitialized(String),
    /// The server for `language` keeps dying: not started again until
    /// `retry_in` has passed (a person's restart starts it at once).
    #[error("the `{language}` language server keeps stopping; trying again in {}s", .retry_in.as_secs().max(1))]
    BackingOff {
        language: String,
        retry_in: Duration,
    },
}

/// How soon a server that died is started again: the first retry at once,
/// then `base`, twice that, … up to `cap`. It starts afresh once a server has
/// stayed up for `stable`.
#[derive(Clone, Copy)]
struct Backoff {
    base: Duration,
    cap: Duration,
    stable: Duration,
}

impl Backoff {
    const DEFAULT: Backoff = Backoff {
        base: Duration::from_secs(1),
        cap: Duration::from_secs(60),
        stable: Duration::from_secs(60),
    };

    fn delay(&self, failures: u32) -> Duration {
        match failures {
            0 | 1 => Duration::ZERO,
            n => self
                .base
                .saturating_mul(1u32.checked_shl(n - 2).unwrap_or(u32::MAX))
                .min(self.cap),
        }
    }
}

/// A key's run of failed starts and exits.
struct Failures {
    count: u32,
    last: std::time::Instant,
}

/// Count one failure of `key`'s server, which had been up for `lived`.
fn record_failure(
    failures: &std::sync::Mutex<HashMap<SessionKey, Failures>>,
    backoff: &Backoff,
    key: &SessionKey,
    lived: Duration,
) {
    let mut map = failures.lock().expect("failures mutex");
    let entry = map.entry(key.clone()).or_insert(Failures {
        count: 0,
        last: std::time::Instant::now(),
    });
    entry.count = if lived >= backoff.stable {
        1
    } else {
        entry.count + 1
    };
    entry.last = std::time::Instant::now();
}

/// Takes a key out of `spawning` when its start ends, however it ends.
struct Unregister<'a> {
    spawning: &'a std::sync::Mutex<HashMap<SessionKey, Arc<LspProxy>>>,
    key: &'a SessionKey,
}

impl Drop for Unregister<'_> {
    fn drop(&mut self) {
        self.spawning
            .lock()
            .expect("spawning mutex")
            .remove(self.key);
    }
}

/// How long a server gets to answer `initialize`.
const INIT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a server killed by `restart` gets to leave on its own.
const RESTART_GRACE: Duration = Duration::from_secs(1);

fn no_config_message(language: &str, suggestion: Option<&str>) -> String {
    match suggestion {
        Some(pkg) => format!(
            "no language server configured for `{language}` — install one via \
             the `oxplow.lsp.install_server` command (a person approves it; suggested Mason \
             package: \"{pkg}\") or add an \
             entry to the oxplow.lsp.servers setting"
        ),
        None => format!(
            "no language server configured for `{language}` — install one via \
             the `oxplow.lsp.install_server` command (see mason-registry for package names) or add \
             an entry to the oxplow.lsp.servers setting"
        ),
    }
}

#[derive(Clone, Eq, PartialEq, Hash, Debug)]
struct SessionKey {
    stream_id: String,
    language: String,
}

/// Lifecycle + server-originated traffic, broadcast to the renderer
/// over the `lsp:event` channel (Tauri emit / daemon `/events` frame).
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum LspSessionEvent {
    /// A notification the server sent (publishDiagnostics,
    /// window/showMessage, $/progress, …). Forwarded verbatim.
    ServerNotification {
        stream_id: String,
        language: String,
        method: String,
        params: Value,
    },
    /// Session lifecycle transition.
    SessionStatus {
        stream_id: String,
        language: String,
        status: LspSessionStatus,
        message: Option<String>,
    },
    /// Server-initiated `workspace/applyEdit`. The renderer applies the
    /// edit and answers via the `respond_lsp_apply_edit` RPC (token
    /// correlates); if no answer arrives within the manager's timeout,
    /// the server is unblocked with `applied: false`.
    ApplyEditRequest {
        stream_id: String,
        language: String,
        token: u32,
        label: Option<String>,
        edit: Value,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LspSessionStatus {
    Ready,
    Crashed,
    Restarted,
    Stopped,
}

/// Where a server config came from, for the settings UI.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LspServerSource {
    Yaml,
    Installed,
}

/// One row of `list_servers()` — everything the settings page and the
/// agent need to reason about a configured server.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LspServerListing {
    pub language_id: String,
    pub extensions: Vec<String>,
    pub command: String,
    pub args: Vec<String>,
    pub source: LspServerSource,
    /// Mason package name when `source == Installed`.
    pub package_name: Option<String>,
    /// Installed package version when `source == Installed`.
    pub version: Option<String>,
    pub binary_exists: bool,
    /// Stream ids with a live session for this language.
    pub running_streams: Vec<String>,
    /// `completionProvider.triggerCharacters` from a running session's
    /// server capabilities, when one exists.
    pub completion_trigger_characters: Option<Vec<String>>,
}

/// Runtime registry of language servers installed via the Mason
/// installer. These layer on top of `.oxplow/project.yaml`'s `lspServers` —
/// installer-installed servers are picked up only when no yaml entry
/// matches the language.
#[derive(Clone, Default)]
pub struct InstalledServers {
    inner: Arc<std::sync::RwLock<Vec<InstalledServerEntry>>>,
}

/// An installed server registration: the spawn config plus the Mason
/// package identity it came from (needed for remove + the settings UI).
#[derive(Clone, Debug)]
pub struct InstalledServerEntry {
    pub config: LspServerConfig,
    pub package: String,
    pub version: String,
}

impl InstalledServers {
    pub fn register(&self, cfg: LspServerConfig, package: &str, version: &str) {
        if let Ok(mut g) = self.inner.write() {
            g.retain(|c| c.config.language_id != cfg.language_id);
            g.push(InstalledServerEntry {
                config: cfg,
                package: package.to_string(),
                version: version.to_string(),
            });
        }
    }

    /// Drop every registration that came from `package`.
    pub fn unregister_package(&self, package: &str) {
        if let Ok(mut g) = self.inner.write() {
            g.retain(|c| c.package != package);
        }
    }

    pub fn list(&self) -> Vec<InstalledServerEntry> {
        self.inner.read().map(|g| g.clone()).unwrap_or_default()
    }

    fn find(&self, language: &str) -> Option<LspServerConfig> {
        self.inner
            .read()
            .ok()?
            .iter()
            .find(|s| s.config.language_id == language)
            .map(|s| s.config.clone())
    }
}

/// Mirrored open document, used to replay `didOpen` after a server
/// crash or restart. Full-text sync only.
#[derive(Clone, Debug)]
struct MirrorDoc {
    language_id: String,
    version: i64,
    text: String,
}

struct SessionEntry {
    proxy: Arc<LspProxy>,
    server_capabilities: Value,
    generation: u64,
}

/// A server-initiated `workspace/applyEdit` awaiting the renderer's
/// verdict. Removed by `respond_apply_edit` or the timeout fallback —
/// whichever wins answers the server; the loser is a no-op.
struct PendingApplyEdit {
    proxy: std::sync::Weak<LspProxy>,
    id: Value,
}

/// How long the renderer gets to answer a forwarded `workspace/applyEdit`
/// before the manager unblocks the server with `applied: false`.
const APPLY_EDIT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct LspSessionManager {
    config: Arc<std::sync::RwLock<OxplowConfig>>,
    installed: InstalledServers,
    sessions: Arc<Mutex<HashMap<SessionKey, SessionEntry>>>,
    /// One lock per key, held while its server starts: a second caller
    /// waits for it (and finds it), and ending a stream's servers waits
    /// for one that is starting, so none outlives the end.
    starting: Arc<std::sync::Mutex<HashMap<SessionKey, Arc<Mutex<()>>>>>,
    failures: Arc<std::sync::Mutex<HashMap<SessionKey, Failures>>>,
    backoff: Backoff,
    /// A server spawned and not yet in `sessions`: ending its stream kills
    /// it, so a start that hangs holds nothing up.
    spawning: Arc<std::sync::Mutex<HashMap<SessionKey, Arc<LspProxy>>>>,
    init_timeout: Duration,
    docs: Arc<std::sync::Mutex<HashMap<SessionKey, HashMap<String, MirrorDoc>>>>,
    events: broadcast::Sender<LspSessionEvent>,
    next_generation: Arc<std::sync::atomic::AtomicU64>,
    pending_apply_edits: Arc<Mutex<HashMap<u32, PendingApplyEdit>>>,
    next_apply_edit_token: Arc<std::sync::atomic::AtomicU32>,
    apply_edit_timeout: Duration,
    /// The languages the enabled extensions declare: what an installed
    /// server (no configured `extensions`) covers, and the server to
    /// suggest when none is set up.
    languages: crate::extension::language_set::LanguagesHandle,
}

impl LspSessionManager {
    pub fn new(
        config: Arc<std::sync::RwLock<OxplowConfig>>,
        languages: crate::extension::language_set::LanguagesHandle,
    ) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            languages,
            config,
            installed: InstalledServers::default(),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            starting: Arc::new(std::sync::Mutex::new(HashMap::new())),
            failures: Arc::new(std::sync::Mutex::new(HashMap::new())),
            backoff: Backoff::DEFAULT,
            spawning: Arc::new(std::sync::Mutex::new(HashMap::new())),
            init_timeout: INIT_TIMEOUT,
            docs: Arc::new(std::sync::Mutex::new(HashMap::new())),
            events,
            next_generation: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            pending_apply_edits: Arc::new(Mutex::new(HashMap::new())),
            next_apply_edit_token: Arc::new(std::sync::atomic::AtomicU32::new(1)),
            apply_edit_timeout: APPLY_EDIT_TIMEOUT,
        }
    }

    /// Test seam: shrink the applyEdit answer window so timeout-path
    /// tests don't wait the real 15s.
    #[doc(hidden)]
    pub fn set_apply_edit_timeout_for_tests(&mut self, timeout: Duration) {
        self.apply_edit_timeout = timeout;
    }

    /// Test seam: serve `config` as a language's server.
    #[cfg(test)]
    pub fn install_for_tests(&self, config: LspServerConfig) {
        self.config.write().unwrap().lsp_servers.push(config);
    }

    /// Test seam: shorten the wait for `initialize`.
    #[doc(hidden)]
    pub fn set_init_timeout_for_tests(&mut self, timeout: Duration) {
        self.init_timeout = timeout;
    }

    /// Test seam: shrink the restart backoff.
    #[doc(hidden)]
    pub fn set_backoff_for_tests(&mut self, base: Duration, cap: Duration) {
        self.backoff.base = base;
        self.backoff.cap = cap;
    }

    /// Err when `key`'s server died too often too lately to start again.
    fn check_backoff(&self, key: &SessionKey) -> Result<(), LspSessionError> {
        let map = self.failures.lock().expect("failures mutex");
        let Some(f) = map.get(key) else { return Ok(()) };
        let wait = self.backoff.delay(f.count);
        let left = wait.saturating_sub(f.last.elapsed());
        if left.is_zero() {
            Ok(())
        } else {
            Err(LspSessionError::BackingOff {
                language: key.language.clone(),
                retry_in: left,
            })
        }
    }

    pub fn installed_servers(&self) -> &InstalledServers {
        &self.installed
    }

    /// Subscribe to session lifecycle + server notification events.
    pub fn subscribe(&self) -> broadcast::Receiver<LspSessionEvent> {
        self.events.subscribe()
    }

    /// Test seam: inject an event onto the broadcast as if a session
    /// pump produced it (transport tests don't want a real server).
    #[doc(hidden)]
    pub fn emit_event_for_tests(&self, event: LspSessionEvent) {
        let _ = self.events.send(event);
    }

    /// The Mason package suggested for a language's server, from the
    /// extension that declares the language.
    pub fn mason_suggestion(&self, language: &str) -> Option<String> {
        let current = self.languages.current();
        match current.mason_suggestion(language) {
            Some(package) => Some(package.to_string()),
            // A shipped pack that is off still names its server.
            None => crate::extension::language_set::shipped_once()
                .mason_suggestion(language)
                .map(str::to_string),
        }
    }

    /// The languages the enabled extensions declare.
    pub fn languages(&self) -> std::sync::Arc<oxplow_code_metrics::Languages> {
        self.languages.current()
    }

    /// The error for a language with no server.
    pub fn no_config(&self, language: &str) -> LspSessionError {
        LspSessionError::NoConfig {
            language: language.to_string(),
            suggestion: self.mason_suggestion(language),
        }
    }

    /// The files a server covers: its configured `extensions`, else (an
    /// installed server has none) its language's.
    fn covered_extensions(&self, c: &LspServerConfig) -> Vec<String> {
        if !c.extensions.is_empty() {
            return c.extensions.clone();
        }
        // An installed server serves its language whether or not the pack
        // that analyses it is on: a language only a shipped pack that is
        // off declares still names its files.
        let enabled = self.languages.current().lsp_extensions(&c.language_id);
        if enabled.is_empty() {
            crate::extension::language_set::shipped_once().lsp_extensions(&c.language_id)
        } else {
            enabled
        }
    }

    /// The configured (or installed) language whose extensions cover
    /// `path`, if any.
    pub fn language_for_path(&self, path: &str) -> Option<String> {
        let ext = std::path::Path::new(path)
            .extension()?
            .to_str()?
            .to_string();
        let covers = |c: &LspServerConfig| {
            self.covered_extensions(c)
                .iter()
                .any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&ext))
        };
        if let Ok(cfg) = self.config.read() {
            if let Some(s) = cfg.lsp_servers.iter().find(|s| covers(s)) {
                return Some(s.language_id.clone());
            }
        }
        self.installed
            .list()
            .into_iter()
            .find(|e| covers(&e.config))
            .map(|e| e.config.language_id)
    }

    fn find_server_config(&self, language: &str) -> Option<LspServerConfig> {
        if let Ok(cfg) = self.config.read() {
            if let Some(s) = cfg.lsp_servers.iter().find(|s| s.language_id == language) {
                return Some(s.clone());
            }
        }
        self.installed.find(language)
    }

    /// Whether `(stream_id, language)` has a server running — what a
    /// collector checks, since it never starts one.
    pub async fn is_running(&self, stream_id: &str, language: &str) -> bool {
        self.sessions.lock().await.contains_key(&SessionKey {
            stream_id: stream_id.to_string(),
            language: language.to_string(),
        })
    }

    /// Get or spawn the LspProxy for `(stream_id, language)`.
    pub async fn ensure(
        &self,
        stream_id: &str,
        language: &str,
        cwd: PathBuf,
    ) -> Result<Arc<LspProxy>, LspSessionError> {
        let key = SessionKey {
            stream_id: stream_id.to_string(),
            language: language.to_string(),
        };
        {
            let map = self.sessions.lock().await;
            if let Some(s) = map.get(&key) {
                return Ok(s.proxy.clone());
            }
        }
        let starting = self.starting_lock(&key);
        let _starting = starting.lock().await;
        {
            // Another caller may have started it while this one waited.
            let map = self.sessions.lock().await;
            if let Some(s) = map.get(&key) {
                return Ok(s.proxy.clone());
            }
        }
        let server_config = self
            .find_server_config(language)
            .ok_or_else(|| self.no_config(language))?;

        self.check_backoff(&key)?;
        let spawned = Self::spawn_server(server_config, &cwd).map(Arc::new);
        let arc = match spawned {
            Ok(arc) => arc,
            Err(e) => {
                record_failure(&self.failures, &self.backoff, &key, Duration::ZERO);
                return Err(e);
            }
        };
        // Ending the stream now kills it, whatever the handshake is doing.
        self.spawning
            .lock()
            .expect("spawning mutex")
            .insert(key.clone(), arc.clone());
        let _unregister = Unregister {
            spawning: &self.spawning,
            key: &key,
        };
        let server_capabilities =
            match Self::handshake(&arc, &cwd, language, self.init_timeout).await {
                Ok(capabilities) => capabilities,
                Err(e) => {
                    arc.kill();
                    record_failure(&self.failures, &self.backoff, &key, Duration::ZERO);
                    return Err(e);
                }
            };
        let generation = self
            .next_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.spawn_pump(key.clone(), &arc, generation);

        // Replay any mirrored documents (crash/restart recovery; no-op
        // on first spawn).
        let mirrored: Vec<(String, MirrorDoc)> = self
            .docs
            .lock()
            .expect("docs mutex")
            .get(&key)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        for (uri, doc) in mirrored {
            let _ = arc
                .notify(
                    "textDocument/didOpen",
                    json!({
                        "textDocument": {
                            "uri": uri,
                            "languageId": doc.language_id,
                            "version": doc.version,
                            "text": doc.text,
                        }
                    }),
                )
                .await;
        }

        let mut map = self.sessions.lock().await;
        map.insert(
            key.clone(),
            SessionEntry {
                proxy: arc.clone(),
                server_capabilities,
                generation,
            },
        );
        let _ = self.events.send(LspSessionEvent::SessionStatus {
            stream_id: key.stream_id.clone(),
            language: key.language.clone(),
            status: LspSessionStatus::Ready,
            message: None,
        });
        Ok(arc)
    }

    fn spawn_server(
        server_config: LspServerConfig,
        cwd: &Path,
    ) -> Result<LspProxy, LspSessionError> {
        Ok(LspProxy::spawn(SpawnConfig {
            command: server_config.command,
            args: server_config.args,
            cwd: Some(cwd.to_path_buf()),
        })?)
    }

    /// The LSP handshake: `initialize` (which may take `timeout`), then
    /// `initialized`. The server's capabilities.
    async fn handshake(
        proxy: &LspProxy,
        cwd: &Path,
        language: &str,
        timeout: Duration,
    ) -> Result<Value, LspSessionError> {
        let init = proxy
            .request_within(
                "initialize",
                json!({
                    "processId": std::process::id(),
                    "rootUri": file_uri(cwd),
                    "capabilities": client_capabilities(),
                    "workspaceFolders": [{
                        "uri": file_uri(cwd),
                        "name": "oxplow",
                    }],
                }),
                timeout,
            )
            .await?;
        info!(?language, "lsp initialized");
        proxy.notify("initialized", json!({})).await?;
        Ok(init.get("capabilities").cloned().unwrap_or(Value::Null))
    }

    fn starting_lock(&self, key: &SessionKey) -> Arc<Mutex<()>> {
        self.starting
            .lock()
            .expect("starting mutex")
            .entry(key.clone())
            .or_default()
            .clone()
    }

    /// Forward server-originated traffic for one session: notifications
    /// become broadcast events; server→client requests are auto-answered
    /// so the server never stalls waiting on a client we don't fully
    /// implement; `Closed` tears the session down (unless it was already
    /// intentionally replaced — generation mismatch).
    fn spawn_pump(&self, key: SessionKey, proxy: &Arc<LspProxy>, generation: u64) {
        let mut rx = proxy.events();
        let weak = Arc::downgrade(proxy);
        let sessions = self.sessions.clone();
        let events = self.events.clone();
        let pending = self.pending_apply_edits.clone();
        let next_token = self.next_apply_edit_token.clone();
        let apply_edit_timeout = self.apply_edit_timeout;
        let failures = self.failures.clone();
        let backoff = self.backoff;
        let up_since = std::time::Instant::now();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ServerEvent::Notification { method, params }) => {
                        let _ = events.send(LspSessionEvent::ServerNotification {
                            stream_id: key.stream_id.clone(),
                            language: key.language.clone(),
                            method,
                            params,
                        });
                    }
                    Ok(ServerEvent::Request { id, method, params }) => {
                        let Some(proxy) = weak.upgrade() else { break };
                        if method == "workspace/applyEdit" {
                            let token =
                                next_token.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            pending.lock().await.insert(
                                token,
                                PendingApplyEdit {
                                    proxy: Arc::downgrade(&proxy),
                                    id: id.clone(),
                                },
                            );
                            let sent = events.send(LspSessionEvent::ApplyEditRequest {
                                stream_id: key.stream_id.clone(),
                                language: key.language.clone(),
                                token,
                                label: params.get("label").and_then(Value::as_str).map(Into::into),
                                edit: params.get("edit").cloned().unwrap_or(Value::Null),
                            });
                            // No renderer subscribed (headless MCP-only
                            // run) → answer immediately; otherwise give
                            // the renderer a bounded window.
                            let wait = if sent.is_ok() {
                                apply_edit_timeout
                            } else {
                                Duration::ZERO
                            };
                            let pending = pending.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(wait).await;
                                let entry = pending.lock().await.remove(&token);
                                if let Some(entry) = entry {
                                    answer_apply_edit(
                                        entry,
                                        false,
                                        Some("editor did not respond".into()),
                                    )
                                    .await;
                                }
                            });
                            continue;
                        }
                        let result = auto_answer(&method, &params);
                        if let Err(e) = proxy.respond(id, result).await {
                            warn!(?e, method, "lsp auto-answer failed");
                        }
                    }
                    Ok(ServerEvent::Closed) => {
                        let mut map = sessions.lock().await;
                        let still_current = map
                            .get(&key)
                            .map(|s| s.generation == generation)
                            .unwrap_or(false);
                        if still_current {
                            map.remove(&key);
                            drop(map);
                            record_failure(&failures, &backoff, &key, up_since.elapsed());
                            warn!(
                                stream_id = key.stream_id,
                                language = key.language,
                                "lsp server exited unexpectedly"
                            );
                            let _ = events.send(LspSessionEvent::SessionStatus {
                                stream_id: key.stream_id.clone(),
                                language: key.language.clone(),
                                status: LspSessionStatus::Crashed,
                                message: Some("language server exited".into()),
                            });
                        }
                        break;
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        warn!(skipped = n, "lsp session pump lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    /// Answer a forwarded `workspace/applyEdit` (see
    /// [`LspSessionEvent::ApplyEditRequest`]). Late or duplicate
    /// answers — the timeout fallback already responded — are no-ops.
    pub async fn respond_apply_edit(
        &self,
        token: u32,
        applied: bool,
        failure_reason: Option<String>,
    ) -> Result<(), LspSessionError> {
        let entry = self.pending_apply_edits.lock().await.remove(&token);
        if let Some(entry) = entry {
            answer_apply_edit(entry, applied, failure_reason).await;
        }
        Ok(())
    }

    /// Issue a JSON-RPC request on the (lazily spawned) session.
    pub async fn request_session(
        &self,
        stream_id: &str,
        language: &str,
        cwd: PathBuf,
        method: &str,
        params: Value,
    ) -> Result<Value, LspSessionError> {
        let proxy = self.ensure(stream_id, language, cwd).await?;
        Ok(proxy.request(method, params).await?)
    }

    /// Send a JSON-RPC notification on the (lazily spawned) session.
    /// `textDocument/didOpen|didChange|didClose` are intercepted to
    /// keep the document mirror current before forwarding.
    pub async fn notify_session(
        &self,
        stream_id: &str,
        language: &str,
        cwd: PathBuf,
        method: &str,
        params: Value,
    ) -> Result<(), LspSessionError> {
        let key = SessionKey {
            stream_id: stream_id.to_string(),
            language: language.to_string(),
        };
        // The server first: a spawn replays the mirror as it was, and what
        // this call says follows it (so a file isn't opened twice and a
        // version never repeats). The mirror is kept even when no server
        // starts, for the one that does later.
        let ensured = self.ensure(stream_id, language, cwd).await;
        let send = self.update_mirror(&key, method, params);
        let proxy = ensured?;
        match send {
            Some((method, params)) => Ok(proxy.notify(&method, params).await?),
            None => Ok(()),
        }
    }

    /// The text an editor holds for the file at `path`, which is what the
    /// server for `language` answers about; `None` when none has it open.
    /// Compared as a path: two encoders spell one's URI differently.
    pub fn mirrored(&self, stream_id: &str, language: &str, path: &Path) -> Option<String> {
        let key = SessionKey {
            stream_id: stream_id.to_string(),
            language: language.to_string(),
        };
        let docs = self.docs.lock().expect("docs mutex");
        let at = |uri: &str| url::Url::parse(uri).ok()?.to_file_path().ok();
        docs.get(&key)?
            .iter()
            .find(|(uri, _)| at(uri).as_deref() == Some(path))
            .map(|(_, doc)| doc.text.clone())
    }

    /// Keep the mirror current and say what the server is to be sent: the
    /// call as it came, or `None` for one the server can't take. A change
    /// or close for a file it was never sent is dropped; opening a file it
    /// has already open sends its text as a change.
    fn update_mirror(
        &self,
        key: &SessionKey,
        method: &str,
        params: Value,
    ) -> Option<(String, Value)> {
        let uri = params
            .pointer("/textDocument/uri")
            .and_then(|u| u.as_str())
            .map(str::to_string);
        let Some(uri) = uri else {
            return Some((method.to_string(), params));
        };
        let mut docs = self.docs.lock().expect("docs mutex");
        match method {
            "textDocument/didOpen" => {
                let doc = MirrorDoc {
                    language_id: params
                        .pointer("/textDocument/languageId")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&key.language)
                        .to_string(),
                    version: params
                        .pointer("/textDocument/version")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(1),
                    text: params
                        .pointer("/textDocument/text")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                };
                let open = docs.entry(key.clone()).or_default();
                // An open of a file already open is a change, one version up
                // on what the server has: a client's own count (an editor
                // that opens it again at 1) must not take it back.
                let mut doc = doc;
                let had = open.get(&uri).map(|d| d.version);
                if let Some(had) = had {
                    doc.version = doc.version.max(had + 1);
                }
                let change = had.map(|_| {
                    json!({
                        "textDocument": {"uri": uri, "version": doc.version},
                        "contentChanges": [{"text": doc.text}],
                    })
                });
                open.insert(uri, doc);
                match change {
                    Some(change) => Some(("textDocument/didChange".to_string(), change)),
                    None => Some((method.to_string(), params)),
                }
            }
            "textDocument/didChange" => {
                // Full-text sync: the last content change wins.
                let text = params
                    .pointer("/contentChanges")
                    .and_then(|c| c.as_array())
                    .and_then(|a| a.last())
                    .and_then(|c| c.get("text"))
                    .and_then(|t| t.as_str());
                let version = params
                    .pointer("/textDocument/version")
                    .and_then(|v| v.as_i64());
                let doc = docs.get_mut(key)?.get_mut(&uri)?;
                if let Some(text) = text {
                    doc.text = text.to_string();
                }
                if let Some(v) = version {
                    doc.version = v;
                }
                Some((method.to_string(), params))
            }
            "textDocument/didClose" => {
                docs.get_mut(key)?.remove(&uri)?;
                Some((method.to_string(), params))
            }
            _ => Some((method.to_string(), params)),
        }
    }

    /// Tear down and respawn the session, replaying mirrored documents.
    pub async fn restart(
        &self,
        stream_id: &str,
        language: &str,
        cwd: PathBuf,
    ) -> Result<(), LspSessionError> {
        let key = SessionKey {
            stream_id: stream_id.to_string(),
            language: language.to_string(),
        };
        // A person's call: not held to the backoff.
        self.failures.lock().expect("failures mutex").remove(&key);
        let existing = {
            let mut map = self.sessions.lock().await;
            map.remove(&key)
        };
        if let Some(entry) = existing {
            // Best-effort spec-compliant teardown; cap the wait so a
            // wedged server can't block the restart.
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                entry.proxy.request("shutdown", Value::Null),
            )
            .await;
            let _ = entry.proxy.notify("exit", Value::Null).await;
            // One that ignores both is ended after a short grace.
            let proxy = entry.proxy.clone();
            tokio::spawn(async move {
                tokio::time::sleep(RESTART_GRACE).await;
                proxy.kill();
            });
            // Said before the new one starts: what the old one reported is
            // cleared on this, and the new one's reports come after it.
            let _ = self.events.send(LspSessionEvent::SessionStatus {
                stream_id: stream_id.to_string(),
                language: language.to_string(),
                status: LspSessionStatus::Stopped,
                message: None,
            });
        }
        self.ensure(stream_id, language, cwd).await?;
        let _ = self.events.send(LspSessionEvent::SessionStatus {
            stream_id: stream_id.to_string(),
            language: language.to_string(),
            status: LspSessionStatus::Restarted,
            message: None,
        });
        Ok(())
    }

    /// All known servers (yaml + installed, yaml wins per language),
    /// annotated with binary presence and live-session info.
    pub async fn list_servers(&self) -> Vec<LspServerListing> {
        let yaml: Vec<LspServerConfig> = self
            .config
            .read()
            .map(|c| c.lsp_servers.clone())
            .unwrap_or_default();
        let installed = self.installed.list();

        let mut out: Vec<LspServerListing> = Vec::new();
        for cfg in &yaml {
            out.push(LspServerListing {
                language_id: cfg.language_id.clone(),
                extensions: cfg.extensions.clone(),
                command: cfg.command.clone(),
                args: cfg.args.clone(),
                source: LspServerSource::Yaml,
                package_name: None,
                version: None,
                binary_exists: binary_exists(&cfg.command),
                running_streams: vec![],
                completion_trigger_characters: None,
            });
        }
        for entry in &installed {
            if yaml
                .iter()
                .any(|y| y.language_id == entry.config.language_id)
            {
                continue; // yaml wins
            }
            out.push(LspServerListing {
                language_id: entry.config.language_id.clone(),
                extensions: self.covered_extensions(&entry.config),
                command: entry.config.command.clone(),
                args: entry.config.args.clone(),
                source: LspServerSource::Installed,
                package_name: Some(entry.package.clone()),
                version: Some(entry.version.clone()),
                binary_exists: binary_exists(&entry.config.command),
                running_streams: vec![],
                completion_trigger_characters: None,
            });
        }

        let map = self.sessions.lock().await;
        for listing in &mut out {
            for (key, entry) in map.iter() {
                if key.language != listing.language_id {
                    continue;
                }
                listing.running_streams.push(key.stream_id.clone());
                if listing.completion_trigger_characters.is_none() {
                    listing.completion_trigger_characters = entry
                        .server_capabilities
                        .pointer("/completionProvider/triggerCharacters")
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|s| s.as_str().map(str::to_string))
                                .collect()
                        });
                }
            }
            listing.running_streams.sort();
        }
        out.sort_by(|a, b| a.language_id.cmp(&b.language_id));
        out
    }

    /// Tear down all sessions for a stream (e.g. on stream delete).
    pub async fn drop_for_stream(&self, stream_id: &str) {
        self.end_where(|k| k.stream_id == stream_id).await;
    }

    /// End every server: the daemon's exit (`Services::shutdown`), whose
    /// `process::exit` runs no destructors.
    pub async fn shutdown_all(&self) {
        self.end_where(|_| true).await;
    }

    /// End the sessions whose key `ends`: each server is killed, not just
    /// dropped (a request in flight holds its proxy), with no orderly LSP
    /// `shutdown` — it is our child to end, and nothing it would save is
    /// ours.
    async fn end_where(&self, ends: impl Fn(&SessionKey) -> bool) {
        // A server still starting for one of these is killed too, without
        // waiting for its start: that fails, and a start that hung (a server
        // that never answers) must not keep the rest alive.
        for (_, proxy) in self
            .spawning
            .lock()
            .expect("spawning mutex")
            .iter()
            .filter(|(k, _)| ends(k))
        {
            proxy.kill();
        }
        let mut map = self.sessions.lock().await;
        let keys: Vec<_> = map.keys().filter(|k| ends(k)).cloned().collect();
        for key in keys {
            if let Some(entry) = map.remove(&key) {
                entry.proxy.kill();
                warn!(
                    stream_id = key.stream_id,
                    language = key.language,
                    "lsp session dropped"
                );
                let _ = self.events.send(LspSessionEvent::SessionStatus {
                    stream_id: key.stream_id.clone(),
                    language: key.language.clone(),
                    status: LspSessionStatus::Stopped,
                    message: None,
                });
            }
        }
        drop(map);
        self.docs
            .lock()
            .expect("docs mutex")
            .retain(|k, _| !ends(k));
        // A key's lock goes only when no start waits on it: one that does
        // would be left holding a lock a later start doesn't share.
        self.starting
            .lock()
            .expect("starting mutex")
            .retain(|k, lock| !ends(k) || Arc::strong_count(lock) > 1);
    }
}

/// Client capabilities advertised during `initialize`. Must stay in
/// step with what the Monaco providers + diagnostics pipeline actually
/// implement (see `.context/lsp.md`).
fn client_capabilities() -> Value {
    json!({
        "textDocument": {
            "synchronization": {
                "didSave": true,
                "willSave": false,
                "willSaveWaitUntil": false,
            },
            "publishDiagnostics": { "relatedInformation": true },
            "hover": { "contentFormat": ["markdown", "plaintext"] },
            "definition": {},
            "references": {},
            "completion": {
                "completionItem": {
                    // The completion provider maps insertTextFormat 2 to
                    // Monaco's InsertAsSnippet rule (lsp-monaco-mapping.ts).
                    "snippetSupport": true,
                    "documentationFormat": ["markdown", "plaintext"],
                },
                "contextSupport": true,
            },
            "rename": { "prepareSupport": false },
            "codeAction": {
                "codeActionLiteralSupport": {
                    "codeActionKind": {
                        "valueSet": [
                            "", "quickfix", "refactor", "refactor.extract",
                            "refactor.inline", "refactor.rewrite", "source",
                            "source.organizeImports",
                        ]
                    }
                }
            },
            "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
            // callHierarchy — who-calls-this / what-this-calls, surfaced via
            // the lsp_call_hierarchy MCP tool.
            "callHierarchy": { "dynamicRegistration": false },
        },
        "workspace": {
            "applyEdit": true,
            "workspaceEdit": { "documentChanges": true },
            "configuration": true,
            "workspaceFolders": true,
            // workspace/symbol — project-wide symbol search, surfaced via
            // the lsp_workspace_symbols MCP tool.
            "symbol": { "dynamicRegistration": false },
        },
        "window": { "workDoneProgress": true },
    })
}

/// Answers for server→client requests we don't (yet) route to a real
/// implementation. Returning *something* matters more than the value:
/// servers block their own pipelines waiting on these.
fn auto_answer(method: &str, params: &Value) -> Value {
    match method {
        // "No per-item configuration" — one null per requested item.
        "workspace/configuration" => {
            let n = params
                .pointer("/items")
                .and_then(|i| i.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            Value::Array(vec![Value::Null; n])
        }
        // registerCapability / workDoneProgress/create / everything
        // else: null is the spec-blessed "ok, noted" for these.
        // (workspace/applyEdit never reaches here — the pump forwards
        // it to the renderer as an ApplyEditRequest event.)
        _ => Value::Null,
    }
}

/// Send the `ApplyWorkspaceEditResult` for a pending applyEdit. The
/// proxy may already be gone (session dropped) — that's fine.
async fn answer_apply_edit(entry: PendingApplyEdit, applied: bool, failure_reason: Option<String>) {
    let Some(proxy) = entry.proxy.upgrade() else {
        return;
    };
    let mut result = json!({ "applied": applied });
    if let Some(reason) = failure_reason {
        result["failureReason"] = json!(reason);
    }
    if let Err(e) = proxy.respond(entry.id, result).await {
        warn!(?e, "lsp applyEdit response failed");
    }
}

/// Does `command` resolve to an executable? Absolute/relative paths are
/// checked directly; bare names are searched on `PATH`.
fn binary_exists(command: &str) -> bool {
    let path = Path::new(command);
    if path.components().count() > 1 {
        return path.is_file();
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(command).is_file())
}

/// The `file://` URI of `path`.
fn file_uri(path: &Path) -> String {
    url::Url::from_file_path(path)
        .map(String::from)
        .unwrap_or_else(|()| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    fn empty_config() -> Arc<std::sync::RwLock<OxplowConfig>> {
        Arc::new(std::sync::RwLock::new(OxplowConfig {
            project_name: "p".into(),
            lsp_servers: vec![],
            agent_prompt_append: String::new(),
            snapshot_retention_days: 7,
            metric_retention_days: 0,
            metric_detail_max_per_producer: 100,
            metric_detail_retention_days: 30,
            snapshot_max_file_bytes: 0,
            snapshot_turn_budget_ms: 2000,
            inject_session_context: true,
            icon_tint: None,
            testing: Default::default(),
            files: Default::default(),
            scripts: Default::default(),
            metrics: Default::default(),
            agent_config: Default::default(),
            agent_enabled: Default::default(),
            extension_instances: Default::default(),
            active_providers: Default::default(),
            active_provider_origins: Default::default(),
            replacements: Default::default(),
            event_retention: Default::default(),
            extension_sources: Default::default(),
        }))
    }

    fn fake_server_config(language: &str) -> LspServerConfig {
        crate::lsp_fake::config(language, &[])
    }

    fn manager_with_fake(language: &str) -> LspSessionManager {
        let cfg = empty_config();
        cfg.write()
            .unwrap()
            .lsp_servers
            .push(fake_server_config(language));
        LspSessionManager::new(
            cfg,
            crate::extension::language_set::LanguagesHandle::shipped(),
        )
    }

    async fn next_notification(
        rx: &mut broadcast::Receiver<LspSessionEvent>,
        want_method: &str,
    ) -> Value {
        loop {
            let evt = timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("timely")
                .expect("ok");
            if let LspSessionEvent::ServerNotification { method, params, .. } = evt {
                if method == want_method {
                    return params;
                }
            }
        }
    }

    #[tokio::test]
    async fn ensure_returns_no_config_when_language_unknown() {
        let mgr = LspSessionManager::new(
            empty_config(),
            crate::extension::language_set::LanguagesHandle::shipped(),
        );
        let err = mgr
            .ensure("s-1", "tsx", std::env::temp_dir())
            .await
            .err()
            .expect("should error");
        assert!(matches!(err, LspSessionError::NoConfig { ref language, .. } if language == "tsx"));
    }

    #[test]
    fn no_config_error_is_self_describing() {
        let err = LspSessionManager::new(
            empty_config(),
            crate::extension::language_set::LanguagesHandle::shipped(),
        )
        .no_config("rust");
        let msg = err.to_string();
        assert!(msg.contains("rust-analyzer"), "got: {msg}");
        assert!(msg.contains("oxplow.lsp.install_server"), "got: {msg}");
        assert!(msg.contains("oxplow.lsp.servers"), "got: {msg}");
    }

    #[test]
    fn installed_servers_override_take_effect() {
        let mgr = LspSessionManager::new(
            empty_config(),
            crate::extension::language_set::LanguagesHandle::shipped(),
        );
        mgr.installed_servers().register(
            LspServerConfig {
                language_id: "rust".into(),
                extensions: vec!["rs".into()],
                command: "/tmp/fake/rust-analyzer".into(),
                args: vec![],
            },
            "rust-analyzer",
            "v1",
        );
        let cfg = mgr.find_server_config("rust").expect("registered server");
        assert_eq!(cfg.command, "/tmp/fake/rust-analyzer");
        assert!(mgr.find_server_config("python").is_none());
    }

    #[test]
    fn yaml_config_wins_over_installed_for_same_language() {
        let cfg = empty_config();
        cfg.write().unwrap().lsp_servers.push(LspServerConfig {
            language_id: "rust".into(),
            extensions: vec!["rs".into()],
            command: "yaml-rust-analyzer".into(),
            args: vec![],
        });
        let mgr = LspSessionManager::new(
            cfg,
            crate::extension::language_set::LanguagesHandle::shipped(),
        );
        mgr.installed_servers().register(
            LspServerConfig {
                language_id: "rust".into(),
                extensions: vec!["rs".into()],
                command: "installed-rust-analyzer".into(),
                args: vec![],
            },
            "rust-analyzer",
            "v1",
        );
        assert_eq!(
            mgr.find_server_config("rust").unwrap().command,
            "yaml-rust-analyzer"
        );
    }

    #[test]
    fn unregister_package_removes_all_its_languages() {
        let servers = InstalledServers::default();
        servers.register(
            LspServerConfig {
                language_id: "c".into(),
                extensions: vec![],
                command: "clangd".into(),
                args: vec![],
            },
            "clangd",
            "v1",
        );
        servers.register(
            LspServerConfig {
                language_id: "cpp".into(),
                extensions: vec![],
                command: "clangd".into(),
                args: vec![],
            },
            "clangd",
            "v1",
        );
        servers.unregister_package("clangd");
        assert!(servers.list().is_empty());
    }

    /// The daemon's exit ends every server: `process::exit` runs no
    /// destructors, and a request in flight holds the proxy besides.
    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_all_ends_every_server() {
        let ps = |pid: i32, field: &str| {
            std::process::Command::new("ps")
                .args(["-o", field, "-p", &pid.to_string()])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default()
        };
        let mgr = manager_with_fake("fake");
        let mut pids = Vec::new();
        for stream in ["s-1", "s-2"] {
            let proxy = mgr
                .ensure(stream, "fake", std::env::temp_dir())
                .await
                .expect("ensure");
            let pid = proxy.pid().expect("a pid") as i32;
            pids.push((pid, ps(pid, "lstart=")));
        }
        // A caller still holds one, as a request in flight would.
        let held = mgr
            .ensure("s-1", "fake", std::env::temp_dir())
            .await
            .expect("ensure");

        mgr.shutdown_all().await;

        assert!(!mgr.is_running("s-1", "fake").await);
        assert!(!mgr.is_running("s-2", "fake").await);
        // Soon, but a loaded machine just takes longer.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let gone = |(pid, started): &(i32, String)| {
            // Reaped, a zombie its holder hasn't reaped yet, or its pid is
            // another process's by now: every test in this binary spawns.
            (unsafe { libc::kill(*pid, 0) } != 0)
                || ps(*pid, "stat=").starts_with('Z')
                || ps(*pid, "lstart=") != *started
        };
        while !pids.iter().all(&gone) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let left: Vec<_> = pids.iter().filter(|p| !gone(p)).collect();
        drop(held);
        assert!(left.is_empty(), "servers outlived shutdown_all: {left:?}");
    }

    #[tokio::test]
    async fn initialize_sends_real_capabilities() {
        let mgr = manager_with_fake("fake");
        let proxy = mgr
            .ensure("s-1", "fake", std::env::temp_dir())
            .await
            .expect("ensure");
        // The fake server echoes our declared client capabilities into
        // its initialize result; a second initialize round-trips them.
        let init = proxy
            .request(
                "initialize",
                json!({"capabilities": client_capabilities(), "params": {}}),
            )
            .await
            .expect("request");
        let echoed = init.get("clientCapabilities").cloned().unwrap_or_default();
        assert!(
            echoed.pointer("/textDocument/completion").is_some(),
            "expected non-empty client capabilities, got {echoed}"
        );
        assert_eq!(
            echoed.pointer("/textDocument/completion/completionItem/snippetSupport"),
            Some(&json!(true)),
        );
    }

    #[tokio::test]
    async fn server_notifications_surface_as_session_events() {
        let mgr = manager_with_fake("fake");
        let mut rx = mgr.subscribe();
        mgr.ensure("s-1", "fake", std::env::temp_dir())
            .await
            .expect("ensure");
        mgr.notify_session("s-1", "fake", std::env::temp_dir(), "ping", json!({"x": 1}))
            .await
            .expect("notify");
        let params = next_notification(&mut rx, "pong").await;
        assert_eq!(params, json!({"x": 1}));
    }

    #[tokio::test]
    async fn workspace_configuration_is_auto_answered() {
        let mgr = manager_with_fake("fake");
        let mut rx = mgr.subscribe();
        mgr.notify_session("s-1", "fake", std::env::temp_dir(), "askConfig", json!({}))
            .await
            .expect("notify");
        // The fake server only sends `answeredConfig` after receiving
        // our response to its workspace/configuration request.
        let params = next_notification(&mut rx, "answeredConfig").await;
        assert_eq!(params, json!({"result": [null, null]}));
    }

    async fn next_apply_edit_request(
        rx: &mut broadcast::Receiver<LspSessionEvent>,
    ) -> (u32, Option<String>, Value) {
        loop {
            let evt = timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("timely")
                .expect("ok");
            if let LspSessionEvent::ApplyEditRequest {
                token, label, edit, ..
            } = evt
            {
                return (token, label, edit);
            }
        }
    }

    #[tokio::test]
    async fn server_apply_edit_is_forwarded_and_answer_round_trips() {
        let mgr = manager_with_fake("fake");
        let mut rx = mgr.subscribe();
        mgr.notify_session(
            "s-1",
            "fake",
            std::env::temp_dir(),
            "askApplyEdit",
            json!({}),
        )
        .await
        .expect("notify");
        let (token, label, edit) = next_apply_edit_request(&mut rx).await;
        assert_eq!(label.as_deref(), Some("do it"));
        assert!(edit.get("changes").is_some(), "got: {edit}");
        mgr.respond_apply_edit(token, true, None)
            .await
            .expect("respond");
        // The fake server echoes our response back as a notification.
        let params = next_notification(&mut rx, "answeredConfig").await;
        assert_eq!(params.pointer("/result/applied"), Some(&json!(true)));
    }

    #[tokio::test]
    async fn unanswered_apply_edit_times_out_to_not_applied() {
        let mut mgr = manager_with_fake("fake");
        mgr.set_apply_edit_timeout_for_tests(Duration::from_millis(100));
        let mut rx = mgr.subscribe();
        mgr.notify_session(
            "s-1",
            "fake",
            std::env::temp_dir(),
            "askApplyEdit",
            json!({}),
        )
        .await
        .expect("notify");
        let (_token, _, _) = next_apply_edit_request(&mut rx).await;
        // Nobody answers; the manager's fallback must unblock the server.
        let params = next_notification(&mut rx, "answeredConfig").await;
        assert_eq!(params.pointer("/result/applied"), Some(&json!(false)));
    }

    #[tokio::test]
    async fn late_apply_edit_response_is_a_no_op() {
        let mut mgr = manager_with_fake("fake");
        mgr.set_apply_edit_timeout_for_tests(Duration::from_millis(50));
        let mut rx = mgr.subscribe();
        mgr.notify_session(
            "s-1",
            "fake",
            std::env::temp_dir(),
            "askApplyEdit",
            json!({}),
        )
        .await
        .expect("notify");
        let (token, _, _) = next_apply_edit_request(&mut rx).await;
        let params = next_notification(&mut rx, "answeredConfig").await;
        assert_eq!(params.pointer("/result/applied"), Some(&json!(false)));
        // Responding after the timeout already answered must not
        // double-respond (the fake server would echo a second time).
        mgr.respond_apply_edit(token, true, None)
            .await
            .expect("late respond is ok");
        let extra = timeout(
            Duration::from_millis(300),
            next_notification(&mut rx, "answeredConfig"),
        )
        .await;
        assert!(extra.is_err(), "late respond must not reach the server");
    }

    /// A restart says the old server stopped before the new one can say
    /// anything, so whoever clears the old one's diagnostics on it never
    /// clears the new one's.
    #[tokio::test]
    async fn a_restart_stops_the_old_server_before_the_new_one_is_ready() {
        let mgr = manager_with_fake("fake");
        let cwd = std::env::temp_dir();
        mgr.ensure("s-1", "fake", cwd.clone()).await.unwrap();
        let mut rx = mgr.subscribe();
        mgr.restart("s-1", "fake", cwd).await.unwrap();
        let mut said = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let LspSessionEvent::SessionStatus { status, .. } = event {
                said.push(status);
            }
        }
        assert_eq!(
            said,
            [
                LspSessionStatus::Stopped,
                LspSessionStatus::Ready,
                LspSessionStatus::Restarted
            ]
        );
    }

    #[tokio::test]
    async fn did_open_and_change_update_mirror_and_replay_on_restart() {
        let mgr = manager_with_fake("fake");
        let mut rx = mgr.subscribe();
        let cwd = std::env::temp_dir();
        mgr.notify_session(
            "s-1",
            "fake",
            cwd.clone(),
            "textDocument/didOpen",
            json!({"textDocument": {"uri": "file:///a.rs", "languageId": "fake", "version": 1, "text": "v1"}}),
        )
        .await
        .unwrap();
        mgr.notify_session(
            "s-1",
            "fake",
            cwd.clone(),
            "textDocument/didChange",
            json!({"textDocument": {"uri": "file:///a.rs", "version": 4}, "contentChanges": [{"text": "v4"}]}),
        )
        .await
        .unwrap();

        mgr.restart("s-1", "fake", cwd.clone()).await.unwrap();

        // The respawned server should have been replayed a didOpen with
        // the latest mirrored text + version.
        mgr.notify_session("s-1", "fake", cwd.clone(), "listOpened", json!({}))
            .await
            .unwrap();
        let params = next_notification(&mut rx, "openedDocs").await;
        let docs = params["docs"].as_array().unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0]["uri"], "file:///a.rs");
        assert_eq!(docs[0]["text"], "v4");
        assert_eq!(docs[0]["version"], 4);
    }

    /// What the fake server was sent: its `didOpen`s and `didChange`s.
    async fn opened_and_changed(
        mgr: &LspSessionManager,
        rx: &mut broadcast::Receiver<LspSessionEvent>,
    ) -> (Vec<Value>, Vec<Value>) {
        mgr.notify_session("s-1", "fake", std::env::temp_dir(), "listOpened", json!({}))
            .await
            .unwrap();
        let params = next_notification(rx, "openedDocs").await;
        (
            params["docs"].as_array().unwrap().clone(),
            params["changes"].as_array().unwrap().clone(),
        )
    }

    fn did_open(uri: &str, version: i64, text: &str) -> Value {
        json!({"textDocument": {"uri": uri, "languageId": "fake", "version": version, "text": text}})
    }

    fn did_change(uri: &str, version: i64, text: &str) -> Value {
        json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": [{"text": text}]})
    }

    /// The first `didOpen` starts the server, which replays the mirror: the
    /// file must not reach the server a second time.
    #[tokio::test]
    async fn a_first_did_open_reaches_the_server_once() {
        let mgr = manager_with_fake("fake");
        let mut rx = mgr.subscribe();
        mgr.notify_session(
            "s-1",
            "fake",
            std::env::temp_dir(),
            "textDocument/didOpen",
            did_open("file:///a.rs", 1, "x"),
        )
        .await
        .unwrap();
        let (docs, _) = opened_and_changed(&mgr, &mut rx).await;
        assert_eq!(docs.len(), 1, "{docs:?}");
    }

    /// A change for a file the server was never sent is not sent: a server
    /// ignores or rejects a change to a document it doesn't have open.
    #[tokio::test]
    async fn a_change_for_a_file_never_opened_is_not_sent() {
        let mgr = manager_with_fake("fake");
        let mut rx = mgr.subscribe();
        mgr.notify_session(
            "s-1",
            "fake",
            std::env::temp_dir(),
            "textDocument/didChange",
            did_change("file:///ghost.rs", 3, "x"),
        )
        .await
        .unwrap();
        let (docs, changes) = opened_and_changed(&mgr, &mut rx).await;
        assert!(
            docs.is_empty() && changes.is_empty(),
            "{docs:?} {changes:?}"
        );
    }

    /// After a crash the next change reaches the respawned server after the
    /// replayed open, with a version above it.
    #[tokio::test]
    async fn a_change_after_a_crash_follows_the_replayed_open_in_version_order() {
        let mgr = manager_with_fake("fake");
        let mut rx = mgr.subscribe();
        let cwd = std::env::temp_dir();
        mgr.notify_session(
            "s-1",
            "fake",
            cwd.clone(),
            "textDocument/didOpen",
            did_open("file:///a.rs", 1, "x"),
        )
        .await
        .unwrap();
        mgr.notify_session("s-1", "fake", cwd.clone(), "die", json!({}))
            .await
            .unwrap();
        loop {
            if let LspSessionEvent::SessionStatus {
                status: LspSessionStatus::Crashed,
                ..
            } = timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                break;
            }
        }
        mgr.notify_session(
            "s-1",
            "fake",
            cwd,
            "textDocument/didChange",
            did_change("file:///a.rs", 2, "y"),
        )
        .await
        .unwrap();
        let (docs, changes) = opened_and_changed(&mgr, &mut rx).await;
        assert_eq!(docs.len(), 1, "{docs:?}");
        assert_eq!(
            docs[0]["version"], 1,
            "the replay is the state before the change"
        );
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0]["version"], 2);
    }

    /// Edits sent at once reach the server in the order they were made.
    #[tokio::test]
    async fn concurrent_changes_reach_the_server_in_version_order() {
        let mgr = manager_with_fake("fake");
        let mut rx = mgr.subscribe();
        let cwd = std::env::temp_dir();
        mgr.notify_session(
            "s-1",
            "fake",
            cwd.clone(),
            "textDocument/didOpen",
            did_open("file:///a.rs", 1, "x"),
        )
        .await
        .unwrap();
        let mut tasks = Vec::new();
        for v in 2..=30 {
            let (mgr, cwd) = (mgr.clone(), cwd.clone());
            tasks.push(tokio::spawn(async move {
                mgr.notify_session(
                    "s-1",
                    "fake",
                    cwd,
                    "textDocument/didChange",
                    did_change("file:///a.rs", v, &format!("v{v}")),
                )
                .await
                .unwrap();
            }));
            tokio::task::yield_now().await;
        }
        for t in tasks {
            t.await.unwrap();
        }
        let (_, changes) = opened_and_changed(&mgr, &mut rx).await;
        let versions: Vec<i64> = changes
            .iter()
            .map(|c| c["version"].as_i64().unwrap())
            .collect();
        let mut sorted = versions.clone();
        sorted.sort();
        assert_eq!(versions, sorted, "out of order: {versions:?}");
    }

    /// Two callers wanting one server get the one: the second waits for the
    /// first's spawn, it doesn't start another.
    #[tokio::test]
    async fn concurrent_ensures_share_one_server() {
        let mgr = manager_with_fake("fake");
        let cwd = std::env::temp_dir();
        let (a, b) = tokio::join!(
            mgr.ensure("s-1", "fake", cwd.clone()),
            mgr.ensure("s-1", "fake", cwd)
        );
        assert!(Arc::ptr_eq(&a.unwrap(), &b.unwrap()));
    }

    /// A server that is starting when its stream is dropped doesn't outlive
    /// the drop.
    #[tokio::test]
    async fn a_server_starting_as_its_stream_is_dropped_is_not_left_running() {
        let mgr = manager_with_fake("fake");
        let cwd = std::env::temp_dir();
        let starting = {
            let mgr = mgr.clone();
            tokio::spawn(async move { mgr.ensure("s-1", "fake", cwd).await.map(|_| ()) })
        };
        tokio::time::sleep(Duration::from_millis(15)).await;
        mgr.drop_for_stream("s-1").await;
        let _ = starting.await;
        assert!(!mgr.is_running("s-1", "fake").await);
    }

    /// A server that dies as it starts isn't started again at once, over
    /// and over: the first retry is free, then each waits longer (a small
    /// exponential, capped); a restart by a person starts afresh.
    #[tokio::test]
    async fn a_server_that_keeps_dying_is_started_less_and_less_often() {
        let cfg = empty_config();
        cfg.write().unwrap().lsp_servers.push(LspServerConfig {
            language_id: "dies".into(),
            extensions: vec![],
            command: "false".into(),
            args: vec![],
        });
        let mut mgr = LspSessionManager::new(
            cfg,
            crate::extension::language_set::LanguagesHandle::shipped(),
        );
        mgr.set_backoff_for_tests(Duration::from_millis(300), Duration::from_millis(600));
        let cwd = std::env::temp_dir();
        let is_backing_off = |r: Result<Arc<LspProxy>, LspSessionError>| {
            matches!(r, Err(LspSessionError::BackingOff { .. }))
        };
        // The first failure: the retry is free. The second: it waits.
        assert!(!is_backing_off(
            mgr.ensure("s-1", "dies", cwd.clone()).await
        ));
        assert!(!is_backing_off(
            mgr.ensure("s-1", "dies", cwd.clone()).await
        ));
        assert!(is_backing_off(mgr.ensure("s-1", "dies", cwd.clone()).await));
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert!(!is_backing_off(
            mgr.ensure("s-1", "dies", cwd.clone()).await
        ));
        // A person's restart is not held to it.
        assert!(!matches!(
            mgr.restart("s-1", "dies", cwd).await,
            Err(LspSessionError::BackingOff { .. })
        ));
    }

    /// A server that ignores `shutdown` and `exit` is killed after a short
    /// grace by a restart.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_restart_ends_a_server_that_ignores_exit() {
        // Running, not a zombie: the held proxy never reaps what it killed.
        let alive = |pid: u32| {
            std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .map(|o| {
                    let stat = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    !stat.is_empty() && !stat.starts_with('Z')
                })
                .unwrap_or(false)
        };
        let mgr = manager_with_fake("fake");
        let cwd = std::env::temp_dir();
        // A holder of the proxy (a request in flight) keeps it from being
        // dropped, so only `kill` can end it.
        let held = mgr.ensure("s-1", "fake", cwd.clone()).await.unwrap();
        let pid = held.pid().expect("a pid");
        mgr.notify_session("s-1", "fake", cwd.clone(), "wedge", json!({}))
            .await
            .unwrap();
        mgr.restart("s-1", "fake", cwd).await.unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(6);
        while alive(pid) && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!alive(pid), "the wedged server was left running");
        drop(held);
    }

    fn manager_with(config: LspServerConfig) -> LspSessionManager {
        let cfg = empty_config();
        cfg.write().unwrap().lsp_servers.push(config);
        LspSessionManager::new(
            cfg,
            crate::extension::language_set::LanguagesHandle::shipped(),
        )
    }

    fn silent_server(language: &str) -> LspServerConfig {
        LspServerConfig {
            language_id: language.into(),
            extensions: vec![],
            command: "sh".into(),
            args: vec!["-c".into(), "sleep 30".into()],
        }
    }

    /// A server that never answers `initialize` fails its start, which then
    /// backs off, rather than holding the start for ever.
    #[tokio::test]
    async fn a_server_that_never_answers_initialize_fails_its_start() {
        let mut mgr = manager_with(silent_server("mute"));
        mgr.set_init_timeout_for_tests(Duration::from_millis(300));
        let started = std::time::Instant::now();
        let err = mgr
            .ensure("s-1", "mute", std::env::temp_dir())
            .await
            .err()
            .expect("no server");
        assert!(matches!(err, LspSessionError::Lsp(_)), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(!mgr.is_running("s-1", "mute").await);
    }

    /// Ending a stream's servers doesn't wait for a start that hangs: the
    /// one starting is killed, its start fails, and the call returns at once
    /// (the daemon's exit gives it two seconds).
    #[tokio::test]
    async fn ending_a_stream_does_not_wait_for_a_hung_start() {
        let mgr = manager_with(silent_server("mute"));
        let starting = {
            let mgr = mgr.clone();
            tokio::spawn(async move {
                mgr.ensure("s-1", "mute", std::env::temp_dir())
                    .await
                    .map(|_| ())
            })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        let ended = std::time::Instant::now();
        timeout(Duration::from_secs(2), mgr.shutdown_all())
            .await
            .expect("shutdown_all waited for a start");
        assert!(ended.elapsed() < Duration::from_secs(2));
        let result = timeout(Duration::from_secs(5), starting)
            .await
            .expect("the start was left running")
            .unwrap();
        assert!(result.is_err());
        assert!(!mgr.is_running("s-1", "mute").await);
    }

    /// A server that answers only after its stream ended is not kept.
    #[tokio::test]
    async fn a_server_that_answers_after_its_stream_ended_is_not_kept() {
        let mgr = manager_with(crate::lsp_fake::config_slow_start("slow", 700));
        let starting = {
            let mgr = mgr.clone();
            tokio::spawn(async move {
                mgr.ensure("s-1", "slow", std::env::temp_dir())
                    .await
                    .map(|_| ())
            })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        mgr.drop_for_stream("s-1").await;
        let result = timeout(Duration::from_secs(5), starting)
            .await
            .unwrap()
            .unwrap();
        assert!(result.is_err(), "{result:?}");
        assert!(!mgr.is_running("s-1", "slow").await);
    }

    /// Opening a file the server already has open keeps its version rising.
    #[tokio::test]
    async fn opening_an_open_file_again_raises_its_version() {
        let mgr = manager_with_fake("fake");
        let mut rx = mgr.subscribe();
        let cwd = std::env::temp_dir();
        for text in ["x", "y"] {
            mgr.notify_session(
                "s-1",
                "fake",
                cwd.clone(),
                "textDocument/didOpen",
                did_open("file:///a.rs", 1, text),
            )
            .await
            .unwrap();
        }
        let (_, changes) = opened_and_changed(&mgr, &mut rx).await;
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0]["version"], 2);
    }

    #[tokio::test]
    async fn crash_emits_crashed_and_respawn_replays_docs() {
        let mgr = manager_with_fake("fake");
        let mut rx = mgr.subscribe();
        let cwd = std::env::temp_dir();
        mgr.notify_session(
            "s-1",
            "fake",
            cwd.clone(),
            "textDocument/didOpen",
            json!({"textDocument": {"uri": "file:///b.rs", "languageId": "fake", "version": 2, "text": "body"}}),
        )
        .await
        .unwrap();
        // Make the server exit abruptly.
        mgr.notify_session("s-1", "fake", cwd.clone(), "die", json!({}))
            .await
            .unwrap();
        let crashed = loop {
            let evt = timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("timely")
                .expect("ok");
            if let LspSessionEvent::SessionStatus { status, .. } = evt {
                if status == LspSessionStatus::Crashed {
                    break true;
                }
            }
        };
        assert!(crashed);

        // Next use respawns and replays the mirrored doc.
        mgr.notify_session("s-1", "fake", cwd.clone(), "listOpened", json!({}))
            .await
            .unwrap();
        let params = next_notification(&mut rx, "openedDocs").await;
        let docs = params["docs"].as_array().unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0]["uri"], "file:///b.rs");
        assert_eq!(docs[0]["text"], "body");
    }

    #[tokio::test]
    async fn list_servers_merges_yaml_and_installed_with_metadata() {
        let cfg = empty_config();
        cfg.write().unwrap().lsp_servers.push(LspServerConfig {
            language_id: "typescript".into(),
            extensions: vec!["ts".into()],
            command: "typescript-language-server".into(),
            args: vec!["--stdio".into()],
        });
        let mgr = LspSessionManager::new(
            cfg,
            crate::extension::language_set::LanguagesHandle::shipped(),
        );
        mgr.installed_servers().register(
            LspServerConfig {
                language_id: "rust".into(),
                extensions: vec![],
                command: "/nonexistent/rust-analyzer".into(),
                args: vec![],
            },
            "rust-analyzer",
            "2026-01-01",
        );
        // Installed entry shadowed by yaml must not duplicate.
        mgr.installed_servers().register(
            LspServerConfig {
                language_id: "typescript".into(),
                extensions: vec![],
                command: "/elsewhere/tsserver".into(),
                args: vec![],
            },
            "typescript-language-server",
            "v9",
        );

        let listings = mgr.list_servers().await;
        assert_eq!(listings.len(), 2);
        let rust = listings.iter().find(|l| l.language_id == "rust").unwrap();
        assert_eq!(rust.source, LspServerSource::Installed);
        assert_eq!(rust.package_name.as_deref(), Some("rust-analyzer"));
        assert_eq!(rust.version.as_deref(), Some("2026-01-01"));
        assert!(!rust.binary_exists);
        let ts = listings
            .iter()
            .find(|l| l.language_id == "typescript")
            .unwrap();
        assert_eq!(ts.source, LspServerSource::Yaml);
        assert_eq!(ts.package_name, None);
    }

    #[tokio::test]
    async fn list_servers_reports_running_streams_and_trigger_chars() {
        let mgr = manager_with_fake("fake");
        mgr.ensure("s-9", "fake", std::env::temp_dir())
            .await
            .expect("ensure");
        let listings = mgr.list_servers().await;
        let fake = listings.iter().find(|l| l.language_id == "fake").unwrap();
        assert_eq!(fake.running_streams, vec!["s-9".to_string()]);
        assert_eq!(
            fake.completion_trigger_characters,
            Some(vec![".".to_string()])
        );
    }

    #[test]
    fn binary_exists_checks_path_and_bare_names() {
        assert!(binary_exists("/bin/sh") || binary_exists("/usr/bin/sh"));
        assert!(binary_exists("sh"));
        assert!(!binary_exists("definitely-not-a-real-binary-xyz"));
        assert!(!binary_exists("/nonexistent/path/to/server"));
    }
}
