//! `host.db` in the home: the host's own state (paired devices, projects,
//! a headless host's holds), and the one-host-per-home guard.
//!
//! The host opens it in SQLite's exclusive locking mode and takes the lock
//! at once, then keeps it for its whole life: a second host for the same
//! home cannot open the file, and the operating system lets go of the lock
//! when the process ends, a crash or a kill included. Everyone else reaches
//! the host's state through the host (its API, `host.sock` for the CLI and
//! the daemons); the CLI opens the file itself only when no host runs.
//!
//! One connection, behind a mutex: the host is the file's only user, and
//! its writes are small.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rusqlite::Connection;

mod embedded {
    refinery::embed_migrations!("migrations");
}

/// The file's name in the home.
pub const FILE: &str = "host.db";

pub fn path(config_dir: &Path) -> PathBuf {
    config_dir.join(FILE)
}

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// Another process holds the file: a host runs for this home (or the
    /// CLI is using it for a moment).
    #[error("another host has {0}")]
    Held(PathBuf),
    #[error("cannot open {0}: {1}; fix or move it, then start the host again")]
    Unreadable(PathBuf, String),
    #[error("the host's database failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// The open `host.db`, held for as long as this value lives.
pub struct HostDb {
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl HostDb {
    /// Open the home's `host.db` (made when missing), take its lock and
    /// bring its tables up to date. A file another process holds is
    /// [`DbError::Held`], at once.
    /// The home this `host.db` is in.
    pub fn home(&self) -> &Path {
        self.path.parent().expect("host.db is inside its home")
    }

    pub fn open(config_dir: &Path) -> Result<Arc<Self>, DbError> {
        let path = path(config_dir);
        let unreadable =
            |e: &dyn std::fmt::Display| DbError::Unreadable(path.clone(), e.to_string());
        std::fs::create_dir_all(config_dir).map_err(|e| unreadable(&e))?;
        let mut conn = Connection::open(&path).map_err(|e| unreadable(&e))?;
        conn.busy_timeout(Duration::ZERO)?;
        conn.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // An exclusive transaction takes the lock; the locking mode keeps it
        // once the transaction ends.
        match conn.execute_batch("BEGIN EXCLUSIVE; COMMIT;") {
            Ok(()) => {}
            Err(e) if is_busy(&e) => return Err(DbError::Held(path)),
            Err(e) => return Err(unreadable(&e)),
        }
        // The leave to move is written before the upgrade is recorded, so
        // no stop between the two loses it: a rerun writes it again.
        if applied_version(&conn).map_err(|e| unreadable(&e))? < ADOPT_VERSION {
            allow_moves(config_dir, &conn).map_err(|e| unreadable(&e))?;
        }
        embedded::migrations::runner()
            .run(&mut conn)
            .map_err(|e| unreadable(&e))?;
        Ok(Arc::new(Self {
            path,
            conn: Mutex::new(conn),
        }))
    }

    /// [`open`](Self::open), trying again while another process holds the
    /// file and `wait_for(elapsed)` says to.
    pub fn open_waiting(
        config_dir: &Path,
        mut wait_for: impl FnMut(Duration) -> bool,
    ) -> Result<Arc<Self>, DbError> {
        let started = Instant::now();
        loop {
            match Self::open(config_dir) {
                Err(DbError::Held(_)) if wait_for(started.elapsed()) => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                other => return other,
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The connection, for one store call.
    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Open the project at `checkout`, its local state under `home`, as a
/// process that may move an older oxplow's local files does (the daemon,
/// oxplow-dev): `home`'s `host.db` is brought up to date first, so the
/// move sees the leave migration 3 gives ([`ADOPT_VERSION`]) whichever
/// process opens first. A running host holds the file: one that brought it
/// up to date is gone on with; an older one is an error, since the move
/// would be marked done without the leave. A home with no `host.db` lists
/// no project.
pub fn open_project(checkout: &Path, home: &Path) -> std::io::Result<oxplow_app::AppLayout> {
    if path(home).exists() {
        match HostDb::open(home) {
            Ok(db) => drop(db),
            Err(DbError::Held(_)) => {
                if held_version(home)? < ADOPT_VERSION {
                    return Err(std::io::Error::other(format!(
                        "an older oxplow host holds {}; quit it first",
                        home.display()
                    )));
                }
            }
            Err(e) => return Err(std::io::Error::other(e.to_string())),
        }
    }
    oxplow_app::boot::local_state_move::open_in(checkout, home)
}

/// The last migration applied to `conn`'s file; 0 before any.
fn applied_version(conn: &Connection) -> rusqlite::Result<i64> {
    let has_history: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'refinery_schema_history')",
        [],
        |r| r.get(0),
    )?;
    if !has_history {
        return Ok(0);
    }
    conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM refinery_schema_history",
        [],
        |r| r.get(0),
    )
}

/// The last migration applied to `home`'s `host.db` while a host holds it:
/// read as an immutable file, which takes no lock (the holder's exclusive
/// mode refuses every reader that does). 0 before any.
fn held_version(home: &Path) -> std::io::Result<i64> {
    let file = path(home);
    let cannot = |e: &dyn std::fmt::Display| {
        std::io::Error::other(format!(
            "cannot read {} while a host holds it: {e}",
            file.display()
        ))
    };
    let mut uri = url::Url::from_file_path(&file).map_err(|()| cannot(&"not an absolute path"))?;
    uri.set_query(Some("immutable=1"));
    let conn = Connection::open_with_flags(
        uri.as_str(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| cannot(&e))?;
    applied_version(&conn).map_err(|e| cannot(&e))
}

/// The migration of the upgrade that moved local state out of each checkout
/// (`V3__adopt_from_checkout.sql`).
const ADOPT_VERSION: i64 = 3;

/// Once, before [`ADOPT_VERSION`] is recorded: let the move take the
/// local files of each checkout this home knew before the upgrade, which an
/// older oxplow on this machine opened in it: every project the host listed
/// and every path in the home's recent projects and open windows, there now
/// or not (`oxplow_app::boot::local_state_move::write_adopt_list`). Each of
/// them there now that an older oxplow made with no `project.yaml` gets one,
/// so it stays a project. A failure to write the list stops the upgrade;
/// one to name a project is logged.
fn allow_moves(home: &Path, conn: &Connection) -> std::io::Result<()> {
    let has_projects: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'project')",
            [],
            |r| r.get(0),
        )
        .map_err(std::io::Error::other)?;
    let mut paths: Vec<PathBuf> = Vec::new();
    if has_projects {
        let mut q = conn
            .prepare("SELECT path FROM project ORDER BY rowid")
            .map_err(std::io::Error::other)?;
        let listed = q
            .query_map([], |r| r.get::<_, String>(0))
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
            .map_err(std::io::Error::other)?;
        paths.extend(listed.into_iter().map(PathBuf::from));
    }
    let recent = oxplow_config::RecentProjects::new(home.join(oxplow_config::recent::FILE));
    paths.extend(recent.list().into_iter().map(|p| PathBuf::from(p.path)));
    let session = oxplow_config::SessionProjects::new(home.join(oxplow_config::session::FILE));
    paths.extend(session.list().into_iter().map(PathBuf::from));
    oxplow_app::boot::local_state_move::write_adopt_list(home, &paths)?;
    for path in &paths {
        let older =
            path.join(oxplow_config::OXPLOW_STATE_DIR).is_dir() && !oxplow_config::is_project(path);
        if older {
            if let Err(error) = oxplow_app::init_project(path) {
                tracing::warn!(%error, project = %path.display(), "cannot keep an older project a project");
            }
        }
    }
    Ok(())
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_opener_of_the_same_home_is_refused_until_the_first_lets_go() {
        let home = tempfile::tempdir().unwrap();
        let first = HostDb::open(home.path()).unwrap();
        assert!(matches!(HostDb::open(home.path()), Err(DbError::Held(_))));
        // Another home is another host.
        let other = tempfile::tempdir().unwrap();
        HostDb::open(other.path()).expect("a different home");
        drop(first);
        HostDb::open(home.path()).expect("free once the first is gone");
    }

    #[test]
    fn a_waiting_opener_gets_the_file_once_it_is_free() {
        let home = tempfile::tempdir().unwrap();
        let first = HostDb::open(home.path()).unwrap();
        let path = home.path().to_path_buf();
        let ending = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(first);
        });
        HostDb::open_waiting(&path, |waited| waited < Duration::from_secs(5))
            .expect("the file, once the first is gone");
        ending.join().unwrap();
        // One that does not wait is told at once.
        let _held = HostDb::open(&path).unwrap();
        let asked = Instant::now();
        assert!(matches!(
            HostDb::open_waiting(&path, |_| false),
            Err(DbError::Held(_))
        ));
        assert!(asked.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_new_file_has_the_hosts_tables() {
        let home = tempfile::tempdir().unwrap();
        let db = HostDb::open(home.path()).unwrap();
        let tables: Vec<String> = db
            .conn()
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'refinery%' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(tables, ["device", "hold", "other_devices", "project"]);
        assert_eq!(db.path(), home.path().join(FILE));
    }

    /// The upgrade to state under the home lets the move take the local
    /// files of each checkout the home knew before it (the host's projects
    /// and the recent projects), an older oxplow's own, and of no other (a
    /// fresh clone's are planted); once. A listed path that wasn't there at
    /// the upgrade moves when it appears.
    #[test]
    fn the_upgrade_lets_only_the_checkouts_the_home_knew_move() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let checkout = |name: &str, text: &str| {
            let dir = tmp.path().join(name);
            git2::Repository::init(&dir).unwrap();
            std::fs::create_dir_all(dir.join(".oxplow")).unwrap();
            std::fs::write(dir.join(".oxplow/local.sqlite"), text).unwrap();
            dir.canonicalize().unwrap()
        };
        let known = checkout("known", "mine");
        let recent = checkout("recent", "mine too");
        let fresh = checkout("fresh", "planted");
        let later = tmp.path().join("later");
        // The home as an older oxplow left it.
        std::fs::create_dir_all(&home).unwrap();
        {
            let mut conn = Connection::open(path(&home)).unwrap();
            embedded::migrations::runner()
                .set_target(refinery::Target::Version(2))
                .run(&mut conn)
                .unwrap();
            for (id, p) in [("old-id", &known), ("later", &later)] {
                conn.execute(
                    "INSERT INTO project (id, path, name) VALUES (?1, ?2, 'x')",
                    [id, &p.to_string_lossy()],
                )
                .unwrap();
            }
        }
        oxplow_config::RecentProjects::new(home.join(oxplow_config::recent::FILE)).record(&recent);
        drop(HostDb::open(&home).unwrap());
        let later = checkout("later", "mine, mounted later");

        let open = |dir: &Path| {
            oxplow_app::boot::local_state_move::open_in(dir, &home)
                .unwrap()
                .paths
        };
        assert_eq!(std::fs::read_to_string(open(&known).db()).unwrap(), "mine");
        assert_eq!(
            std::fs::read_to_string(open(&recent).db()).unwrap(),
            "mine too"
        );
        assert_eq!(
            std::fs::read_to_string(open(&later).db()).unwrap(),
            "mine, mounted later"
        );
        let kept = open(&fresh);
        assert!(!kept.db().exists());
        assert!(fresh.join(".oxplow/local.sqlite").is_file());

        // Once: opening the file again lets nothing new move.
        std::fs::write(known.join(".oxplow/local.yaml"), "later").unwrap();
        drop(HostDb::open(&home).unwrap());
        assert!(!open(&known).local_settings().exists());
    }

    /// The leave to move is written before the upgrade is recorded: when it
    /// can't be written, the host doesn't open and the upgrade is not
    /// recorded, so the next open writes it.
    #[test]
    fn the_leave_is_written_before_the_upgrade_is_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let known = older_checkout(tmp.path(), "known");
        older_home(&home, &known);
        // Nothing can be written under `projects/`.
        std::fs::write(home.join(oxplow_config::local_state::PROJECTS_DIR), "").unwrap();
        assert!(HostDb::open(&home).is_err());
        assert_eq!(
            held_version(&home).unwrap(),
            2,
            "the upgrade is not recorded"
        );
        std::fs::remove_file(home.join(oxplow_config::local_state::PROJECTS_DIR)).unwrap();
        drop(HostDb::open(&home).unwrap());
        let layout = open_project(&known, &home).unwrap().paths;
        assert_eq!(std::fs::read_to_string(layout.db()).unwrap(), "mine");
    }

    /// A project an older oxplow made has `.oxplow/` with no `project.yaml`:
    /// at the upgrade each one the home knew gets one, so it stays a
    /// project. A folder the home didn't know is left alone.
    #[test]
    fn the_upgrade_keeps_an_older_project_a_project() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let known = older_checkout(tmp.path(), "known");
        let unknown = older_checkout(tmp.path(), "unknown");
        assert!(!oxplow_config::is_project(&known));
        older_home(&home, &known);
        drop(HostDb::open(&home).unwrap());
        assert!(oxplow_config::is_project(&known));
        assert!(oxplow_config::local_state::project_id(&known).is_some());
        assert!(!oxplow_config::is_project(&unknown));
    }

    /// The home as an older oxplow left it: `host.db` at migration 2, the
    /// checkout at `known` listed.
    fn older_home(home: &Path, known: &Path) {
        std::fs::create_dir_all(home).unwrap();
        let mut conn = Connection::open(path(home)).unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(2))
            .run(&mut conn)
            .unwrap();
        conn.execute(
            "INSERT INTO project (id, path, name) VALUES ('old-id', ?1, 'known')",
            [known.to_string_lossy()],
        )
        .unwrap();
    }

    fn older_checkout(root: &Path, name: &str) -> PathBuf {
        let dir = root.join(name);
        git2::Repository::init(&dir).unwrap();
        std::fs::create_dir_all(dir.join(".oxplow")).unwrap();
        std::fs::write(dir.join(".oxplow/local.sqlite"), "mine").unwrap();
        dir.canonicalize().unwrap()
    }

    /// The order doesn't matter: a process that opens a listed checkout
    /// before any upgraded host ran (oxplow-dev's deploy in `run:dev`)
    /// brings `host.db` up to date first, so the checkout's files move.
    #[test]
    fn a_listed_checkout_opened_before_any_host_ran_is_moved() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let known = older_checkout(tmp.path(), "known");
        older_home(&home, &known);

        let layout = open_project(&known, &home).unwrap().paths;

        assert_eq!(std::fs::read_to_string(layout.db()).unwrap(), "mine");
    }

    /// A running host holds `host.db` (it brought it up to date when it
    /// opened it): opening a project goes on at once, without waiting.
    #[test]
    fn a_running_host_doesnt_hold_up_opening_a_project() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let known = older_checkout(tmp.path(), "known");
        older_home(&home, &known);
        let _host = HostDb::open(&home).unwrap();
        let asked = Instant::now();
        let layout = open_project(&known, &home).unwrap().paths;
        assert!(asked.elapsed() < Duration::from_secs(2));
        assert_eq!(std::fs::read_to_string(layout.db()).unwrap(), "mine");
    }

    /// A host of an older oxplow holds a `host.db` that misses the leave to
    /// move: opening a project stops and says so, and nothing is moved or
    /// marked done, so the move still comes once that host is gone.
    #[test]
    fn an_older_host_holding_the_file_stops_opening_a_project() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let known = older_checkout(tmp.path(), "known");
        older_home(&home, &known);
        let older = Connection::open(path(&home)).unwrap();
        older
            .pragma_update(None, "locking_mode", "EXCLUSIVE")
            .unwrap();
        older.execute_batch("BEGIN EXCLUSIVE; COMMIT;").unwrap();

        let err = open_project(&known, &home).expect_err("refused");

        assert!(err.to_string().contains("older oxplow host"), "{err}");
        assert!(known.join(".oxplow/local.sqlite").is_file());
        let state = oxplow_config::local_state::locate(&home, &known).unwrap();
        assert!(!state.dir.join("moved-from-checkout").exists());
        drop(older);
        let layout = open_project(&known, &home).unwrap().paths;
        assert_eq!(std::fs::read_to_string(layout.db()).unwrap(), "mine");
    }

    /// A home with no `host.db` has no list: none is made for it.
    #[test]
    fn opening_a_project_makes_no_host_db() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = older_checkout(tmp.path(), "fresh");
        let layout = open_project(&dir, &home).unwrap().paths;
        assert!(!path(&home).exists());
        assert!(!layout.db().exists(), "no evidence: nothing moved");
    }

    /// A damaged file is never read as empty: the host stops and says why.
    #[test]
    fn a_file_that_is_no_database_stops_the_host() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(FILE),
            "not a database, but long enough to look like a header to sqlite........",
        )
        .unwrap();
        let err = HostDb::open(home.path()).err().unwrap().to_string();
        assert!(err.contains(FILE), "{err}");
    }
}
