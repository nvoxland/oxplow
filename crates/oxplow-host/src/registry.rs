//! The projects the host knows: `host.db`'s `project` table, each
//! `{ id, path, name }`, in the order they were added.
//!
//! The running host holds `host.db`, so the CLI's `project add|list|remove`
//! go through it (`/host/projects`) while it runs, and open the file
//! themselves only when no host does.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::HostDb;

/// One project the host can start a daemon for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// The checkout's local-state folder's id (`oxplow_config::local_state`):
    /// short and stable, so a URL or a hold never carries a path.
    pub id: String,
    /// The canonical path of the project folder.
    pub path: PathBuf,
    pub name: String,
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error(
        "{0} is not an oxplow project (it has no .oxplow/ folder); open it once in oxplow first"
    )]
    NotAProject(PathBuf),
    #[error("cannot read {0}: {1}")]
    Unreadable(PathBuf, std::io::Error),
    #[error("no project has the id {0}")]
    UnknownProject(String),
    #[error("the projects store failed: {0}")]
    Store(#[from] rusqlite::Error),
}

pub struct Registry {
    db: Arc<HostDb>,
}

fn project_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get(0)?,
        path: PathBuf::from(row.get::<_, String>(1)?),
        name: row.get(2)?,
    })
}

impl Registry {
    pub fn new(db: Arc<HostDb>) -> Self {
        Self { db }
    }

    pub fn list(&self) -> Vec<Project> {
        let conn = self.db.conn();
        let listed = conn
            .prepare("SELECT id, path, name FROM project ORDER BY rowid")
            .and_then(|mut q| q.query_map([], project_of)?.collect::<Result<Vec<_>, _>>());
        listed.unwrap_or_else(|e| {
            tracing::error!(error = %e, "cannot list the projects");
            Vec::new()
        })
    }

    pub fn get(&self, id: &str) -> Option<Project> {
        self.db
            .conn()
            .query_row(
                "SELECT id, path, name FROM project WHERE id = ?1",
                [id],
                project_of,
            )
            .optional()
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, "cannot read a project");
                None
            })
    }

    /// Add the project at `dir`, or return the entry it already has.
    pub fn add(&self, dir: &Path) -> Result<Project, RegistryError> {
        let path = dir
            .canonicalize()
            .map_err(|e| RegistryError::Unreadable(dir.to_path_buf(), e))?;
        if !path.join(".oxplow").is_dir() {
            return Err(RegistryError::NotAProject(path));
        }
        let id = oxplow_config::local_state::resolve(self.db.home(), &path)
            .map_err(|e| RegistryError::Unreadable(path.clone(), e))?
            .id;
        let text = path.to_string_lossy().into_owned();
        let mut conn = self.db.conn();
        let tx = conn.transaction()?;
        let known = tx
            .query_row(
                "SELECT id, path, name FROM project WHERE path = ?1",
                [&text],
                project_of,
            )
            .optional()?;
        if let Some(known) = known {
            return Ok(known);
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| id.clone());
        // The state folder's record names this path, so a row that gave its
        // id to another path is stale.
        tx.execute(
            "INSERT INTO project (id, path, name) VALUES (?1, ?2, ?3)
             ON CONFLICT (id) DO UPDATE SET path = excluded.path, name = excluded.name",
            params![id, text, name],
        )?;
        tx.commit()?;
        Ok(Project { id, path, name })
    }

    pub fn remove(&self, id: &str) -> Result<Project, RegistryError> {
        let conn = self.db.conn();
        // A hold of a project that is gone holds nothing: the rows of one
        // removed while no host ran would start it again later.
        conn.execute("DELETE FROM hold WHERE project = ?1", [id])?;
        conn.query_row(
            "DELETE FROM project WHERE id = ?1 RETURNING id, path, name",
            [id],
            project_of,
        )
        .optional()?
        .ok_or_else(|| RegistryError::UnknownProject(id.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_dir(root: &Path, name: &str) -> PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join(".oxplow")).unwrap();
        dir
    }

    /// `project remove` with no host running restates nothing else: a hold
    /// row of the removed project goes with it.
    #[test]
    fn removing_a_project_drops_its_hold_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let db = HostDb::open(&tmp.path().join("home")).unwrap();
        let reg = Registry::new(db.clone());
        let added = reg.add(&project_dir(tmp.path(), "alpha")).unwrap();
        db.conn()
            .execute(
                "INSERT INTO hold (device, project) VALUES ('dev', ?1)",
                [&added.id],
            )
            .unwrap();
        reg.remove(&added.id).unwrap();
        let left: i64 = db
            .conn()
            .query_row("SELECT count(*) FROM hold", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn a_project_is_added_listed_and_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = Registry::new(HostDb::open(&tmp.path().join("home")).unwrap());
        let dir = project_dir(tmp.path(), "alpha");
        let added = reg.add(&dir).unwrap();
        assert_eq!(added.name, "alpha");
        assert_eq!(added.path, dir.canonicalize().unwrap());
        assert!(
            added.id.starts_with("prj-") && added.id.len() == 12,
            "{}",
            added.id
        );
        assert_eq!(reg.list(), vec![added.clone()]);
        assert_eq!(reg.get(&added.id), Some(added.clone()));

        assert_eq!(reg.remove(&added.id).unwrap(), added);
        assert!(reg.list().is_empty());
        assert!(matches!(
            reg.remove(&added.id),
            Err(RegistryError::UnknownProject(_))
        ));
    }

    #[test]
    fn adding_a_project_twice_keeps_one_entry_and_its_id() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = Registry::new(HostDb::open(&tmp.path().join("home")).unwrap());
        let dir = project_dir(tmp.path(), "alpha");
        let first = reg.add(&dir).unwrap();
        // The same folder by another path (a trailing `.`) is the same project.
        let second = reg.add(&dir.join(".")).unwrap();
        assert_eq!(first, second);
        assert_eq!(reg.list().len(), 1);
    }

    #[test]
    fn a_folder_without_oxplow_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = Registry::new(HostDb::open(&tmp.path().join("home")).unwrap());
        let plain = tmp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(matches!(
            reg.add(&plain),
            Err(RegistryError::NotAProject(_))
        ));
        assert!(matches!(
            reg.add(&tmp.path().join("missing")),
            Err(RegistryError::Unreadable(..))
        ));
        assert!(reg.list().is_empty());
    }

    /// The host names a project by its checkout's local-state folder, so a
    /// URL, a hold and the state on disk agree.
    #[test]
    fn a_projects_id_is_its_local_state_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let reg = Registry::new(HostDb::open(&home).unwrap());
        let dir = project_dir(tmp.path(), "alpha");
        let added = reg.add(&dir).unwrap();
        let state = oxplow_config::local_state::find(&home, &dir)
            .unwrap()
            .expect("adding a project makes its state folder");
        assert_eq!(added.id, state.id);
    }

    /// A row that holds the state folder's id under another path is stale:
    /// adding the folder's checkout points the row at it.
    #[test]
    fn a_stale_row_with_the_id_follows_the_state_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db = HostDb::open(&home).unwrap();
        let dir = project_dir(tmp.path(), "alpha");
        let id = oxplow_config::local_state::resolve(&home, &dir).unwrap().id;
        db.conn()
            .execute(
                "INSERT INTO project (id, path, name) VALUES (?1, '/gone', 'gone')",
                [&id],
            )
            .unwrap();
        let reg = Registry::new(db);
        let added = reg.add(&dir).unwrap();
        assert_eq!(
            (added.id.as_str(), added.name.as_str()),
            (id.as_str(), "alpha")
        );
        assert_eq!(reg.list(), vec![added]);
    }

    #[test]
    fn the_projects_are_kept_in_the_order_they_were_added() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let reg = Registry::new(HostDb::open(&home).unwrap());
        let zeta = reg.add(&project_dir(tmp.path(), "zeta")).unwrap();
        let alpha = reg.add(&project_dir(tmp.path(), "alpha")).unwrap();
        drop(reg);
        let again = Registry::new(HostDb::open(&home).unwrap());
        assert_eq!(again.list(), vec![zeta, alpha]);
    }
}
