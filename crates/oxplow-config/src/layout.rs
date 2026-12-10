//! Where one checkout's files are: what the team shares, in the checkout's
//! `.oxplow/`, and what is this machine's own, in the checkout's local-state
//! folder ([`crate::local_state`]). Every path to either is built here, so no
//! code joins `.oxplow` by hand (`.context/architecture.md` "Local state
//! never lives in the checkout").

use std::path::{Path, PathBuf};

/// One checkout's paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    checkout: PathBuf,
    state: PathBuf,
}

impl Layout {
    /// A checkout whose local state is in `state`.
    pub fn new(checkout: impl Into<PathBuf>, state: impl Into<PathBuf>) -> Self {
        Self {
            checkout: checkout.into(),
            state: state.into(),
        }
    }

    /// A checkout whose local state is in its own `.oxplow/`: for tests and
    /// the SDK's throwaway projects only, where no commit is trusted for
    /// anything. A person's project keeps its state under the home.
    pub fn in_checkout(checkout: impl Into<PathBuf>) -> Self {
        let checkout = checkout.into();
        let state = checkout.join(crate::OXPLOW_STATE_DIR);
        Self { checkout, state }
    }

    /// Another checkout of the same project (a stream's worktree), with this
    /// one's local state: a worktree has none of its own.
    pub fn with_checkout(&self, checkout: impl Into<PathBuf>) -> Self {
        Self {
            checkout: checkout.into(),
            state: self.state.clone(),
        }
    }

    // --- The checkout: what the team shares.

    /// The checkout's folder.
    pub fn checkout(&self) -> &Path {
        &self.checkout
    }

    /// The checkout's `.oxplow/`: shared config, extension sources, marker
    /// files.
    pub fn shared_dir(&self) -> PathBuf {
        self.checkout.join(crate::OXPLOW_STATE_DIR)
    }

    /// The lock in the checkout's `.oxplow/` that the process running the
    /// project holds beside its [`instance_lock`](Self::instance_lock), so
    /// that two homes never open one checkout at once. Trusted for nothing. None when the
    /// state is the checkout's own folder: the instance lock is that lock.
    pub fn checkout_lock(&self) -> Option<PathBuf> {
        let shared = self.shared_dir();
        (self.state != shared).then(|| shared.join("instance.lock"))
    }

    /// `.oxplow/project.yaml`.
    pub fn project_config(&self) -> PathBuf {
        crate::config_path(&self.checkout)
    }

    // --- The local-state folder: this machine's own.

    /// The local-state folder.
    pub fn state_dir(&self) -> &Path {
        &self.state
    }

    /// What names this project on this machine, for what is kept under its
    /// name outside the folder (its secrets): the local-state folder's, so a
    /// checkout that moves keeps it and another at its old path never gets
    /// it. Every worktree of the project shares it.
    pub fn state_id(&self) -> String {
        use sha2::{Digest, Sha256};
        let parent = self.state.parent().and_then(Path::file_name);
        if parent == Some(std::ffi::OsStr::new(crate::local_state::PROJECTS_DIR)) {
            if let Some(id) = self.state.file_name() {
                return id.to_string_lossy().into_owned();
            }
        }
        // A test's, anywhere.
        let state = crate::settings::identity_path(&self.state);
        hex::encode(&Sha256::digest(state.to_string_lossy().as_bytes())[..8])
    }

    /// The project's database.
    pub fn db(&self) -> PathBuf {
        self.state.join("local.sqlite")
    }

    /// The local settings level.
    pub fn local_settings(&self) -> PathBuf {
        self.state.join(crate::LOCAL_CONFIG_FILE)
    }

    /// The lock one oxplow process per checkout holds.
    pub fn instance_lock(&self) -> PathBuf {
        self.state.join("instance.lock")
    }

    /// Where a running daemon says how to reach it.
    pub fn daemon_info(&self) -> PathBuf {
        self.state.join("daemon.json")
    }

    /// The daemon's logs and stall samples.
    pub fn logs(&self) -> PathBuf {
        self.state.join("logs")
    }

    /// File snapshot contents.
    pub fn snapshots(&self) -> PathBuf {
        self.state.join("snapshots")
    }

    /// Each extension's own SQLite store.
    pub fn extension_stores(&self) -> PathBuf {
        self.state.join("extensions-data")
    }

    /// Deployed extensions, `<name>/<hash>/`.
    pub fn deployments(&self) -> PathBuf {
        self.state.join("runtime").join("extensions")
    }

    /// What oxplow writes for agent harnesses to read (plugins, skills).
    pub fn harness_runtime(&self) -> PathBuf {
        self.state.join("runtime")
    }

    /// Scratch files (the `temp` filesystem).
    pub fn temp(&self) -> PathBuf {
        self.state.join("runtime").join("temp")
    }

    /// Installed language servers.
    pub fn lsp(&self) -> PathBuf {
        self.state.join("lsp")
    }

    /// Language server downloads.
    pub fn lsp_cache(&self) -> PathBuf {
        self.state.join("lsp-cache")
    }

    /// Machine-global files when the machine has no global config folder.
    pub fn global_fallback(&self) -> PathBuf {
        self.state.join("global")
    }

    /// The folders extensions declare in the project's local state
    /// (`files:` with `root: local`, oxwiki's pages): the base of that root.
    pub fn extension_files(&self) -> PathBuf {
        self.state.join("extension-files")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_projects_name_is_its_state_folders() {
        let id = |checkout: &str, state: &str| Layout::new(checkout, state).state_id();
        assert_eq!(id("/work/app", "/home/projects/prj-1"), "prj-1");
        assert_eq!(id("/work/moved", "/home/projects/prj-1"), "prj-1");
        let (a, b) = (
            Layout::in_checkout("/work/a"),
            Layout::in_checkout("/work/b"),
        );
        assert_ne!(a.state_id(), b.state_id());
        assert_eq!(a.with_checkout("/work/tree").state_id(), a.state_id());
    }

    /// Every local path is under the state folder; only shared ones are in
    /// the checkout.
    #[test]
    fn local_paths_are_under_the_state_folder() {
        let layout = Layout::new("/work/app", "/home/projects/prj-1");
        for local in [
            layout.db(),
            layout.local_settings(),
            layout.instance_lock(),
            layout.daemon_info(),
            layout.logs(),
            layout.snapshots(),
            layout.extension_stores(),
            layout.deployments(),
            layout.harness_runtime(),
            layout.temp(),
            layout.lsp(),
            layout.lsp_cache(),
            layout.global_fallback(),
            layout.extension_files(),
        ] {
            assert!(local.starts_with("/home/projects/prj-1"), "{local:?}");
        }
        assert_eq!(
            layout.project_config(),
            Path::new("/work/app/.oxplow/project.yaml")
        );
        assert_eq!(layout.shared_dir(), Path::new("/work/app/.oxplow"));
        assert_eq!(
            layout.extension_files(),
            Path::new("/home/projects/prj-1/extension-files")
        );
    }

    #[test]
    fn a_worktree_shares_the_projects_state() {
        let layout = Layout::new("/work/app", "/home/projects/prj-1");
        let worktree = layout.with_checkout("/work/app-feature");
        assert_eq!(worktree.state_dir(), layout.state_dir());
        assert_eq!(
            worktree.project_config(),
            Path::new("/work/app-feature/.oxplow/project.yaml")
        );
    }

    #[test]
    fn in_checkout_keeps_state_in_dot_oxplow() {
        let layout = Layout::in_checkout("/work/app");
        assert_eq!(layout.state_dir(), Path::new("/work/app/.oxplow"));
        assert_eq!(layout.db(), Path::new("/work/app/.oxplow/local.sqlite"));
        assert_eq!(
            layout.checkout_lock(),
            None,
            "the instance lock is that lock"
        );
    }

    /// The checkout keeps a lock of its own, so two homes never open one
    /// checkout at once.
    #[test]
    fn the_checkout_has_its_own_lock() {
        let layout = Layout::new("/work/app", "/home/projects/prj-1");
        assert_eq!(
            layout.checkout_lock(),
            Some(PathBuf::from("/work/app/.oxplow/instance.lock"))
        );
    }
}
