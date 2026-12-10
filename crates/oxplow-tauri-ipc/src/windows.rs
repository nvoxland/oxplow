//! Shell windows: labels, titles, the one place their shape is defined,
//! and the registry of which project each open window is showing.
//!
//! Windows are built at runtime rather than declared in
//! `tauri.conf.json`, because the shell opens a different window for
//! each thing it can be showing (a project, the launcher, the
//! create-project confirmation) and several projects at once.
//!
//! **The label is load-bearing.** It scopes capabilities
//! (`capabilities/oxplow-windows.json` matches `project-*`, `launcher`
//! and `setup`), it keys the per-window menu registry, and it tells the
//! window-event handler whether a closing window is a project. Change the
//! format here and the capability globs move with it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// The project picker.
pub const LAUNCHER_LABEL: &str = "launcher";
/// The "create an Oxplow project here?" confirmation.
pub const SETUP_LABEL: &str = "setup";

/// Project windows are `project-<n>`; the glob in
/// `capabilities/oxplow-windows.json` matches this prefix.
const PROJECT_LABEL_PREFIX: &str = "project-";

static NEXT_PROJECT: AtomicUsize = AtomicUsize::new(1);

/// A project's opening window, shown while its daemon starts, is
/// `opening-<n>`; the capability glob matches this prefix too.
const OPENING_LABEL_PREFIX: &str = "opening-";

static NEXT_OPENING: AtomicUsize = AtomicUsize::new(1);

/// Whether `label` names an opening window (`opening-<digits>`).
pub fn is_opening_label(label: &str) -> bool {
    label
        .strip_prefix(OPENING_LABEL_PREFIX)
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Allocate the next project-window label. Unique per process; the
/// number carries no meaning beyond that.
pub fn next_project_label() -> String {
    format!(
        "{PROJECT_LABEL_PREFIX}{}",
        NEXT_PROJECT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Whether `label` names a project window — i.e. one that shows a
/// project and owns that project's session bookkeeping. Deliberately
/// stricter than the capability glob: only `project-<digits>`, so an
/// unrelated label that happens to start with `project-` can't pass
/// itself off as one.
pub fn is_project_label(label: &str) -> bool {
    label
        .strip_prefix(PROJECT_LABEL_PREFIX)
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Title for a project window. The title bar is hidden (overlay
/// style), so this is what the macOS Window menu and Mission Control
/// show — with several projects open, the bare project name is the
/// thing that distinguishes them.
pub fn project_window_title(project_dir: &Path) -> String {
    project_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| project_dir.to_string_lossy().into_owned())
}

/// The opening windows: one per project whose daemon is starting, with
/// why its start failed once it has. The window asks
/// ([`OpeningWindows::failure`]) rather than waiting for an event, so a
/// failure before it listened is never lost.
#[derive(Default)]
pub struct OpeningWindows {
    lock: Mutex<Vec<Opening>>,
}

struct Opening {
    label: String,
    dir: PathBuf,
    failure: Option<String>,
    /// What the host asked before it starts the project.
    question: Option<oxplow_config::local_state::Question>,
}

impl OpeningWindows {
    /// Start opening `dir`: a new opening window's label, or `Err` with the
    /// label of the one already showing it.
    pub fn begin(&self, dir: &Path) -> Result<String, String> {
        let dir = canonical(dir);
        let mut all = self.lock();
        if let Some(o) = all.iter().find(|o| o.dir == dir) {
            return Err(o.label.clone());
        }
        let label = format!(
            "{OPENING_LABEL_PREFIX}{}",
            NEXT_OPENING.fetch_add(1, Ordering::Relaxed)
        );
        all.push(Opening {
            label: label.clone(),
            dir,
            failure: None,
            question: None,
        });
        Ok(label)
    }

    /// Whether a window is opening `dir`.
    pub fn is_opening(&self, dir: &Path) -> bool {
        let dir = canonical(dir);
        self.lock().iter().any(|o| o.dir == dir)
    }

    /// Its start failed: the window shows `why`.
    pub fn fail(&self, label: &str, why: &str) {
        if let Some(o) = self.lock().iter_mut().find(|o| o.label == label) {
            o.failure = Some(why.to_string());
        }
    }

    /// Why its start failed; `None` while it is starting (or unknown).
    pub fn failure(&self, label: &str) -> Option<String> {
        self.lock()
            .iter()
            .find(|o| o.label == label)
            .and_then(|o| o.failure.clone())
    }

    /// The host asked `q` before it starts the project: the window shows it.
    pub fn ask(&self, label: &str, q: oxplow_config::local_state::Question) {
        if let Some(o) = self.lock().iter_mut().find(|o| o.label == label) {
            o.question = Some(q);
        }
    }

    /// The question the window shows, if any.
    pub fn question(&self, label: &str) -> Option<oxplow_config::local_state::Question> {
        self.lock()
            .iter()
            .find(|o| o.label == label)
            .and_then(|o| o.question.clone())
    }

    /// The question to answer and the folder it is about, once: the window
    /// is starting again.
    pub fn take_question(
        &self,
        label: &str,
    ) -> Option<(PathBuf, oxplow_config::local_state::Question)> {
        let mut all = self.lock();
        let o = all.iter_mut().find(|o| o.label == label)?;
        let q = o.question.take()?;
        Some((o.dir.clone(), q))
    }

    /// Forget it (its window closed). Whether it was one.
    pub fn remove(&self, label: &str) -> bool {
        let mut all = self.lock();
        let before = all.len();
        all.retain(|o| o.label != label);
        all.len() != before
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Opening>> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The host's question before an open and the person's answer to it.
type Answered = (
    oxplow_config::local_state::Question,
    oxplow_config::local_state::Answer,
);

/// Why an open did not finish: a question for the person, or a failure.
enum OpenFailure {
    Ask(Box<oxplow_config::local_state::Question>),
    Failed(String),
}

/// Which project each open project window is showing.
///
/// This is what replaced "infer the open set from recent projects whose
/// instance lock is held": the shell opens the windows, so it simply
/// knows. Insertion order is the open order, which is the order the
/// session restores in.
#[derive(Default)]
pub struct WindowRegistry {
    /// A Vec, not a map: the order is the open order, and the session
    /// restores in it.
    open: Mutex<Vec<OpenWindow>>,
}

/// One open project window: its label, its folder, and the host's id for
/// the project (what the window holds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWindow {
    pub label: String,
    /// The project's folder here; for a project on another machine's host,
    /// its address (`<origin>/p/<id>`), which is also its restore entry.
    pub dir: PathBuf,
    pub project: String,
    /// The origin of the host on another machine it is on; `None`: the
    /// app's own host.
    pub remote: Option<String>,
}

/// The restore entry of a project on another machine's host. Pure.
pub fn remote_entry(origin: &str, project: &str) -> String {
    format!("{origin}/p/{project}")
}

/// A restore entry that names a project on another machine's host: its
/// origin and project id. Pure.
pub fn parse_remote_entry(entry: &str) -> Option<(String, String)> {
    if !(entry.starts_with("https://") || entry.starts_with("http://")) {
        return None;
    }
    let (origin, project) = entry.rsplit_once("/p/")?;
    (!project.is_empty() && !project.contains('/'))
        .then(|| (origin.to_string(), project.to_string()))
}

impl WindowRegistry {
    pub fn insert(&self, label: &str, project_dir: &Path, project: &str) {
        let dir = canonical(project_dir);
        let mut open = self.lock();
        open.retain(|w| w.label != label);
        open.push(OpenWindow {
            label: label.to_string(),
            dir,
            project: project.to_string(),
            remote: None,
        });
    }

    /// A window on `project` of the host at `origin` (another machine).
    pub fn insert_remote(&self, label: &str, origin: &str, project: &str) {
        let mut open = self.lock();
        open.retain(|w| w.label != label);
        open.push(OpenWindow {
            label: label.to_string(),
            dir: PathBuf::from(remote_entry(origin, project)),
            project: project.to_string(),
            remote: Some(origin.to_string()),
        });
    }

    /// Forget a closed window, returning what it was showing.
    pub fn remove(&self, label: &str) -> Option<OpenWindow> {
        let mut open = self.lock();
        let idx = open.iter().position(|w| w.label == label)?;
        Some(open.remove(idx))
    }

    /// Whether the window `label` is on a host on another machine.
    pub fn is_remote(&self, label: &str) -> bool {
        self.lock()
            .iter()
            .any(|w| w.label == label && w.remote.is_some())
    }

    /// Every open window, in the order they were opened.
    pub fn windows(&self) -> Vec<OpenWindow> {
        self.lock().clone()
    }

    /// The window already showing `project_dir`, if any. Canonicalized
    /// on both sides — the same project reached by two paths (a symlink,
    /// `/tmp` vs `/private/tmp`) is one window.
    pub fn label_for(&self, project_dir: &Path) -> Option<String> {
        let wanted = canonical(project_dir);
        self.lock()
            .iter()
            .find(|w| w.dir == wanted)
            .map(|w| w.label.clone())
    }

    /// Every open project, in the order the windows were opened. This is
    /// the session set.
    pub fn project_dirs(&self) -> Vec<PathBuf> {
        self.lock().iter().map(|w| w.dir.clone()).collect()
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<OpenWindow>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Resolve symlinks and `..` so one project has one identity. A path
/// that doesn't exist (yet) is kept as-is rather than dropped.
fn canonical(dir: &Path) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// Window kinds, as the renderer sees them in `window.__OXPLOW__.kind`.
pub const KIND_PROJECT: &str = "project";
pub const KIND_LAUNCHER: &str = "launcher";
pub const KIND_SETUP: &str = "setup";
/// A project's window while its daemon starts: its name and "Starting…",
/// or why the start failed. It has no daemon.
pub const KIND_OPENING: &str = "opening";

/// What the shell tells a window about itself. Injected before any page
/// script runs, so the renderer knows which screen it is and which
/// backend to call without an IPC round trip (which would need a
/// backend already).
pub struct WindowContext<'a> {
    /// Base URL of the daemon this window drives. `None` for the
    /// launcher and setup screens, which have no project and therefore
    /// no backend beyond the shell itself.
    pub base: Option<&'a str>,
    /// The daemon's UI token (see `oxplow_daemon`): only this window's
    /// renderer gets it, so only the person's UI can call the daemon.
    pub token: Option<&'a str>,
    /// One of the `KIND_*` constants above.
    pub kind: &'a str,
    /// The project this window is for — the dir being opened, or the
    /// dir being offered for setup.
    pub project_dir: Option<&'a str>,
    /// This install's device (`oxplow_config::this_device`): the Mac app is
    /// one device for all its windows, and a project window sends it on
    /// every request. `None` for the launcher and setup screens.
    pub device: Option<&'a oxplow_config::ThisDevice>,
}

/// The `initialization_script` for a window. Built through `serde_json`
/// so a base URL or path can't break out of the literal.
pub fn initialization_script(ctx: &WindowContext<'_>) -> String {
    let payload = serde_json::json!({
        "base": ctx.base,
        "token": ctx.token,
        "kind": ctx.kind,
        "projectDir": ctx.project_dir,
        "device": ctx.device,
    });
    // Frozen: this is the shell's statement about the window, not
    // renderer state.
    format!("window.__OXPLOW__ = Object.freeze({payload});")
}

/// Build a shell window. Every window the shell owns has the same
/// shape; only the label, title and injected context differ.
pub fn build_shell_window(
    app: &tauri::AppHandle,
    label: &str,
    title: &str,
    ctx: &WindowContext<'_>,
) -> tauri::Result<tauri::WebviewWindow> {
    build_shell_window_at(app, label, title, ctx, None)
}

/// Where a window is on screen, in logical points: a project's window
/// takes its opening window's place.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Frame {
    /// `win`'s frame now; `None` when the window manager can't say.
    pub fn of(win: &tauri::WebviewWindow) -> Option<Frame> {
        let scale = win.scale_factor().ok()?;
        let at = win.outer_position().ok()?.to_logical::<f64>(scale);
        let size = win.inner_size().ok()?.to_logical::<f64>(scale);
        Some(Frame {
            x: at.x,
            y: at.y,
            width: size.width,
            height: size.height,
        })
    }
}

/// [`build_shell_window`], placed at `frame` when given.
pub fn build_shell_window_at(
    app: &tauri::AppHandle,
    label: &str,
    title: &str,
    ctx: &WindowContext<'_>,
    frame: Option<Frame>,
) -> tauri::Result<tauri::WebviewWindow> {
    let (width, height) = frame.map_or((1400.0, 900.0), |f| (f.width, f.height));
    #[allow(unused_mut)]
    let mut builder = tauri::WebviewWindowBuilder::new(app, label, tauri::WebviewUrl::default())
        .initialization_script(initialization_script(ctx))
        .title(title)
        .inner_size(width, height)
        .min_inner_size(800.0, 500.0)
        .resizable(true)
        .decorations(true)
        // The renderer runs its own drag-and-drop (files onto panes);
        // Tauri's native handler would swallow the events first.
        .disable_drag_drop_handler();

    // Content runs under the title bar with the traffic lights floating
    // over it — matches the renderer's own chrome.
    #[cfg(target_os = "macos")]
    {
        builder = builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true);
    }
    if let Some(f) = frame {
        builder = builder.position(f.x, f.y);
    }

    builder.build()
}

/// The shell's lifecycle: which windows are open, the project each holds
/// on the app's host, and the global session that follows from them.
///
/// The app's host is the app's child (`oxplow_host::client::start_own_host`,
/// see `.context/host.md` "The Mac app"), started at the first open, with a
/// token made for this run. Opening a project registers and holds it there
/// and waits for its daemon, then creates a window carrying `<host>/p/<id>`
/// and the token: the base has to be known before the window exists,
/// because it is injected at creation. Closing a window releases its hold;
/// the host stops a daemon no device holds. Quitting ends the host (its
/// stdin lifeline closes), and every device's projects with it: the app is
/// the whole of oxplow to the person.
pub struct ShellWindows {
    pub registry: WindowRegistry,
    /// The projects whose daemon is starting, each in its opening window.
    pub opening: OpeningWindows,
    /// The app's host once started; started again at the next open if it
    /// has ended (crashed).
    host: Mutex<Option<oxplow_host::client::OwnHost>>,
    /// The global restore set, or `None` when the config dir can't be
    /// resolved (then the session simply isn't persisted).
    session: Option<oxplow_config::SessionProjects>,
    /// This install's device, made once and kept in the global config dir;
    /// `None` when that dir can't be resolved or written.
    device: Option<oxplow_config::ThisDevice>,
    /// Set once the whole app is quitting, so the per-window teardown
    /// stops rewriting the restore set — Cmd-Q with three windows open
    /// must bring all three back.
    quitting: std::sync::atomic::AtomicBool,
    /// The person said Quit (or nothing needed asking): the exit goes on.
    quit_confirmed: std::sync::atomic::AtomicBool,
    /// A quit is being asked about now: a second Quit asks nothing more.
    asking_quit: std::sync::atomic::AtomicBool,
    /// Restore entries of windows on another machine that did not open.
    unrestored: Mutex<Vec<String>>,
    /// Where the tokens of hosts on other machines are (the home's secrets).
    secrets: std::sync::Arc<dyn oxplow_ai::secrets::SecretStore>,
}

/// The name a person gave this Mac (System Settings › General › About),
/// else its host name: the device's name until the person renames it.
fn computer_name() -> String {
    #[cfg(target_os = "macos")]
    if let Ok(out) = std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
    {
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if out.status.success() && !name.is_empty() {
            return name;
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "This computer".into())
}

impl Default for ShellWindows {
    fn default() -> Self {
        let home = oxplow_config::global_config_dir();
        let secrets: std::sync::Arc<dyn oxplow_ai::secrets::SecretStore> = match &home {
            Some(home) => {
                let secrets = oxplow_ai::secrets::SealedSecrets::for_home(home);
                let hosts = oxplow_host::remote::list(home);
                oxplow_app::boot::secrets_move::of_hosts(
                    hosts.into_iter().map(|host| host.origin).collect(),
                    secrets.clone(),
                );
                secrets
            }
            None => std::sync::Arc::new(oxplow_ai::secrets::MemorySecrets::default()),
        };
        Self::new(home, secrets)
    }
}

impl ShellWindows {
    /// A shell that keeps its session and device in `config_dir` (neither
    /// when there is none) and other hosts' tokens in `secrets`.
    pub fn new(
        config_dir: Option<PathBuf>,
        secrets: std::sync::Arc<dyn oxplow_ai::secrets::SecretStore>,
    ) -> Self {
        Self {
            registry: WindowRegistry::default(),
            opening: OpeningWindows::default(),
            host: Mutex::new(None),
            session: config_dir
                .as_ref()
                .map(|d| oxplow_config::SessionProjects::new(d.join(oxplow_config::session::FILE))),
            device: config_dir.and_then(|d| {
                oxplow_config::this_device(&d.join("device.json"), computer_name)
                    .map_err(|e| tracing::warn!(error = %e, "could not keep this install's device"))
                    .ok()
            }),
            quitting: std::sync::atomic::AtomicBool::new(false),
            quit_confirmed: std::sync::atomic::AtomicBool::new(false),
            asking_quit: std::sync::atomic::AtomicBool::new(false),
            unrestored: Mutex::new(Vec::new()),
            secrets,
        }
    }

    /// Open `project_dir` in a window, or focus the window that already
    /// has it (or its opening window). Returns the label of the window
    /// that shows it now.
    ///
    /// Never waits for the daemon: the project's **opening window** shows
    /// at once ([`KIND_OPENING`]), the host opens the project on a thread
    /// of its own (it may have to start, and the daemon boots — recovery,
    /// watchers, indexers — before it runs), and then the project's window
    /// takes the opening window's place. The daemon's base is injected at
    /// a window's creation, so the project's window is a new one. A start
    /// that fails is told in the opening window; closing that window before
    /// the daemon is ready lets the project go.
    pub fn open_project(
        &self,
        app: &tauri::AppHandle,
        project_dir: &Path,
    ) -> Result<String, String> {
        use tauri::Manager;

        let dir = canonical(project_dir);
        if let Some(label) = self.registry.label_for(&dir) {
            if let Some(win) = app.get_webview_window(&label) {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
                return Ok(label);
            }
            // Registered but gone — a window we lost track of. Let go of
            // it and open a fresh one rather than refusing.
            // Its hold stays: the open that follows holds the same hold, and
            // a release that ran after it would stop the daemon under it.
            self.registry.remove(&label);
        }
        let device = self
            .device
            .clone()
            .ok_or("this install has no device (its config folder can't be written)")?;
        let opening = match self.opening.begin(&dir) {
            Ok(label) => label,
            Err(showing) => {
                if let Some(win) = app.get_webview_window(&showing) {
                    let _ = win.unminimize();
                    let _ = win.set_focus();
                }
                return Ok(showing);
            }
        };
        let dir_str = dir.to_string_lossy().into_owned();
        if let Err(e) = build_shell_window(
            app,
            &opening,
            &project_window_title(&dir),
            &WindowContext {
                base: None,
                token: None,
                kind: KIND_OPENING,
                project_dir: Some(&dir_str),
                device: None,
            },
        ) {
            self.opening.remove(&opening);
            return Err(format!("could not create the window: {e}"));
        }
        self.go_on_opening(app, dir, opening.clone(), device, None);
        Ok(opening)
    }

    /// Open `dir` on the host and put its window where its opening window
    /// is. **Blocking.**
    fn finish_open(
        &self,
        app: &tauri::AppHandle,
        dir: &Path,
        opening: &str,
        device: &oxplow_config::ThisDevice,
        answered: Option<Answered>,
    ) -> Result<(), OpenFailure> {
        use tauri::Manager;

        let (host, opened) =
            tauri::async_runtime::block_on(self.open_on_host(dir, device, answered))?;
        // The person closed the opening window meanwhile: they let it go.
        let Some(placeholder) = app.get_webview_window(opening) else {
            // Unless the project was opened again meanwhile: that open (or
            // its window) holds the same hold, and a release would stop the
            // daemon under it.
            if !self.opening.is_opening(dir) && self.registry.label_for(&canonical(dir)).is_none() {
                self.release(opened.id);
            }
            return Ok(());
        };
        let label = next_project_label();
        let dir_str = dir.to_string_lossy().into_owned();
        let built = build_shell_window_at(
            app,
            &label,
            &project_window_title(dir),
            &WindowContext {
                base: Some(&opened.base),
                token: Some(host.token()),
                kind: KIND_PROJECT,
                project_dir: Some(&dir_str),
                device: Some(device),
            },
            Frame::of(&placeholder),
        );
        if let Err(e) = built {
            // No window means nothing will ever let go of this hold.
            self.release(opened.id);
            return Err(OpenFailure::Failed(format!(
                "could not create the window: {e}"
            )));
        }
        self.registry.insert(&label, dir, &opened.id);
        app.state::<crate::state::RecentProjectsState>().record(dir);
        self.write_session();
        // Registered first: its closing is not the last project window's.
        let _ = placeholder.close();
        tracing::info!(project = %dir.display(), label, base = %opened.base, "opened project window");
        Ok(())
    }

    /// The person answered the opening window `label`'s question: its open
    /// goes on with the answer.
    pub fn answer_opening(
        &self,
        app: &tauri::AppHandle,
        label: &str,
        answer: oxplow_config::local_state::Answer,
    ) -> Result<(), String> {
        let device = self
            .device
            .clone()
            .ok_or("this install has no device (its config folder can't be written)")?;
        let (dir, q) = self
            .opening
            .take_question(label)
            .ok_or("this window has no question to answer")?;
        self.go_on_opening(app, dir, label.to_string(), device, Some((q, answer)));
        Ok(())
    }

    /// Finish the open of `dir` in the opening window `label` off the main
    /// thread: its project window, a failure, or the host's question.
    fn go_on_opening(
        &self,
        app: &tauri::AppHandle,
        dir: PathBuf,
        label: String,
        device: oxplow_config::ThisDevice,
        answered: Option<Answered>,
    ) {
        use tauri::Manager;
        let app = app.clone();
        std::thread::spawn(move || {
            let shell = app.state::<ShellWindows>();
            match shell.finish_open(&app, &dir, &label, &device, answered) {
                Ok(()) => {}
                Err(OpenFailure::Ask(q)) => shell.opening.ask(&label, *q),
                Err(OpenFailure::Failed(e)) => {
                    tracing::warn!(project = %dir.display(), error = %e, "could not open project");
                    shell.opening.fail(&label, &e);
                }
            }
        });
    }

    /// Hold `dir` on the app's host and wait for its daemon.
    async fn open_on_host(
        &self,
        dir: &Path,
        device: &oxplow_config::ThisDevice,
        answered: Option<Answered>,
    ) -> Result<
        (
            oxplow_host::client::HostClient,
            oxplow_host::client::OpenedProject,
        ),
        OpenFailure,
    > {
        let host = self.host().map_err(OpenFailure::Failed)?;
        let device = device.id.as_str();
        let opened = match answered {
            None => host.open(dir, device).await,
            Some((q, answer)) => host.open_answering(dir, device, &q, answer).await,
        };
        match opened {
            Ok(opened) => Ok((host, opened)),
            Err(oxplow_host::client::ClientError::Ask(q)) => Err(OpenFailure::Ask(q)),
            Err(e) => Err(OpenFailure::Failed(e.to_string())),
        }
    }

    /// The app's host, started the first time it is needed, and again when
    /// it has ended (the windows it served stay on their dead socket).
    /// **Blocking** while it starts.
    fn host(&self) -> Result<oxplow_host::client::HostClient, String> {
        let mut slot = self.host.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(own) = slot.as_mut() {
            if !own.ended() {
                return Ok(own.client.clone());
            }
            tracing::warn!("the host ended; starting another (see logs/host.*.log)");
        }
        let binary = oxplow_host::client::binary_beside_exe();
        if !binary.is_file() {
            // The usual cause in a dev checkout: the shell was built but
            // its sidecars weren't staged.
            return Err(format!(
                "no oxplow-host next to the app ({}). In a dev checkout: bun run build:dev",
                binary.display()
            ));
        }
        // The host keeps "Allow other devices" itself; the app's own
        // `--device-port` is for this run only.
        let extra: Vec<String> = oxplow_host_access::settings::port_flag()
            .map(|port| vec!["--device-port".to_string(), port.to_string()])
            .unwrap_or_default();
        tracing::info!(binary = %binary.display(), "starting the host");
        let own = oxplow_host::client::start_own_host(std::process::Command::new(&binary), &extra)
            .map_err(|e| e.to_string())?;
        let client = own.client.clone();
        *slot = Some(own);
        Ok(client)
    }

    /// The app's host, started if it is not running ("Allow other devices"
    /// at launch, a window's open). **Blocking** while it starts.
    pub fn host_client(&self) -> Result<oxplow_host::client::HostClient, String> {
        self.host()
    }

    /// The app's host if it runs now; nothing is started, and a host that is
    /// starting now (its lock held) is none: nothing waits on it.
    pub fn running_host(&self) -> Option<oxplow_host::client::HostClient> {
        let mut slot = match self.host.try_lock() {
            Ok(slot) => slot,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        let own = slot.as_mut()?;
        (!own.ended()).then(|| own.client.clone())
    }

    /// This install's device (the Mac app is one device).
    pub fn device(&self) -> Option<&oxplow_config::ThisDevice> {
        self.device.as_ref()
    }

    /// Open (or focus) `project` of the host at `origin` on another machine,
    /// as the device this Mac is there. **Blocking** while its daemon starts.
    pub fn open_remote(
        &self,
        app: &tauri::AppHandle,
        origin: &str,
        project: &str,
    ) -> Result<String, String> {
        use tauri::Manager;
        let entry = PathBuf::from(remote_entry(origin, project));
        if let Some(label) = self.registry.label_for(&entry) {
            if let Some(win) = app.get_webview_window(&label) {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
                return Ok(label);
            }
            self.registry.remove(&label);
        }
        let config_dir = oxplow_config::global_config_dir()
            .ok_or("no config folder for this user; set OXPLOW_HOME")?;
        let paired = oxplow_host::remote::list(&config_dir)
            .into_iter()
            .find(|h| h.origin == origin)
            .ok_or_else(|| format!("this Mac is not paired with {origin}; connect to it first"))?;
        let (host, opened) = tauri::async_runtime::block_on(oxplow_host::remote::open(
            self.secrets.as_ref(),
            origin,
            project,
        ))?;
        let label = next_project_label();
        let device = oxplow_config::ThisDevice {
            id: oxplow_domain::DeviceId::parse(&paired.device_id)
                .map_err(|_| format!("the id {origin} gave this Mac is not a device id"))?,
            name: paired.device_name.clone(),
        };
        let host_name = origin.split("://").nth(1).unwrap_or(origin);
        let built = build_shell_window(
            app,
            &label,
            &format!("{} — {host_name}", opened.name),
            &WindowContext {
                base: Some(&opened.base),
                token: Some(host.token()),
                kind: KIND_PROJECT,
                // Its files are on that machine, not this one.
                project_dir: None,
                device: Some(&device),
            },
        );
        if let Err(e) = built {
            self.release_remote(origin.to_string(), opened.id);
            return Err(format!("could not create the window: {e}"));
        }
        self.registry.insert_remote(&label, origin, &opened.id);
        self.write_session();
        tracing::info!(origin, project = %opened.id, label, "opened a project on another machine");
        Ok(label)
    }

    /// Let go of `project` on the host at `origin`, in the background.
    fn release_remote(&self, origin: String, project: String) {
        let Ok(host) = oxplow_host::remote::client(self.secrets.as_ref(), &origin) else {
            return;
        };
        tauri::async_runtime::spawn(async move {
            if let Err(e) = host.release(&project, "").await {
                tracing::warn!(origin, project, error = %e, "could not release the project there");
            }
        });
    }

    /// Let go of `project` on the host, in the background.
    fn release(&self, project: String) {
        let host = self.running_host();
        let (Some(host), Some(device)) = (host, self.device.clone()) else {
            return;
        };
        tauri::async_runtime::spawn(async move {
            if let Err(e) = host.release(&project, device.id.as_str()).await {
                tracing::warn!(project, error = %e, "could not release the project on the host");
            }
        });
    }

    /// A project window closed: forget it, release its hold, and update
    /// the restore set. Returns whether it was a project window at all
    /// (the launcher and setup are not; a project's opening window is).
    ///
    /// **The project's agents stop** when no other device holds it: closing
    /// the window is the person saying they're done with the project here.
    /// A tablet that holds it keeps it running. During a quit nothing is
    /// released: the host ends with the app.
    pub fn on_window_closed(&self, label: &str) -> bool {
        // An opening window counts as its project's: closing the last one
        // (its start failed) brings the launcher back. Closed by its
        // project's window, that window is open already.
        if self.opening.remove(label) {
            return true;
        }
        let Some(closed) = self.registry.remove(label) else {
            return false; // not a project window (launcher, setup)
        };
        match &closed.remote {
            // On another machine's host: closing the window is letting go
            // there; a quit lets go of nothing (the work goes on).
            Some(origin) if !self.is_quitting() => {
                self.release_remote(origin.clone(), closed.project.clone())
            }
            Some(_) => {}
            None if !self.is_quitting() => self.release(closed.project.clone()),
            None => {}
        }
        tracing::info!(project = %closed.dir.display(), label, "closed project window");
        // Closing one window while others are open means "I'm done with
        // this project" → drop it. Closing the LAST window is how you
        // exit, and the set you left behind is what should come back —
        // as is a full quit, which sets `quitting` first.
        if !self.is_quitting() && !self.registry.is_empty() {
            self.write_session();
        }
        true
    }

    /// Whether a closing window should leave the launcher in its place.
    ///
    /// The IntelliJ/Xcode rule: closing your last project drops you back
    /// to the picker rather than to an app with no windows and a dead
    /// menu bar. Closing the *launcher* is how you quit, so it doesn't
    /// reopen itself; and during a full quit nothing reopens at all.
    /// Pure; exported for tests.
    pub fn should_show_launcher(
        was_project: bool,
        remaining_windows: usize,
        quitting: bool,
    ) -> bool {
        was_project && remaining_windows == 0 && !quitting
    }

    /// Session entries worth reopening, in order: still on disk, still a
    /// project, no duplicates. Pure — the caller opens them.
    pub fn restorable(entries: &[String], is_project: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
        let mut seen = std::collections::HashSet::new();
        entries
            .iter()
            .map(|e| canonical(Path::new(e)))
            .filter(|dir| is_project(dir))
            .filter(|dir| seen.insert(dir.clone()))
            .collect()
    }

    /// Session entries that name a project on another machine's host, in
    /// order, once each. Pure.
    pub fn remote_restorable(entries: &[String]) -> Vec<(String, String)> {
        let mut seen = std::collections::HashSet::new();
        entries
            .iter()
            .filter_map(|e| parse_remote_entry(e))
            .filter(|r| seen.insert(r.clone()))
            .collect()
    }

    /// The restore set recorded at last exit.
    pub fn session_entries(&self) -> Vec<String> {
        self.session.as_ref().map(|s| s.list()).unwrap_or_default()
    }

    /// Mark a full app quit, freezing the restore set.
    pub fn begin_quit(&self) {
        self.quitting
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The quit was asked and said yes (or needed no asking).
    pub fn confirm_quit(&self) {
        self.quit_confirmed
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Start asking about a quit; false when one is being asked already.
    pub fn begin_asking_quit(&self) -> bool {
        !self
            .asking_quit
            .swap(true, std::sync::atomic::Ordering::SeqCst)
    }

    /// The question was answered "Cancel".
    pub fn end_asking_quit(&self) {
        self.asking_quit
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn quit_confirmed(&self) -> bool {
        self.quit_confirmed
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// What to ask before quitting, if another device has a window open
    /// on the app's host now. **Blocking** (one call to the host).
    pub fn quit_question_now(&self) -> Option<String> {
        let host = self.running_host()?;
        let connected = tauri::async_runtime::block_on(host.connected()).ok()?;
        quit_question(&connected, self.device().map(|d| d.id.as_str()))
    }

    /// Whether a full app quit is under way.
    pub fn is_quitting(&self) -> bool {
        self.quitting.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The app is ending: so is its host. Dropping it closes the host's
    /// lifeline; the host stops every daemon on its own. Nothing waits.
    pub fn end(&self) {
        // A host starting now holds the lock: never waited on. It ends with
        // the app anyway (its lifeline is this process's).
        let mut slot = match self.host.try_lock() {
            Ok(slot) => slot,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        if slot.take().is_some() {
            tracing::info!("the app is ending; so is its host");
        }
    }

    /// A window on another machine that did not open at the start (its host
    /// was away): kept in the restore set, so the next start tries again.
    pub fn keep_unrestored(&self, origin: &str, project: &str) {
        let entry = remote_entry(origin, project);
        let mut kept = self.unrestored.lock().unwrap_or_else(|e| e.into_inner());
        if !kept.contains(&entry) {
            kept.push(entry);
        }
    }

    /// Forget the windows of `origin` that did not open (the host was
    /// forgotten).
    pub fn forget_unrestored(&self, origin: &str) {
        self.unrestored
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|e| parse_remote_entry(e).is_none_or(|(o, _)| o != origin));
        self.write_session();
    }

    fn write_session(&self) {
        if let Some(session) = &self.session {
            let mut entries = self.registry.project_dirs();
            let opened: Vec<String> = entries.iter().map(|d| d.display().to_string()).collect();
            for kept in self
                .unrestored
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
            {
                if !opened.contains(kept) {
                    entries.push(PathBuf::from(kept));
                }
            }
            session.replace(&entries);
        }
    }
}

/// What quitting asks first, when another device than this Mac (`own`) has
/// a window open on its host: quitting ends the host, and their projects
/// with it. `None`: nothing to ask. Pure.
pub fn quit_question(
    connected: &[oxplow_host::access::Connected],
    own: Option<&str>,
) -> Option<String> {
    let others: Vec<&str> = connected
        .iter()
        .filter(|c| Some(c.device.as_str()) != own)
        .map(|c| c.name.as_str())
        .collect();
    let names = match others.as_slice() {
        [] => return None,
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    let verb = if others.len() == 1 { "is" } else { "are" };
    Some(format!(
        "{names} {verb} using Oxplow on this computer. Quitting stops their projects and agents too."
    ))
}

#[cfg(test)]
mod remote_tests {
    use super::*;

    /// A window on another machine's project is kept in the session as its
    /// address, and only such an entry reads back as one.
    #[test]
    fn a_remote_window_is_its_address_in_the_session() {
        let entry = remote_entry("https://server.ts.net:7400", "prj-1");
        assert_eq!(entry, "https://server.ts.net:7400/p/prj-1");
        assert_eq!(
            parse_remote_entry(&entry),
            Some(("https://server.ts.net:7400".into(), "prj-1".into()))
        );
        assert_eq!(parse_remote_entry("/Users/me/src/p"), None);
        assert_eq!(parse_remote_entry("https://x/p/"), None);
        let entries = vec![entry.clone(), "/Users/me/a".into(), entry];
        assert_eq!(ShellWindows::remote_restorable(&entries).len(), 1);
        assert!(ShellWindows::restorable(&entries, &|_| false).is_empty());

        let reg = WindowRegistry::default();
        reg.insert_remote("project-9", "https://server.ts.net:7400", "prj-1");
        reg.insert("project-1", Path::new("/a"), "prj-2");
        // What may act on this Mac asks this (`local_window_only`).
        assert!(reg.is_remote("project-9"));
        assert!(!reg.is_remote("project-1"));
        let w = reg.remove("project-9").unwrap();
        assert_eq!(w.remote.as_deref(), Some("https://server.ts.net:7400"));
    }
}

#[cfg(test)]
mod quit_tests {
    use super::*;
    use oxplow_host::access::Connected;

    fn on(device: &str, name: &str) -> Connected {
        Connected {
            device: device.into(),
            name: name.into(),
            kind: None,
        }
    }

    /// Quitting ends the host, every device's projects with it: when
    /// another device has a window open, the app asks first and names it.
    #[test]
    fn quit_asks_first_only_when_another_device_is_connected() {
        assert_eq!(quit_question(&[], Some("dev-mac")), None);
        assert_eq!(
            quit_question(&[on("dev-mac", "Studio")], Some("dev-mac")),
            None,
            "the Mac itself"
        );
        let asked = quit_question(
            &[
                on("dev-mac", "Studio"),
                on("dev-tab", "Tab S9"),
                on("dev-phone", "Phone"),
            ],
            Some("dev-mac"),
        )
        .unwrap();
        assert!(asked.contains("Tab S9 and Phone"), "{asked}");
        assert!(!asked.contains("Studio"), "{asked}");
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    #[test]
    fn a_window_can_be_found_by_the_project_it_shows() {
        let reg = WindowRegistry::default();
        reg.insert("project-1", Path::new("/a"), "prj-1");
        reg.insert("project-2", Path::new("/b"), "prj-1");
        assert_eq!(reg.label_for(Path::new("/b")).as_deref(), Some("project-2"));
        assert_eq!(reg.label_for(Path::new("/nope")), None);
    }

    /// The same project reached by two paths is one window. On macOS
    /// `/tmp` is a symlink to `/private/tmp`, so a dir picked in the
    /// file dialog and the same dir from a recents entry routinely
    /// differ as strings — without canonicalizing, "focus the window
    /// that already has this project" opens a second one, and the
    /// project's own instance lock then rejects its daemon.
    #[cfg(unix)]
    #[test]
    fn the_same_project_through_a_symlink_is_the_same_window() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("proj");
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link-to-proj");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let reg = WindowRegistry::default();
        reg.insert("project-1", &real, "prj-1");
        assert_eq!(
            reg.label_for(&link).as_deref(),
            Some("project-1"),
            "{} should resolve to the window holding {}",
            link.display(),
            real.display()
        );
    }

    #[test]
    fn closing_a_window_returns_its_project_and_forgets_it() {
        let reg = WindowRegistry::default();
        reg.insert("project-1", Path::new("/a"), "prj-1");
        let closed = reg.remove("project-1").unwrap();
        assert_eq!(closed.dir, Path::new("/a"));
        assert_eq!(closed.project, "prj-1", "the hold it let go of");
        assert!(reg.is_empty());
        assert_eq!(reg.remove("project-1"), None, "removing twice is a no-op");
    }

    #[test]
    fn closing_your_last_project_window_brings_up_the_launcher() {
        assert!(ShellWindows::should_show_launcher(true, 0, false));
    }

    /// Closing one of several is just closing a window — the others are
    /// still there to work in.
    #[test]
    fn closing_one_of_several_project_windows_opens_nothing() {
        assert!(!ShellWindows::should_show_launcher(true, 1, false));
        assert!(!ShellWindows::should_show_launcher(true, 3, false));
    }

    /// Closing the launcher is how you quit. Reopening it there would
    /// make the app unquittable by any route but Cmd-Q.
    #[test]
    fn closing_the_launcher_does_not_reopen_it() {
        assert!(!ShellWindows::should_show_launcher(false, 0, false));
    }

    /// During a full quit every window is torn down in turn; the last
    /// project window closing must not resurrect the app.
    #[test]
    fn quitting_never_reopens_the_launcher() {
        assert!(!ShellWindows::should_show_launcher(true, 0, true));
    }

    /// A session entry whose project was deleted (or was never one)
    /// must not be reopened — the daemon would refuse it and the user
    /// would get an error for a project they don't have any more.
    #[test]
    fn restore_skips_entries_that_are_no_longer_projects() {
        let entries = vec!["/gone".to_string(), "/still-here".to_string()];
        let kept = ShellWindows::restorable(&entries, &|dir| dir == Path::new("/still-here"));
        assert_eq!(kept, vec![PathBuf::from("/still-here")]);
    }

    /// The same project listed twice must open one window, not two —
    /// the second would find the project's instance lock held by the
    /// first one's daemon and fail.
    #[test]
    fn restore_opens_each_project_once() {
        let entries = vec!["/a".to_string(), "/b".to_string(), "/a".to_string()];
        let kept = ShellWindows::restorable(&entries, &|_| true);
        assert_eq!(kept, vec![PathBuf::from("/a"), PathBuf::from("/b")]);
    }

    #[test]
    fn restore_of_an_empty_session_opens_nothing() {
        assert!(ShellWindows::restorable(&[], &|_| true).is_empty());
    }

    /// The session restores in the order the windows were opened, so
    /// the registry has to preserve it — a hash map's iteration order
    /// would shuffle the restore set on every run.
    #[test]
    fn open_projects_come_back_in_the_order_they_were_opened() {
        let reg = WindowRegistry::default();
        for (label, dir) in [
            ("project-1", "/one"),
            ("project-2", "/two"),
            ("project-3", "/three"),
        ] {
            reg.insert(label, Path::new(dir), "prj-1");
        }
        assert_eq!(
            reg.project_dirs(),
            vec![
                PathBuf::from("/one"),
                PathBuf::from("/two"),
                PathBuf::from("/three")
            ]
        );

        reg.remove("project-2");
        assert_eq!(
            reg.project_dirs(),
            vec![PathBuf::from("/one"), PathBuf::from("/three")],
            "removing the middle window must not disturb the rest"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A project shows its opening window at once; a second open of it
    /// while its daemon starts finds that window instead of starting
    /// another. Once it is gone, an open starts again.
    #[test]
    fn a_project_has_one_opening_window_while_it_starts() {
        let tmp = tempfile::TempDir::new().unwrap();
        let opening = OpeningWindows::default();
        let first = opening
            .begin(tmp.path())
            .expect("the first open shows a window");
        assert!(is_opening_label(&first), "{first}");
        assert!(
            !is_project_label(&first),
            "an opening window is not the project's"
        );
        assert_eq!(opening.begin(tmp.path()), Err(first.clone()));
        assert!(opening.remove(&first));
        assert!(!opening.remove(&first), "already gone");
        let again = opening.begin(tmp.path()).expect("gone: a new open starts");
        assert_ne!(again, first);
    }

    fn take_over_question(dir: &Path) -> oxplow_config::local_state::Question {
        oxplow_config::local_state::Question {
            kind: oxplow_config::local_state::QuestionKind::TakeOver,
            checkout: dir.to_path_buf(),
            state: "prj-00000001".into(),
            recorded_path: PathBuf::from("/old/app"),
            recorded_project: Some("p-1".into()),
            text: "Take over the state of app from /old/app?".into(),
        }
    }

    /// The host's question waits on the opening window until the person
    /// answers; the answer takes it once, and the window is starting again.
    #[test]
    fn a_question_waits_on_the_opening_window_for_one_answer() {
        let tmp = tempfile::TempDir::new().unwrap();
        let opening = OpeningWindows::default();
        let label = opening.begin(tmp.path()).unwrap();
        let q = take_over_question(tmp.path());
        opening.ask(&label, q.clone());
        assert_eq!(opening.question(&label), Some(q.clone()));
        assert_eq!(opening.failure(&label), None, "a question is no failure");
        assert_eq!(
            opening.take_question(&label),
            Some((canonical(tmp.path()), q))
        );
        assert_eq!(opening.take_question(&label), None, "answered once");
        assert_eq!(opening.question(&label), None);
        assert!(opening.is_opening(tmp.path()), "still opening");
    }

    /// An open that finds its window gone lets go of the project only when
    /// no other open of it wants the hold (they share one: a hold is a
    /// device and a project, not a count).
    #[test]
    fn a_second_open_of_the_project_is_seen_while_the_first_finishes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let opening = OpeningWindows::default();
        let first = opening.begin(tmp.path()).unwrap();
        assert!(opening.is_opening(tmp.path()));
        assert!(opening.remove(&first));
        assert!(!opening.is_opening(tmp.path()), "nothing opens it now");
        opening.begin(tmp.path()).unwrap();
        assert!(opening.is_opening(tmp.path()), "the second open wants it");
    }

    /// A start that failed stays told: the window asks when it is ready,
    /// so a failure before it listened is never lost.
    #[test]
    fn an_opening_window_reads_why_its_start_failed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let opening = OpeningWindows::default();
        let label = opening.begin(tmp.path()).unwrap();
        assert_eq!(opening.failure(&label), None);
        opening.fail(&label, "the host did not start");
        assert_eq!(
            opening.failure(&label).as_deref(),
            Some("the host did not start")
        );
        assert_eq!(opening.failure("opening-999999"), None);
    }

    #[test]
    fn opening_labels_are_strict() {
        assert!(!is_opening_label("opening-"));
        assert!(!is_opening_label("opening-x"));
        assert!(!is_opening_label(LAUNCHER_LABEL));
        assert!(!is_opening_label("project-3"));
    }

    #[test]
    fn project_labels_are_unique_and_recognized() {
        let first = next_project_label();
        let second = next_project_label();
        assert_ne!(first, second);
        assert!(is_project_label(&first));
        assert!(is_project_label(&second));
    }

    #[test]
    fn is_project_label_rejects_the_other_window_kinds() {
        assert!(!is_project_label(LAUNCHER_LABEL));
        assert!(!is_project_label(SETUP_LABEL));
    }

    #[test]
    fn is_project_label_rejects_near_misses() {
        assert!(!is_project_label("project-"));
        assert!(!is_project_label("project-x"));
        assert!(!is_project_label("project-1a"));
        assert!(!is_project_label("projectile"));
        assert!(!is_project_label(""));
    }

    #[test]
    fn project_window_title_is_the_project_directory_name() {
        assert_eq!(
            project_window_title(Path::new("/Users/me/src/oxplow")),
            "oxplow"
        );
    }

    /// A root path has no file name; falling back to the whole path
    /// beats an empty title.
    #[test]
    fn project_window_title_falls_back_to_the_path() {
        assert_eq!(project_window_title(Path::new("/")), "/");
    }

    /// The launcher has no project and no daemon. The renderer must see
    /// an explicit null, not a missing key, so it can tell "no backend"
    /// from "the shell forgot to inject anything".
    #[test]
    fn initialization_script_states_a_null_base_for_the_launcher() {
        let script = initialization_script(&WindowContext {
            base: None,
            token: None,
            kind: KIND_LAUNCHER,
            project_dir: None,
            device: None,
        });
        assert!(script.contains("window.__OXPLOW__ ="), "{script}");
        assert!(script.contains("\"device\":null"), "{script}");
        assert!(script.contains("\"base\":null"), "{script}");
        assert!(script.contains("\"kind\":\"launcher\""), "{script}");
        assert!(script.contains("\"projectDir\":null"), "{script}");
    }

    #[test]
    fn initialization_script_carries_the_daemon_base_and_project() {
        let device = oxplow_config::ThisDevice {
            id: oxplow_domain::DeviceId::parse("dev-1b4e28ba-2fa1-11d2-883f-0016d3cca427").unwrap(),
            name: "Studio".into(),
        };
        let script = initialization_script(&WindowContext {
            base: Some("http://127.0.0.1:60331"),
            token: Some("t0k"),
            kind: KIND_PROJECT,
            project_dir: Some("/Users/me/src/oxplow"),
            device: Some(&device),
        });
        // The Mac app is one device for all its windows: each project
        // window is told which, and sends it on every request.
        assert!(
            script.contains(
                "\"device\":{\"id\":\"dev-1b4e28ba-2fa1-11d2-883f-0016d3cca427\",\"name\":\"Studio\"}"
            ),
            "{script}"
        );
        assert!(
            script.contains("\"base\":\"http://127.0.0.1:60331\""),
            "{script}"
        );
        assert!(
            script.contains("\"projectDir\":\"/Users/me/src/oxplow\""),
            "{script}"
        );
        assert!(script.contains("\"token\":\"t0k\""), "{script}");
    }

    /// The base is interpolated into a page script, so it goes through
    /// JSON encoding rather than string formatting: a quote in the URL
    /// must not be able to close the literal and run as code.
    #[test]
    fn initialization_script_escapes_its_payload() {
        let hostile = "http://x\";alert(1);//";
        let script = initialization_script(&WindowContext {
            base: Some(hostile),
            token: None,
            kind: KIND_LAUNCHER,
            project_dir: None,
            device: None,
        });
        let payload = script
            .strip_prefix("window.__OXPLOW__ = Object.freeze(")
            .and_then(|s| s.strip_suffix(");"))
            .expect("script shape");
        let parsed: serde_json::Value =
            serde_json::from_str(payload).expect("payload is valid JSON");
        assert_eq!(parsed["base"], hostile, "the URL survives intact");
        assert!(
            !payload.contains("x\";"),
            "the quote must be escaped, not closing the literal: {payload}"
        );
    }
}
