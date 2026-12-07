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

use oxplow_config::local_state::{self, Answer, Question, QuestionKind, ResolveError};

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
        "{0} is not an oxplow project (it has no .oxplow/project.yaml); open it once in oxplow first"
    )]
    NotAProject(PathBuf),
    #[error("cannot read {0}: {1}")]
    Unreadable(PathBuf, std::io::Error),
    #[error("no project has the id {0}")]
    UnknownProject(String),
    #[error("the projects store failed: {0}")]
    Store(#[from] rusqlite::Error),
    /// A person must answer this before the folder is a project here
    /// (`oxplow_config::local_state::question`).
    #[error("{}", .0.text)]
    Ask(Box<Question>),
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

    /// Add the project at `dir`, or return the entry it already has. A
    /// folder a person must be asked about first is [`RegistryError::Ask`]:
    /// the caller asks and calls [`add_answering`](Self::add_answering).
    pub fn add(&self, dir: &Path) -> Result<Project, RegistryError> {
        self.add_with(dir, None)
    }

    /// [`add`](Self::add) with the person's answer to the question it asked.
    pub fn add_answering(
        &self,
        dir: &Path,
        asked: &Question,
        answer: Answer,
    ) -> Result<Project, RegistryError> {
        self.add_with(dir, Some((asked, answer)))
    }

    fn add_with(
        &self,
        dir: &Path,
        answered: Option<(&Question, Answer)>,
    ) -> Result<Project, RegistryError> {
        let path = dir
            .canonicalize()
            .map_err(|e| RegistryError::Unreadable(dir.to_path_buf(), e))?;
        if !oxplow_config::is_project(&path) {
            return Err(RegistryError::NotAProject(path));
        }
        let home = self.db.home();
        // Whether the answer took over another checkout's folder.
        let resolved = match answered {
            None => local_state::resolve(home, &path).map(|state| (state, false)),
            Some((asked, answer)) => local_state::answer(home, &path, asked, answer).map(|done| {
                let took_over =
                    done.applied && asked.kind == QuestionKind::TakeOver && answer == Answer::Keep;
                (done.state, took_over)
            }),
        };
        let (id, took_over) = match resolved {
            Ok((state, took_over)) => (state.id, took_over),
            Err(ResolveError::Ask(q)) => return Err(RegistryError::Ask(q)),
            Err(ResolveError::Io(e)) => return Err(RegistryError::Unreadable(path, e)),
        };
        let text = path.to_string_lossy().into_owned();
        let mut conn = self.db.conn();
        let tx = conn.transaction()?;
        // Rows whose state folder is no longer theirs: this path's under
        // another id (the person started fresh), and the row of a folder a
        // moved checkout took over.
        let mut stale = vec![(text.clone(), id.clone())];
        if let Some((asked, _)) = answered.filter(|_| took_over) {
            stale.push((
                asked.recorded_path.to_string_lossy().into_owned(),
                String::new(),
            ));
        }
        for (gone_path, keep_id) in &stale {
            tx.execute(
                "DELETE FROM hold WHERE project IN
                   (SELECT id FROM project WHERE path = ?1 AND id != ?2)",
                [gone_path, keep_id],
            )?;
            tx.execute(
                "DELETE FROM project WHERE path = ?1 AND id != ?2",
                [gone_path, keep_id],
            )?;
        }
        let known = tx
            .query_row(
                "SELECT id, path, name FROM project WHERE path = ?1",
                [&text],
                project_of,
            )
            .optional()?;
        if let Some(known) = known {
            tx.commit()?;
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

    /// What a person must answer before the project at `path` starts.
    pub fn question(&self, path: &Path) -> std::io::Result<Option<Question>> {
        local_state::question(self.db.home(), path)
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
        std::fs::write(dir.join(".oxplow/project.yaml"), "").unwrap();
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

    fn with_id(root: &Path, name: &str, id: &str) -> PathBuf {
        let dir = project_dir(root, name);
        std::fs::write(
            dir.join(".oxplow/project.yaml"),
            format!("oxplow.projectId: {id}\n"),
        )
        .unwrap();
        dir.canonicalize().unwrap()
    }

    fn asked(reg: &Registry, dir: &Path) -> Question {
        match reg.add(dir) {
            Err(RegistryError::Ask(q)) => *q,
            other => panic!("expected a question, got {other:?}"),
        }
    }

    /// A moved checkout is asked about before it is registered; taking over
    /// its old state replaces the old path's row with the new one.
    #[test]
    fn a_moved_checkout_is_asked_and_its_row_follows_the_take_over() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = Registry::new(HostDb::open(&tmp.path().join("home")).unwrap());
        let old = reg.add(&with_id(tmp.path(), "alpha", "p-1")).unwrap();
        std::fs::rename(tmp.path().join("alpha"), tmp.path().join("beta")).unwrap();
        let new = tmp.path().join("beta").canonicalize().unwrap();

        let q = asked(&reg, &new);
        assert_eq!(
            (q.kind, q.state.as_str()),
            (QuestionKind::TakeOver, old.id.as_str())
        );
        assert_eq!(reg.list(), vec![old.clone()], "nothing registered yet");

        let taken = reg.add_answering(&new, &q, Answer::Keep).unwrap();
        assert_eq!(
            (taken.path.as_path(), taken.name.as_str()),
            (new.as_path(), "beta")
        );
        assert_eq!(
            reg.list(),
            vec![taken.clone()],
            "the old path's row is gone"
        );
        assert_eq!(reg.add(&new).unwrap(), taken, "asked once");
    }

    /// Another project cloned at a registered path is asked about; starting
    /// fresh gives the path a new id, and the row follows it.
    #[test]
    fn another_project_at_a_registered_path_is_asked() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = Registry::new(HostDb::open(&tmp.path().join("home")).unwrap());
        let dir = with_id(tmp.path(), "alpha", "p-1");
        let old = reg.add(&dir).unwrap();
        with_id(tmp.path(), "alpha", "p-2");
        let q = asked(&reg, &dir);
        assert_eq!(q.kind, QuestionKind::OtherProject);
        let fresh = reg.add_answering(&dir, &q, Answer::Fresh).unwrap();
        assert_ne!(fresh.id, old.id);
        assert_eq!(reg.list(), vec![fresh.clone()]);
        assert_eq!(reg.add(&dir).unwrap(), fresh);
    }

    /// An answer to a question that no longer stands is not applied, so the
    /// row and holds of the folder it named stay: nothing was taken over.
    #[test]
    fn an_answer_not_applied_keeps_the_other_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let db = HostDb::open(&tmp.path().join("home")).unwrap();
        let reg = Registry::new(db.clone());
        let old = reg.add(&with_id(tmp.path(), "alpha", "p-1")).unwrap();
        db.conn()
            .execute(
                "INSERT INTO hold (device, project) VALUES ('dev', ?1)",
                [&old.id],
            )
            .unwrap();
        std::fs::rename(tmp.path().join("alpha"), tmp.path().join("beta")).unwrap();
        let new = tmp.path().join("beta").canonicalize().unwrap();
        let q = asked(&reg, &new);
        // The question stops standing: the checkout names no project now.
        std::fs::write(new.join(".oxplow/project.yaml"), "").unwrap();

        let added = reg.add_answering(&new, &q, Answer::Keep).unwrap();

        assert_ne!(added.id, old.id);
        assert!(reg.list().contains(&old), "{:?}", reg.list());
        let holds: i64 = db
            .conn()
            .query_row(
                "SELECT count(*) FROM hold WHERE project = ?1",
                [&old.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(holds, 1);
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
