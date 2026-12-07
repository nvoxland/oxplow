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
//! The move runs only for a checkout an older oxplow on this machine opened
//! in this home ([`ADOPT_FILE`], written by the host at the upgrade); a
//! fresh clone's `.oxplow/` holds nothing of the person's. Even then it
//! takes only what git doesn't track (names compared without case). A
//! person's own local files are ignored and untracked; a file a commit put
//! there (a repo can force-add ignored files, and a checkout writes them) is
//! the repo's, so it is never moved into the state the person trusts. When
//! `.oxplow` is a link, git tracks `.oxplow` itself, or git can't say what
//! it tracks, nothing moves. After the move nothing is read from the
//! checkout: what is left there is only reported ([`strays`]).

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

/// The folder under the home with a stand-in state folder for each checkout
/// a reader looks at before its daemon moved ([`layout_for_reading_in`]).
pub const UNOPENED_DIR: &str = "unopened";

/// Held in the state folder while a process moves into it.
const MOVE_LOCK: &str = "move.lock";

/// Written in a state folder when an older oxplow on this machine opened
/// the checkout in this home (the host's project list as it was before the
/// upgrade, [`allow_move_in`]): only then are the checkout's local files
/// the person's, to be moved. Removed when the move is done.
pub const ADOPT_FILE: &str = "adopt-from-checkout";

/// The columns of the project database that hold an absolute path, which
/// names the checkout when it is under it: a stream's worktree (the
/// primary's is the checkout), a terminal's folder, a report file read.
/// A take-over rewrites them ([`follow_the_move`]).
pub const CHECKOUT_PATH_COLUMNS: &[(&str, &str)] = &[
    ("streams", "worktree_path"),
    ("terminal", "dir"),
    ("report_read", "path"),
];

/// Let the move of the checkout at `checkout` take an older oxplow's local
/// files into its state folder under `home`: an older oxplow on this
/// machine opened it in this home. Nothing when its move is done.
pub fn allow_move_in(home: &Path, checkout: &Path) -> std::io::Result<()> {
    let state = oxplow_config::local_state::resolve(home, checkout)?;
    if step_done(&state.dir) < LAST_STEP {
        std::fs::write(state.dir.join(ADOPT_FILE), b"")?;
    }
    Ok(())
}

/// The project at `checkout`, its local state under `home`, moved there
/// from the checkout first if an older oxplow kept it there. The processes
/// that may move call it through `oxplow_host::db::open_project`, which
/// brings the home's `host.db` (the leave to move) up to date first.
pub fn open_in(checkout: &Path, home: &Path) -> std::io::Result<crate::AppLayout> {
    let state = oxplow_config::local_state::resolve(home, checkout)?;
    let layout = Layout::new(&state.checkout, &state.dir);
    move_from_checkout(&layout)?;
    follow_the_move(&layout)?;
    Ok(crate::AppLayout::new(layout))
}

/// After a moved checkout took its state over
/// ([`oxplow_config::local_state::answer`]), the database still names the
/// old path: each [`CHECKOUT_PATH_COLUMNS`] value at or under it is moved
/// under the checkout's path, then the note of the old path goes. A
/// column an older database lacks is passed over.
fn follow_the_move(layout: &Layout) -> std::io::Result<()> {
    let note = layout
        .state_dir()
        .join(oxplow_config::local_state::MOVED_FROM_FILE);
    let old = match std::fs::read_to_string(&note) {
        Ok(old) => old,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let new = layout.checkout().to_string_lossy().into_owned();
    if layout.db().exists() && old != new {
        rewrite_paths(&layout.db(), &old, &new).map_err(|e| {
            std::io::Error::other(format!(
                "cannot point {} at {new}: {e}",
                layout.db().display()
            ))
        })?;
    }
    remove_if_there(&note)
}

fn rewrite_paths(db: &Path, old: &str, new: &str) -> rusqlite::Result<()> {
    let mut conn = rusqlite::Connection::open(db)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    let tx = conn.transaction()?;
    for (table, column) in CHECKOUT_PATH_COLUMNS {
        let present: i64 = tx.query_row(
            "SELECT count(*) FROM pragma_table_info(?1) WHERE name = ?2",
            [table, column],
            |r| r.get(0),
        )?;
        if present == 0 {
            continue;
        }
        // `substr`, not LIKE: a path may hold `%` or `_`.
        tx.execute(
            &format!(
                "UPDATE \"{table}\" SET \"{column}\" = ?2 || substr(\"{column}\", length(?1) + 1)
                  WHERE \"{column}\" = ?1 OR substr(\"{column}\", 1, length(?1) + 1) = ?1 || '/'"
            ),
            [old, new],
        )?;
    }
    tx.commit()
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
        // No home: a private folder of its own, made for this reader.
        Err(_) => {
            let own = tempfile::Builder::new()
                .prefix("oxplow-unopened-")
                .tempdir()
                .map(tempfile::TempDir::keep)
                .unwrap_or_else(|_| std::env::temp_dir().join("oxplow-unopened"));
            Layout::new(checkout, own)
        }
    }
}

/// [`layout_for_reading`] under `home`: the checkout's state folder once a
/// daemon moved into it. Before that, a stand-in folder of its own,
/// `<home>/unopened/<id>`, outside the state folders, so nothing is made
/// where the move would go.
pub fn layout_for_reading_in(checkout: &Path, home: &Path) -> Layout {
    match oxplow_config::local_state::find(home, checkout) {
        Ok(Some(state)) if state.dir.join(MOVED_MARKER).exists() => {
            Layout::new(&state.checkout, &state.dir)
        }
        Ok(Some(state)) => Layout::new(&state.checkout, unopened(home, Some(&state.id))),
        _ => {
            let id = oxplow_config::local_state::locate(home, checkout)
                .ok()
                .map(|s| s.id);
            Layout::new(checkout, unopened(home, id.as_deref()))
        }
    }
}

/// A checkout's stand-in state folder under `home`.
fn unopened(home: &Path, id: Option<&str>) -> PathBuf {
    home.join(UNOPENED_DIR).join(id.unwrap_or("unlocated"))
}

fn machine_home() -> std::io::Result<PathBuf> {
    oxplow_config::global_config_dir().ok_or_else(|| {
        std::io::Error::other("this machine has no config folder to keep oxplow's state in")
    })
}

/// The local files git tracks under the checkout's `.oxplow/`, as paths
/// relative to the checkout (in the case the index has them). An error when
/// git can't say: no repository, an index it can't read.
fn tracked(checkout: &Path) -> Result<std::collections::BTreeSet<PathBuf>, String> {
    crate::vcs::GitProvider::tracked_under(checkout, Path::new(oxplow_config::OXPLOW_STATE_DIR))
}

/// Whether git tracks `item` (a name under `.oxplow/`) or anything in it,
/// names compared without case (a disk that ignores case writes
/// `.OXPLOW/Local.sqlite` as `.oxplow/local.sqlite`).
fn is_tracked(tracked: &std::collections::BTreeSet<PathBuf>, item: &str) -> bool {
    let item = item.to_lowercase();
    tracked.iter().any(|t| {
        t.components()
            .nth(1)
            .is_some_and(|c| c.as_os_str().to_string_lossy().to_lowercase() == item)
    })
}

/// Why nothing in the checkout's `.oxplow/` at `old` may move, if so: it is
/// no folder (missing, or a link pointing elsewhere), git tracks `.oxplow`
/// itself (a link or a submodule), or git can't say what it tracks.
fn unmovable(checkout: &Path, old: &Path) -> Result<std::collections::BTreeSet<PathBuf>, String> {
    match std::fs::symlink_metadata(old) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!("{} is a link", old.display()))
        }
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(format!("{} is no folder", old.display())),
        Err(e) => return Err(format!("{}: {e}", old.display())),
    }
    let tracked = tracked(checkout).map_err(|e| format!("git can't say what it tracks: {e}"))?;
    if tracked.iter().any(|t| t.components().count() == 1) {
        return Err(format!(
            "git tracks {} itself (a link or a submodule)",
            oxplow_config::OXPLOW_STATE_DIR
        ));
    }
    Ok(tracked)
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
/// folder, each step once, when an older oxplow on this machine opened the
/// checkout in this home ([`ADOPT_FILE`]); otherwise only mark the move
/// done. Resumes a move cut short; refuses while another oxplow holds the
/// checkout's own lock, and holds it while it moves.
pub fn move_from_checkout(layout: &Layout) -> std::io::Result<()> {
    use fs2::FileExt;
    let state = layout.state_dir();
    let adopt = state.join(ADOPT_FILE);
    if step_done(state) >= LAST_STEP {
        return remove_if_there(&adopt);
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
        return remove_if_there(&adopt);
    }
    if !adopt.exists() {
        // No older oxplow opened this checkout in this home (a fresh
        // clone): what its `.oxplow/` holds is not the person's state here.
        return finish(state);
    }
    let old = layout.shared_dir();
    let tracked = match unmovable(layout.checkout(), &old) {
        Ok(tracked) => tracked,
        Err(why) => {
            tracing::warn!(
                checkout = %layout.checkout().display(),
                "local state: moving nothing from the checkout: {why}"
            );
            return finish(state);
        }
    };
    let _held = hold_checkout_lock(layout)?;
    if done < 1 {
        for item in LOCAL_ITEMS {
            let from = old.join(item);
            if !is_there(&from) || is_tracked(&tracked, item) {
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
    finish(state)
}

/// Mark the move of `state` done and spend its leave to move.
fn finish(state: &Path) -> std::io::Result<()> {
    std::fs::write(state.join(MOVED_MARKER), LAST_STEP.to_string())?;
    remove_if_there(&state.join(ADOPT_FILE))
}

fn remove_if_there(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Whether `path` is there, a link to nothing included.
fn is_there(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// The checkout's own lock ([`Layout::checkout_lock`]), taken: an older
/// oxplow, or one with another home, running on the checkout refuses the
/// move, as does a lock file that can't be opened.
fn hold_checkout_lock(layout: &Layout) -> std::io::Result<Option<std::fs::File>> {
    use fs2::FileExt;
    let Some(path) = layout.checkout_lock() else {
        return Ok(None);
    };
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| {
            std::io::Error::other(format!(
                "cannot open {} to see whether another oxplow has the checkout open: {e}",
                path.display()
            ))
        })?;
    if file.try_lock_exclusive().is_err() {
        return Err(std::io::Error::other(format!(
            "another oxplow (an older one, or one with another home) has {} open; quit it first",
            layout.checkout().display()
        )));
    }
    Ok(Some(file))
}

/// Move `from` to `to`: a rename, or across volumes a copy beside `to`
/// renamed into place, marked whole, and then the original removed. A `to`
/// already there without that mark is not this move's: the original stays,
/// a stray the person is told about.
fn move_item(from: &Path, to: &Path) -> std::io::Result<()> {
    if is_there(to) {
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
    let is_dir = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
    if is_dir {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// Copy `from` to `to`, a link as a link: never followed, so a dangling one
/// or a cycle copies like any other.
fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    let kind = std::fs::symlink_metadata(from)?.file_type();
    if kind.is_symlink() {
        copy_link(from, to)
    } else if kind.is_dir() {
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

#[cfg(unix)]
fn copy_link(from: &Path, to: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(std::fs::read_link(from)?, to)
}

#[cfg(windows)]
fn copy_link(from: &Path, to: &Path) -> std::io::Result<()> {
    let target = std::fs::read_link(from)?;
    if std::fs::metadata(from).is_ok_and(|m| m.is_dir()) {
        std::os::windows::fs::symlink_dir(target, to)
    } else {
        std::os::windows::fs::symlink_file(target, to)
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
        .filter(|item| is_there(&old.join(item)))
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

    /// Put `rel` in git's index with `mode`, whatever is on disk.
    fn index_entry(repo: &git2::Repository, rel: &str, mode: u32) {
        let mut index = repo.index().unwrap();
        let id = repo.blob(b"planted").unwrap();
        index
            .add(&git2::IndexEntry {
                ctime: git2::IndexTime::new(0, 0),
                mtime: git2::IndexTime::new(0, 0),
                dev: 0,
                ino: 0,
                mode,
                uid: 0,
                gid: 0,
                file_size: 0,
                id,
                flags: 0,
                flags_extended: 0,
                path: rel.as_bytes().to_vec(),
            })
            .unwrap();
        index.write().unwrap();
    }

    /// The checkout at `checkout` was opened by an older oxplow in `home`
    /// (the host says so at the upgrade): its local files may move.
    fn opened_before(checkout: &Path, home: &Path) {
        allow_move_in(home, checkout).unwrap();
    }

    /// [`opened_before`], then [`open_in`]: the layout.
    fn open_adopted(checkout: &Path, home: &Path) -> Layout {
        opened_before(checkout, home);
        open_in(checkout, home).unwrap().paths
    }

    /// A checkout with its project id, in a repository.
    fn project(root: &Path, name: &str, id: &str) -> PathBuf {
        let dir = root.join(name);
        git_init(&dir);
        write(
            &dir,
            ".oxplow/project.yaml",
            &format!("oxplow.projectId: {id}\n"),
        );
        dir.canonicalize().unwrap()
    }

    /// A process with no person to ask (the daemon, `oxplow-dev`) never
    /// takes a moved checkout's state over: it stops and says what to
    /// answer, and nothing is made or moved.
    #[test]
    fn a_process_with_no_person_does_not_take_over() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let old = project(tmp.path(), "alpha", "p-1");
        let before = open_in(&old, &home).unwrap().paths;
        std::fs::rename(&old, tmp.path().join("beta")).unwrap();
        let err = open_in(&tmp.path().join("beta"), &home).expect_err("refused");
        assert!(
            err.to_string().contains("Take over the state of alpha"),
            "{err}"
        );
        assert_eq!(
            oxplow_config::local_state::list(&home).unwrap().len(),
            1,
            "nothing made"
        );
        assert!(before.state_dir().is_dir(), "nothing moved");
    }

    /// The paths a taken-over database names under the old checkout follow
    /// it to the new one, once; other paths stay.
    #[test]
    fn a_taken_over_database_names_the_new_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let old = project(tmp.path(), "alpha", "p-1");
        let layout = open_in(&old, &home).unwrap().paths;
        let o = old.to_string_lossy().into_owned();
        {
            let c = rusqlite::Connection::open(layout.db()).unwrap();
            c.execute_batch(
                "CREATE TABLE streams (id INTEGER PRIMARY KEY, worktree_path TEXT NOT NULL);
                 CREATE TABLE terminal (id INTEGER PRIMARY KEY, dir TEXT);
                 CREATE TABLE report_read (path TEXT PRIMARY KEY);",
            )
            .unwrap();
            for p in [
                o.clone(),
                format!("{o}/wt"),
                format!("{o}-sibling"),
                "/else".into(),
            ] {
                c.execute("INSERT INTO streams (worktree_path) VALUES (?1)", [p])
                    .unwrap();
            }
            for d in [Some(format!("{o}/sub")), Some("sub".into()), None] {
                c.execute("INSERT INTO terminal (dir) VALUES (?1)", [d])
                    .unwrap();
            }
            c.execute(
                "INSERT INTO report_read (path) VALUES (?1)",
                [format!("{o}/target/r.xml")],
            )
            .unwrap();
        }
        let new_path = tmp.path().join("beta");
        std::fs::rename(&old, &new_path).unwrap();
        let new = new_path.canonicalize().unwrap();
        let q = oxplow_config::local_state::question(&home, &new)
            .unwrap()
            .unwrap();
        oxplow_config::local_state::answer(
            &home,
            &new,
            &q,
            oxplow_config::local_state::Answer::Keep,
        )
        .unwrap();

        let opened = open_in(&new, &home).unwrap().paths;
        let n = new.to_string_lossy().into_owned();
        let c = rusqlite::Connection::open(opened.db()).unwrap();
        let col = |sql: &str| -> Vec<Option<String>> {
            let mut q = c.prepare(sql).unwrap();
            q.query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(
            col("SELECT worktree_path FROM streams ORDER BY id"),
            vec![
                Some(n.clone()),
                Some(format!("{n}/wt")),
                Some(format!("{o}-sibling")),
                Some("/else".into())
            ]
        );
        assert_eq!(
            col("SELECT dir FROM terminal ORDER BY id"),
            vec![Some(format!("{n}/sub")), Some("sub".into()), None]
        );
        assert_eq!(
            col("SELECT path FROM report_read"),
            vec![Some(format!("{n}/target/r.xml"))]
        );
        assert!(!opened
            .state_dir()
            .join(oxplow_config::local_state::MOVED_FROM_FILE)
            .exists());
    }

    /// Every column the take-over rewrites is in the database's schema: a
    /// renamed one fails here, not silently at a person's take-over.
    #[test]
    fn the_rewritten_columns_are_in_the_schema() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("local.sqlite");
        drop(oxplow_db::Database::open(&file).unwrap());
        let c = rusqlite::Connection::open(&file).unwrap();
        for (table, column) in CHECKOUT_PATH_COLUMNS {
            let found: i64 = c
                .query_row(
                    "SELECT count(*) FROM pragma_table_info(?1) WHERE name = ?2",
                    [table, column],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(found, 1, "{table}.{column}");
        }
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

        let layout = open_adopted(&checkout, &home);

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

        let layout = open_adopted(&checkout, &home);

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
        let layout = open_adopted(&checkout, &home);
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
        assert_eq!(open_adopted(&checkout, &home), layout);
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
    /// shipped extensions) writes nothing where the move goes until a
    /// daemon has moved into the state folder: it gets a stand-in folder
    /// under the home, outside the state folders. Then it reads the state
    /// folder.
    #[test]
    fn a_reader_writes_nothing_where_the_move_goes_before_the_move() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(&checkout, ".oxplow/local.sqlite", "db");
        let before = layout_for_reading_in(&checkout, &home);
        assert!(
            before.state_dir().starts_with(home.join(UNOPENED_DIR)),
            "{before:?}"
        );
        assert!(!home.join(oxplow_config::local_state::PROJECTS_DIR).exists());
        let opened = open_adopted(&checkout, &home);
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
        let layout = open_adopted(&checkout, &home);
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
        let layout = open_adopted(&checkout, &home);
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
        opened_before(&checkout, &home);
        let err = open_in(&checkout, &home).unwrap_err();
        assert!(err.to_string().contains("quit it first"), "{err}");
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

        let layout = open_adopted(&checkout, &home);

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

        let layout = open_adopted(&checkout, &home);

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

        let layout = open_adopted(&checkout, &home);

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

    /// A checkout no older oxplow opened in this home (a fresh clone) has
    /// nothing of the person's in `.oxplow/`: whatever is there stays,
    /// reported, and is never moved later.
    #[test]
    fn a_checkout_no_older_oxplow_opened_here_moves_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(&checkout, ".oxplow/local.sqlite", "planted");
        write(&checkout, ".oxplow/oxwiki/a.md", "planted");

        let layout = open_in(&checkout, &home).unwrap().paths;

        assert!(!layout.db().exists());
        assert!(!layout.extension_files().join("oxwiki").exists());
        assert_eq!(
            strays(&layout),
            vec![
                PathBuf::from(".oxplow/local.sqlite"),
                PathBuf::from(".oxplow/oxwiki")
            ]
        );
        allow_move_in(&home, &checkout).unwrap();
        let again = open_in(&checkout, &home).unwrap().paths;
        assert!(!again.db().exists(), "done once: never moved later");
        assert!(!again.state_dir().join(ADOPT_FILE).exists());
    }

    /// The leave to move is spent by the move.
    #[test]
    fn the_adopt_file_is_removed_when_the_move_is_done() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(&checkout, ".oxplow/local.sqlite", "db");
        let layout = open_adopted(&checkout, &home);
        assert!(layout.db().is_file());
        assert!(!layout.state_dir().join(ADOPT_FILE).exists());
    }

    /// On a disk that ignores case, a commit of `.oxplow/Local.sqlite` or
    /// `.OXPLOW/oxwiki/…` writes the person's own names: they count as
    /// tracked.
    #[test]
    fn a_tracked_name_in_another_case_is_tracked() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        let repo = git_init(&checkout);
        write(&checkout, ".oxplow/local.sqlite", "planted");
        write(&checkout, ".oxplow/oxwiki/a.md", "planted");
        write(&checkout, ".oxplow/local.yaml", "the person's");
        index_entry(&repo, ".oxplow/Local.sqlite", 0o100644);
        index_entry(&repo, ".OXPLOW/oxwiki/a.md", 0o100644);

        let layout = open_adopted(&checkout, &home);

        assert!(!layout.db().exists());
        assert!(!layout.extension_files().join("oxwiki").exists());
        assert!(layout.local_settings().is_file(), "untracked: moved");
    }

    /// A `.oxplow` that is a link points the move at files elsewhere:
    /// nothing is moved.
    #[test]
    #[cfg(unix)]
    fn a_linked_dot_oxplow_moves_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(tmp.path(), "elsewhere/local.sqlite", "elsewhere");
        std::os::unix::fs::symlink(tmp.path().join("elsewhere"), checkout.join(".oxplow")).unwrap();

        let layout = open_adopted(&checkout, &home);

        assert!(!layout.db().exists());
        assert!(tmp.path().join("elsewhere/local.sqlite").is_file());
        assert!(!tmp.path().join("elsewhere/instance.lock").exists());
    }

    /// Git tracking `.oxplow` itself (as a link or a submodule) means the
    /// repo decides what is there: nothing is moved.
    #[test]
    fn a_dot_oxplow_git_tracks_itself_moves_nothing() {
        for mode in [0o120000, 0o160000] {
            let tmp = tempfile::tempdir().unwrap();
            let checkout = tmp.path().join("app");
            let home = tmp.path().join("home");
            let repo = git_init(&checkout);
            write(&checkout, ".oxplow/local.sqlite", "db");
            index_entry(&repo, ".oxplow", mode);

            let layout = open_adopted(&checkout, &home);

            assert!(!layout.db().exists(), "{mode:o}");
            assert!(checkout.join(".oxplow/local.sqlite").is_file());
        }
    }

    /// A project in a subfolder of a repository is checked against that
    /// repository's index.
    #[test]
    fn a_project_in_a_repos_subfolder_is_checked_against_the_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let checkout = root.join("sub");
        let home = tmp.path().join("home");
        let repo = git_init(&root);
        write(&checkout, ".oxplow/local.sqlite", "planted");
        write(&checkout, ".oxplow/local.yaml", "the person's");
        track(&repo, "sub/.oxplow/local.sqlite");

        let layout = open_adopted(&checkout, &home);

        assert!(!layout.db().exists());
        assert!(layout.local_settings().is_file(), "untracked: moved");
    }

    /// When git can't say what it tracks (no repository, an index it
    /// can't read), nothing is moved: the files stay, reported.
    #[test]
    fn a_git_error_moves_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");

        let no_repo = tmp.path().join("plain");
        write(&no_repo, ".oxplow/local.sqlite", "db");
        let layout = open_adopted(&no_repo, &home);
        assert!(!layout.db().exists());
        assert_eq!(strays(&layout), vec![PathBuf::from(".oxplow/local.sqlite")]);

        let broken = tmp.path().join("broken");
        git_init(&broken);
        write(
            &broken,
            ".git/index",
            "not an index, but long enough to be read as one",
        );
        write(&broken, ".oxplow/local.sqlite", "db");
        let layout = open_adopted(&broken, &home);
        assert!(!layout.db().exists());
    }

    /// A checkout lock the move can't open is not taken for a free one.
    #[test]
    fn a_checkout_lock_that_cannot_be_opened_stops_the_move() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("app");
        let home = tmp.path().join("home");
        git_init(&checkout);
        write(&checkout, ".oxplow/local.sqlite", "db");
        std::fs::create_dir_all(checkout.join(".oxplow/instance.lock")).unwrap();
        opened_before(&checkout, &home);
        let err = open_in(&checkout, &home).unwrap_err();
        assert!(err.to_string().contains("instance.lock"), "{err}");
        assert!(checkout.join(".oxplow/local.sqlite").is_file());
    }

    /// A copy across volumes copies a link as a link: a dangling one
    /// doesn't fail it, and one to a folder (or a cycle) isn't followed.
    #[test]
    #[cfg(unix)]
    fn a_copy_keeps_links_as_links() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("from");
        write(&from, "a.log", "x");
        write(tmp.path(), "outside/b.txt", "outside");
        std::os::unix::fs::symlink(tmp.path().join("nowhere"), from.join("dangling")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("outside"), from.join("folder")).unwrap();
        std::os::unix::fs::symlink(&from, from.join("cycle")).unwrap();
        let to = tmp.path().join("to");

        copy(&from, &to).unwrap();

        assert_eq!(std::fs::read_to_string(to.join("a.log")).unwrap(), "x");
        for (name, target) in [
            ("dangling", tmp.path().join("nowhere")),
            ("folder", tmp.path().join("outside")),
            ("cycle", from.clone()),
        ] {
            let link = to.join(name);
            assert!(
                std::fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "{name}"
            );
            assert_eq!(std::fs::read_link(&link).unwrap(), target, "{name}");
        }
    }
}
