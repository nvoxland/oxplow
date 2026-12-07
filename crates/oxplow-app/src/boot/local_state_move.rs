//! Opening a project's local state: its folder under the home
//! ([`oxplow_config::local_state`]), and the one-time move of what an older
//! oxplow kept in the checkout's `.oxplow/` (`.context/architecture.md`
//! "Local state never lives in the checkout").
//!
//! The move is in steps, a marker in the state folder recording the last
//! one done: step 1 moves oxplow's own files ([`LOCAL_ITEMS`]); step 2 moves
//! every other folder directly in `.oxplow/` (an extension's own, such as
//! oxwiki's pages) into the extension files (`Layout::extension_files`),
//! leaving what stays shared ([`KEPT_DIRS`]).
//!
//! The move takes only what git doesn't track. A person's own local files
//! are ignored and untracked; a file a commit put there (a repo can
//! force-add ignored files, and a checkout writes them) is the repo's, so it
//! is never moved into the state the person trusts. After the move nothing
//! is read from the checkout: what is left there is only reported
//! ([`strays`]).

use std::path::{Path, PathBuf};

use oxplow_config::layout::Layout;

/// What an older oxplow kept in the checkout's `.oxplow/`, as names under it.
pub const LOCAL_ITEMS: &[&str] = &[
    "local.sqlite",
    "local.sqlite-wal",
    "local.sqlite-shm",
    "local.yaml",
    "logs",
    "snapshots",
    "extensions-data",
    "runtime",
    "lsp",
    "lsp-cache",
    "global",
];

/// Left by an older oxplow and of no use: removed from the checkout when
/// untracked, never moved.
const SPENT_ITEMS: &[&str] = &[
    "local.yaml.lock",
    "instance.lock",
    "daemon.json",
    "oxplow.db",
    "install.lock",
];

/// Folders directly in `.oxplow/` that step 2 never moves into the extension
/// files: what the team shares (`extensions`, the extensions' sources),
/// oxplow's own (step 1's [`LOCAL_ITEMS`] and [`SPENT_ITEMS`] are left out by
/// name too), and folders of an older oxplow that were never an extension's.
pub const KEPT_DIRS: &[&str] = &["extensions", "blobs", "objects", "global-config"];

/// Written in the state folder as the move goes: the last step done (empty
/// is step 1, as the first oxplow to move wrote it).
const MOVED_MARKER: &str = "moved-from-checkout";

/// The step a move that is done has reached.
const LAST_STEP: u32 = 2;

/// Held in the state folder while a process moves into it.
const MOVE_LOCK: &str = "move.lock";

/// The project at `checkout`, its local state under `home`, moved there
/// from the checkout first if an older oxplow kept it there.
pub fn open_in(checkout: &Path, home: &Path) -> std::io::Result<crate::AppLayout> {
    let state = oxplow_config::local_state::resolve(home, checkout)?;
    let layout = Layout::new(&state.checkout, &state.dir);
    move_from_checkout(&layout)?;
    Ok(crate::AppLayout::new(layout))
}

/// [`open_in`] under the machine's home ([`oxplow_config::global_config_dir`]).
pub fn open(checkout: &Path) -> std::io::Result<crate::AppLayout> {
    open_in(checkout, &machine_home()?)
}

/// The paths of the project at `checkout`, its local state under `home`,
/// with nothing made or moved: for a process that only reads, or starts
/// the daemon that moves ([`open_in`]). A checkout no oxplow opened yet has
/// no state folder; its paths then name the one it will get, and read as
/// empty.
pub fn layout_in(checkout: &Path, home: &Path) -> std::io::Result<Layout> {
    let state = oxplow_config::local_state::locate(home, checkout)?;
    Ok(Layout::new(&state.checkout, &state.dir))
}

/// [`layout_in`] under the machine's home.
pub fn layout(checkout: &Path) -> std::io::Result<Layout> {
    layout_in(checkout, &machine_home()?)
}

/// [`layout`] for a reader that goes on without local state and may write
/// a cache into it (a standalone extension catalog writes the extensions
/// that ship with oxplow there).
pub fn layout_for_reading(checkout: &Path) -> Layout {
    match machine_home() {
        Ok(home) => layout_for_reading_in(checkout, &home),
        Err(_) => Layout::new(checkout, unopened(None)),
    }
}

/// [`layout_for_reading`] under `home`: the checkout's state folder once a
/// daemon moved into it. Before that, a folder of its own in the temp
/// folder, so nothing is made under the home where the move would go.
pub fn layout_for_reading_in(checkout: &Path, home: &Path) -> Layout {
    match oxplow_config::local_state::find(home, checkout) {
        Ok(Some(state)) if state.dir.join(MOVED_MARKER).exists() => {
            Layout::new(&state.checkout, &state.dir)
        }
        Ok(Some(state)) => Layout::new(&state.checkout, unopened(Some(&state.id))),
        _ => {
            let id = oxplow_config::local_state::locate(home, checkout)
                .ok()
                .map(|s| s.id);
            Layout::new(checkout, unopened(id.as_deref()))
        }
    }
}

/// A checkout's stand-in state folder in the temp folder.
fn unopened(id: Option<&str>) -> PathBuf {
    std::env::temp_dir()
        .join("oxplow-unopened")
        .join(id.unwrap_or("unlocated"))
}

fn machine_home() -> std::io::Result<PathBuf> {
    oxplow_config::global_config_dir().ok_or_else(|| {
        std::io::Error::other("this machine has no config folder to keep oxplow's state in")
    })
}

/// The local files git tracks under the checkout's `.oxplow/`, as paths
/// relative to the checkout. None when the checkout is no git repository.
fn tracked(checkout: &Path) -> std::collections::BTreeSet<PathBuf> {
    crate::vcs::GitProvider::tracked_under(checkout, Path::new(oxplow_config::OXPLOW_STATE_DIR))
}

/// Whether git tracks `item` (a name under `.oxplow/`) or anything in it.
fn is_tracked(tracked: &std::collections::BTreeSet<PathBuf>, item: &str) -> bool {
    let path = Path::new(oxplow_config::OXPLOW_STATE_DIR).join(item);
    tracked.iter().any(|t| t.starts_with(&path))
}

/// The step the move of `state` has done: 0 before any.
fn step_done(state: &Path) -> u32 {
    match std::fs::read_to_string(state.join(MOVED_MARKER)) {
        Err(_) => 0,
        Ok(text) => text.trim().parse().unwrap_or(1),
    }
}

/// Whether the folder `name` directly in `.oxplow/` is one step 2 moves: an
/// extension's own, not one that stays shared or is oxplow's.
fn is_extension_folder(name: &str) -> bool {
    !name.starts_with('.')
        && !KEPT_DIRS.contains(&name)
        && !LOCAL_ITEMS.contains(&name)
        && !SPENT_ITEMS.contains(&name)
}

/// The folders directly in the checkout's `.oxplow/` that step 2 moves, by
/// name, sorted.
fn extension_folders(old: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(old)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| is_extension_folder(name))
        .collect();
    names.sort();
    names
}

/// Move what an older oxplow kept in the checkout into `layout`'s state
/// folder, each step once. Resumes a move cut short; refuses while an older
/// oxplow holds the checkout's own instance lock.
pub fn move_from_checkout(layout: &Layout) -> std::io::Result<()> {
    use fs2::FileExt;
    let state = layout.state_dir();
    if step_done(state) >= LAST_STEP {
        return Ok(());
    }
    std::fs::create_dir_all(state)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state.join(MOVE_LOCK))?;
    lock.lock_exclusive()?;
    let done = step_done(state);
    if done >= LAST_STEP {
        return Ok(());
    }
    let old = layout.shared_dir();
    if let Ok(held) = std::fs::OpenOptions::new()
        .write(true)
        .open(old.join("instance.lock"))
    {
        if held.try_lock_exclusive().is_err() {
            return Err(std::io::Error::other(format!(
                "an older oxplow has {} open; quit it first",
                layout.checkout().display()
            )));
        }
    }
    let tracked = tracked(layout.checkout());
    if done < 1 {
        for item in LOCAL_ITEMS {
            let from = old.join(item);
            if !from.exists() || is_tracked(&tracked, item) {
                continue;
            }
            move_item(&from, &state.join(item))?;
        }
        for item in SPENT_ITEMS {
            let path = old.join(item);
            if path.is_file() && !is_tracked(&tracked, item) {
                std::fs::remove_file(&path)?;
            }
        }
        std::fs::write(state.join(MOVED_MARKER), b"1")?;
    }
    let files = layout.extension_files();
    for name in extension_folders(&old) {
        if is_tracked(&tracked, &name) {
            continue;
        }
        std::fs::create_dir_all(&files)?;
        move_item(&old.join(&name), &files.join(&name))?;
    }
    std::fs::write(state.join(MOVED_MARKER), LAST_STEP.to_string())?;
    Ok(())
}

/// Move `from` to `to`: a rename, or across volumes a copy beside `to`
/// renamed into place, marked whole, and then the original removed. A `to`
/// already there without that mark is not this move's: the original stays,
/// a stray the person is told about.
fn move_item(from: &Path, to: &Path) -> std::io::Result<()> {
    if to.exists() {
        if copied_mark(to).exists() {
            remove(from)?;
            std::fs::remove_file(copied_mark(to))?;
        } else {
            tracing::warn!(
                "local state: {} is already in {}; leaving {} in the checkout",
                to.file_name().unwrap_or_default().to_string_lossy(),
                to.parent().unwrap_or(to).display(),
                from.display()
            );
        }
        return Ok(());
    }
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            let partial = to.with_extension("partial");
            let _ = remove(&partial);
            copy(from, &partial)?;
            std::fs::rename(&partial, to)?;
            mark_copied(to)?;
            remove(from)?;
            std::fs::remove_file(copied_mark(to))
        }
        Err(e) => Err(e),
    }
}

/// Says `to` is a whole copy whose original may go.
fn copied_mark(to: &Path) -> PathBuf {
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    to.with_file_name(format!(".{name}.copied"))
}

fn mark_copied(to: &Path) -> std::io::Result<()> {
    std::fs::write(copied_mark(to), b"")
}

fn remove(path: &Path) -> std::io::Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to)?;
        std::fs::File::open(to)?.sync_all()
    }
}

/// Local files still in the checkout's `.oxplow/` that oxplow doesn't read:
/// left by a cut-off move, put there by a commit, or an extension's folder
/// made after the move. As paths relative to
/// the checkout.
pub fn strays(layout: &Layout) -> Vec<PathBuf> {
    let old = layout.shared_dir();
    // A layout whose state is the checkout's own (a test's, a throwaway's)
    // reads them.
    if layout.state_dir() == old {
        return Vec::new();
    }
    let extension_folders = extension_folders(&old);
    LOCAL_ITEMS
        .iter()
        .chain(SPENT_ITEMS)
        .copied()
        .filter(|item| old.join(item).exists())
        .chain(extension_folders.iter().map(String::as_str))
        .map(|item| Path::new(oxplow_config::OXPLOW_STATE_DIR).join(item))
        .collect()
}

/// The kind of the notice that names local files left in the checkout.
pub const STRAYS_KIND: &str = "oxplow/local-state-strays";

/// Tell the person which local files are still in the checkout of
/// `layout` ([`strays`]) and that oxplow doesn't read them: a warning in
/// the log and a notice in Alerts, once for each set of files.
pub async fn report_strays(svc: &crate::Services, layout: &Layout) {
    let found = strays(layout);
    if found.is_empty() {
        return;
    }
    let names: Vec<String> = found
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    tracing::warn!(
        files = %names.join(", "),
        state = %layout.state_dir().display(),
        "local files left in the checkout: oxplow doesn't read them"
    );
    if let Err(error) = tell_strays(svc, layout, &names).await {
        tracing::warn!(%error, "telling the person about local files left in the checkout failed");
    }
}

async fn tell_strays(
    svc: &crate::Services,
    layout: &Layout,
    names: &[String],
) -> Result<(), oxplow_domain::DomainError> {
    // A notice is the person's on a thread: the project's first.
    let Some(thread) = svc
        .db
        .read(|c| {
            c.query_row("SELECT id FROM threads ORDER BY id LIMIT 1", [], |r| {
                r.get::<_, i64>(0)
            })
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(oxplow_db::map_sql_err(e)),
            })
        })
        .await?
    else {
        return Ok(());
    };
    let list = names
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ");
    svc.nudge_store
        .record(oxplow_db::NewAgentNudge {
            thread_id: oxplow_domain::ThreadId::new(thread).to_string(),
            kind: STRAYS_KIND.into(),
            message: format!(
                "Local files are still in this checkout: {list}. oxplow doesn't read them: \
                 its local state is in {}. They were left by an older oxplow or put there by \
                 a commit; delete them once you have what you need from them.",
                layout.state_dir().display()
            ),
            trigger: None,
            turn_id: None,
            // Once for each set of files.
            cause: Some(format!("strays:{}", names.join(","))),
            audience: oxplow_db::Audience::Person,
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn git_init(dir: &Path) -> git2::Repository {
        git2::Repository::init(dir).unwrap()
    }

    fn track(repo: &git2::Repository, rel: &str) {
        let mut index = repo.index().unwrap();
        index.add_path(Path::new(rel)).unwrap();
        index.write().unwrap();
    }

    /// An older oxplow's state moves out of the checkout, whole, and the
    /// checkout keeps only what the team shares.
    #[test]
    fn an_older_checkouts_state_moves_to_the_home() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(
            &checkout,
            ".oxplow/project.yaml",
            "oxplow.projectName: App\n",
        );
        write(&checkout, ".oxplow/local.sqlite", "db");
        write(&checkout, ".oxplow/local.yaml", "oxplow.x.y: 1\n");
        write(
            &checkout,
            ".oxplow/runtime/extensions/acme/h1/extension.yaml",
            "e",
        );
        write(&checkout, ".oxplow/extensions-data/acme.sqlite", "s");
        write(&checkout, ".oxplow/instance.lock", "");
        write(
            &checkout,
            ".oxplow/extensions/mine/extension.yaml",
            "source",
        );

        let layout = open_in(&checkout, &home).unwrap().paths;

        assert!(layout.state_dir().starts_with(&home));
        assert_eq!(std::fs::read_to_string(layout.db()).unwrap(), "db");
        assert_eq!(
            std::fs::read_to_string(layout.local_settings()).unwrap(),
            "oxplow.x.y: 1\n"
        );
        assert!(layout
            .deployments()
            .join("acme/h1/extension.yaml")
            .is_file());
        assert!(layout.extension_stores().join("acme.sqlite").is_file());
        assert_eq!(strays(&layout), Vec::<PathBuf>::new());
        assert!(checkout.join(".oxplow/project.yaml").is_file());
        assert!(checkout
            .join(".oxplow/extensions/mine/extension.yaml")
            .is_file());
    }

    /// A local file a commit put in the checkout is the repo's: it is never
    /// moved into the person's state, and it is reported.
    #[test]
    fn a_committed_local_file_is_not_moved() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        let repo = git_init(&checkout);
        write(&checkout, ".oxplow/local.sqlite", "planted");
        write(
            &checkout,
            ".oxplow/runtime/extensions/oxplow-foundation/h/pages/zz.yaml",
            "planted",
        );
        track(&repo, ".oxplow/local.sqlite");
        track(
            &repo,
            ".oxplow/runtime/extensions/oxplow-foundation/h/pages/zz.yaml",
        );

        let layout = open_in(&checkout, &home).unwrap().paths;

        assert!(!layout.db().exists());
        assert!(!layout.deployments().exists());
        assert_eq!(
            strays(&layout),
            vec![
                PathBuf::from(".oxplow/local.sqlite"),
                PathBuf::from(".oxplow/runtime")
            ]
        );
    }

    /// Once moved, nothing more is taken from the checkout: a file that
    /// appears there later stays there, reported.
    #[test]
    fn after_the_move_the_checkout_is_never_read_again() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(&checkout, ".oxplow/local.sqlite", "mine");
        let layout = open_in(&checkout, &home).unwrap().paths;
        write(&checkout, ".oxplow/local.sqlite", "later");
        write(&checkout, ".oxplow/local.yaml", "later");
        let again = open_in(&checkout, &home).unwrap().paths;
        assert_eq!(again, layout);
        assert_eq!(std::fs::read_to_string(layout.db()).unwrap(), "mine");
        assert!(!layout.local_settings().exists());
        assert_eq!(strays(&layout).len(), 2);
    }

    /// A caller that must not move files gets the same paths, leaves
    /// nothing behind, and the checkout keeps what an older oxplow left
    /// there.
    #[test]
    fn layout_in_makes_and_moves_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(&checkout, ".oxplow/local.sqlite", "db");
        let layout = layout_in(&checkout, &home).unwrap();
        assert!(!home.exists(), "nothing made");
        assert!(layout.state_dir().starts_with(&home));
        assert!(!layout.db().exists());
        assert!(checkout.join(".oxplow/local.sqlite").is_file());
        assert_eq!(open_in(&checkout, &home).unwrap().paths, layout);
    }

    /// Local files left in the checkout are told to the person once, as a
    /// notice naming them; a layout whose state is the checkout has none.
    #[tokio::test]
    async fn strays_are_told_to_the_person_once() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let checkout = fx.svc.layout.project_dir.clone();
        assert!(strays(&Layout::in_checkout(&checkout)).is_empty());
        let elsewhere = tempfile::tempdir().unwrap();
        let layout = Layout::new(&checkout, elsewhere.path());
        write(&checkout, ".oxplow/local.yaml", "planted");
        report_strays(&fx.svc, &layout).await;
        report_strays(&fx.svc, &layout).await;
        let told: Vec<String> = fx
            .svc
            .db
            .read(|c| {
                let mut q = c
                    .prepare("SELECT message FROM agent_nudge WHERE kind = ?1")
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = q
                    .query_map([STRAYS_KIND], |r| r.get::<_, String>(0))
                    .map_err(oxplow_db::map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err);
                rows
            })
            .await
            .unwrap();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].contains(".oxplow/local.yaml") && told[0].contains("doesn't read"),
            "{}",
            told[0]
        );
    }

    /// A reader that may write a cache (a standalone catalog writes the
    /// shipped extensions) writes nothing under the home until a daemon
    /// has moved into the state folder; then it reads that folder.
    #[test]
    fn a_reader_writes_nothing_under_the_home_before_the_move() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(&checkout, ".oxplow/local.sqlite", "db");
        let before = layout_for_reading_in(&checkout, &home);
        assert!(!before.state_dir().starts_with(&home), "{before:?}");
        assert!(!home.exists());
        let opened = open_in(&checkout, &home).unwrap().paths;
        assert_eq!(layout_for_reading_in(&checkout, &home), opened);
    }

    /// A move cut short goes on where it stopped.
    #[test]
    fn a_cut_short_move_resumes() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(&checkout, ".oxplow/local.sqlite", "db");
        write(&checkout, ".oxplow/local.yaml", "settings");
        let state = oxplow_config::local_state::resolve(&home, &checkout).unwrap();
        // The first run moved the database and stopped.
        std::fs::rename(
            checkout.join(".oxplow/local.sqlite"),
            state.dir.join("local.sqlite"),
        )
        .unwrap();
        let layout = open_in(&checkout, &home).unwrap().paths;
        assert_eq!(std::fs::read_to_string(layout.db()).unwrap(), "db");
        assert_eq!(
            std::fs::read_to_string(layout.local_settings()).unwrap(),
            "settings"
        );
        assert!(strays(&layout).is_empty());
    }

    /// Something already in the state folder is not taken for an earlier
    /// copy: the checkout's own files stay, reported as strays, never lost.
    #[test]
    fn a_file_already_in_the_state_folder_keeps_the_checkouts_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(&checkout, ".oxplow/local.yaml", "the person's settings");
        let state = oxplow_config::local_state::resolve(&home, &checkout).unwrap();
        write(&state.dir, "local.yaml", "written before the move");
        let layout = open_in(&checkout, &home).unwrap().paths;
        assert_eq!(
            std::fs::read_to_string(checkout.join(".oxplow/local.yaml")).unwrap(),
            "the person's settings"
        );
        assert_eq!(strays(&layout), vec![PathBuf::from(".oxplow/local.yaml")]);
    }

    /// A copy across volumes that stopped after the copy was in place
    /// removes the original on the next run.
    #[test]
    fn a_finished_copy_removes_the_original_on_resume() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("from");
        let to = tmp.path().join("state").join("logs");
        write(&from, "a.log", "x");
        copy(&from, &to).unwrap();
        mark_copied(&to).unwrap();
        move_item(&from, &to).unwrap();
        assert!(!from.exists());
        assert_eq!(std::fs::read_to_string(to.join("a.log")).unwrap(), "x");
    }

    /// An older oxplow still running has the files open: no move.
    #[test]
    fn a_running_older_oxplow_stops_the_move() {
        use fs2::FileExt;
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(&checkout, ".oxplow/local.sqlite", "db");
        write(&checkout, ".oxplow/instance.lock", "");
        let held = std::fs::OpenOptions::new()
            .write(true)
            .open(checkout.join(".oxplow/instance.lock"))
            .unwrap();
        held.lock_exclusive().unwrap();
        let err = open_in(&checkout, &home).unwrap_err();
        assert!(err.to_string().contains("older oxplow"), "{err}");
        assert!(checkout.join(".oxplow/local.sqlite").is_file());
        drop(held);
        let layout = open_in(&checkout, &home).unwrap().paths;
        assert!(layout.db().is_file());
    }

    /// An extension's folder an older oxplow kept in `.oxplow/` (oxwiki's
    /// pages) moves to the extension files of the state folder. What the
    /// team shares stays: the extensions' sources are never moved.
    #[test]
    fn an_extensions_folder_moves_to_the_extension_files() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(
            &checkout,
            ".oxplow/project.yaml",
            "oxplow.projectName: App\n",
        );
        write(&checkout, ".oxplow/oxwiki/auth-flow.md", "# Auth flow\n");
        write(&checkout, ".oxplow/extensions/x/extension.yaml", "source");
        write(&checkout, ".oxplow/local.sqlite", "db");

        let layout = open_in(&checkout, &home).unwrap().paths;

        assert_eq!(
            std::fs::read_to_string(layout.extension_files().join("oxwiki/auth-flow.md")).unwrap(),
            "# Auth flow\n"
        );
        assert!(!checkout.join(".oxplow/oxwiki").exists());
        assert!(checkout
            .join(".oxplow/extensions/x/extension.yaml")
            .is_file());
        assert!(checkout.join(".oxplow/project.yaml").is_file());
        assert!(!layout.extension_files().join("extensions").exists());
        assert!(!layout.extension_files().join("local.sqlite").exists());
        assert_eq!(std::fs::read_to_string(layout.db()).unwrap(), "db");
        assert!(strays(&layout).is_empty(), "{:?}", strays(&layout));
    }

    /// A folder a commit put in `.oxplow/` is the repo's: it stays, and is
    /// reported, as is one whose name the extension files already hold.
    #[test]
    fn a_committed_or_taken_extension_folder_stays_a_stray() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        let repo = git_init(&checkout);
        write(&checkout, ".oxplow/planted/a.md", "planted");
        track(&repo, ".oxplow/planted/a.md");
        write(&checkout, ".oxplow/oxwiki/a.md", "the checkout's");
        let state = oxplow_config::local_state::resolve(&home, &checkout).unwrap();
        write(&state.dir, "extension-files/oxwiki/a.md", "already there");

        let layout = open_in(&checkout, &home).unwrap().paths;

        assert!(!layout.extension_files().join("planted").exists());
        assert_eq!(
            std::fs::read_to_string(layout.extension_files().join("oxwiki/a.md")).unwrap(),
            "already there"
        );
        assert_eq!(
            std::fs::read_to_string(checkout.join(".oxplow/oxwiki/a.md")).unwrap(),
            "the checkout's"
        );
        assert_eq!(
            strays(&layout),
            vec![
                PathBuf::from(".oxplow/oxwiki"),
                PathBuf::from(".oxplow/planted")
            ]
        );
    }

    /// A checkout an earlier oxplow moved (its marker says the first step)
    /// still gets its extension folders moved, once: a folder that appears
    /// after that stays, reported.
    #[test]
    fn a_first_step_move_goes_on_with_the_extension_folders_once() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(&checkout, ".oxplow/local.sqlite", "not moved again");
        write(&checkout, ".oxplow/oxwiki/a.md", "page");
        let state = oxplow_config::local_state::resolve(&home, &checkout).unwrap();
        // The step-one marker an earlier oxplow wrote: empty.
        write(&state.dir, MOVED_MARKER, "");

        let layout = open_in(&checkout, &home).unwrap().paths;

        assert!(layout.extension_files().join("oxwiki/a.md").is_file());
        assert!(!layout.db().exists(), "the first step is done already");
        write(&checkout, ".oxplow/later/b.md", "later");
        let again = open_in(&checkout, &home).unwrap().paths;
        assert!(!again.extension_files().join("later").exists());
        assert_eq!(
            strays(&again),
            vec![
                PathBuf::from(".oxplow/local.sqlite"),
                PathBuf::from(".oxplow/later")
            ]
        );
    }
}
