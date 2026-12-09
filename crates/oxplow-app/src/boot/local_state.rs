//! Opening a project's local state: its folder under the home
//! ([`oxplow_config::local_state`]), and the paths of a moved checkout that
//! took its state over (`.context/architecture.md` "Local state never lives
//! in the checkout").

use std::path::{Path, PathBuf};

use oxplow_config::layout::Layout;

/// The columns of the project database that hold an absolute path, which
/// names the checkout when it is under it: a stream's worktree (the
/// primary's is the checkout), a terminal's folder, a report file read.
/// A take-over rewrites them ([`follow_the_move`]).
pub const CHECKOUT_PATH_COLUMNS: &[(&str, &str)] = &[
    ("streams", "worktree_path"),
    ("terminal", "dir"),
    ("report_read", "path"),
];

/// The project at `checkout`, its local state under `home`: made when the
/// checkout has none, and after a take-over pointed at the checkout's path
/// ([`follow_the_move`]). For the processes that run the project (the
/// daemon, `oxplow-dev`).
///
/// A linked git worktree opens with its project's state (its main
/// worktree's); the project's own open follows a take-over.
pub fn open_in(checkout: &Path, home: &Path) -> std::io::Result<crate::AppLayout> {
    let state = oxplow_config::local_state::resolve(home, checkout)?;
    let layout = layout_of(checkout, &state)?;
    if layout.checkout() == state.checkout {
        follow_the_move(&layout)?;
    }
    Ok(crate::AppLayout::new(layout))
}

/// `checkout`'s paths with `state`'s folder: the checkout as given
/// (canonical), which for a linked worktree is not the one `state` records.
fn layout_of(
    checkout: &Path,
    state: &oxplow_config::local_state::LocalState,
) -> std::io::Result<Layout> {
    Ok(Layout::new(checkout.canonicalize()?, &state.dir))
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
    // An empty or relative path would prefix every path the database names.
    if old.trim().is_empty() || !Path::new(&old).is_absolute() {
        tracing::warn!(
            note = %note.display(),
            "local state: the note of the checkout's old path names no absolute path; ignoring it"
        );
        return remove_if_there(&note);
    }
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
/// with nothing made: for a process that only reads, or starts the daemon
/// that opens ([`open_in`]). A checkout no oxplow opened yet has no state
/// folder; its paths then name the one it will get, and read as empty.
pub fn layout_in(checkout: &Path, home: &Path) -> std::io::Result<Layout> {
    layout_of(
        checkout,
        &oxplow_config::local_state::locate(home, checkout)?,
    )
}

/// [`layout_in`] under the machine's home.
pub fn layout(checkout: &Path) -> std::io::Result<Layout> {
    layout_in(checkout, &machine_home()?)
}

/// [`layout`] for a reader that goes on without local state and may write
/// a cache into it (a standalone extension catalog writes the extensions
/// that ship with oxplow there). With no home, or a checkout whose state
/// can't be located, a private folder of its own, made for this reader.
pub fn layout_for_reading(checkout: &Path) -> Layout {
    match machine_home().and_then(|home| layout_in(checkout, &home)) {
        Ok(layout) => layout,
        Err(_) => {
            let own = tempfile::Builder::new()
                .prefix("oxplow-reader-")
                .tempdir()
                .map(tempfile::TempDir::keep)
                .unwrap_or_else(|_| std::env::temp_dir().join("oxplow-reader"));
            Layout::new(checkout, own)
        }
    }
}

fn machine_home() -> std::io::Result<PathBuf> {
    oxplow_config::global_config_dir().ok_or_else(|| {
        std::io::Error::other("this machine has no config folder to keep oxplow's state in")
    })
}

fn remove_if_there(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A checkout with its project id, in a repository.
    fn project(root: &Path, name: &str, id: &str) -> PathBuf {
        let dir = root.join(name);
        git2::Repository::init(&dir).unwrap();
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

    /// A `moved-from` note that is empty or relative names no checkout: it
    /// would prefix every path. It is dropped, the database untouched.
    #[test]
    fn an_empty_or_relative_moved_from_is_ignored() {
        for note in ["", "  \n", "relative/path"] {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let dir = project(tmp.path(), "alpha", "p-1");
            let layout = open_in(&dir, &home).unwrap().paths;
            {
                let c = rusqlite::Connection::open(layout.db()).unwrap();
                c.execute_batch(
                    "CREATE TABLE streams (id INTEGER PRIMARY KEY, worktree_path TEXT NOT NULL);
                     INSERT INTO streams (worktree_path) VALUES ('/abs/path');",
                )
                .unwrap();
            }
            let file = layout
                .state_dir()
                .join(oxplow_config::local_state::MOVED_FROM_FILE);
            std::fs::write(&file, note).unwrap();
            open_in(&dir, &home).unwrap();
            let c = rusqlite::Connection::open(layout.db()).unwrap();
            let path: String = c
                .query_row("SELECT worktree_path FROM streams", [], |r| r.get(0))
                .unwrap();
            assert_eq!(path, "/abs/path", "{note:?}");
            assert!(!file.exists(), "{note:?}");
        }
    }

    /// A caller that only reads gets the paths an open gives, and makes
    /// nothing under the home; a reader that may write a cache gets them
    /// too.
    #[test]
    fn layout_in_makes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = project(tmp.path(), "alpha", "p-1");
        let layout = layout_in(&dir, &home).unwrap();
        assert!(!home.exists(), "nothing made");
        assert!(layout.state_dir().starts_with(&home));
        assert_eq!(open_in(&dir, &home).unwrap().paths, layout);
    }

    /// A linked git worktree opens with its main worktree's state.
    #[test]
    fn a_worktree_opens_with_the_projects_state() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let main = project(tmp.path(), "main", "p-1");
        let repo = git2::Repository::open(&main).unwrap();
        let sig = git2::Signature::now("t", "t@t").unwrap();
        let tree = repo
            .find_tree(repo.index().unwrap().write_tree().unwrap())
            .unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
        let wt_path = tmp.path().join("wt");
        repo.worktree("wt", &wt_path, None).unwrap();
        let wt = wt_path.canonicalize().unwrap();

        let layout = open_in(&wt, &home).unwrap().paths;
        let main_layout = open_in(&main, &home).unwrap().paths;

        assert_eq!(layout.state_dir(), main_layout.state_dir());
        assert_eq!(layout.checkout(), wt.as_path());
        assert_eq!(layout_in(&wt, &home).unwrap(), layout);
    }
}
