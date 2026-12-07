//! Where a checkout's machine-local state lives: one folder per checkout under
//! the home, `<home>/projects/<local id>/`, never inside the checkout, so no
//! commit or branch switch can write it (`.context/architecture.md` "Local
//! state").
//!
//! A checkout's folder is found by its canonical path. Its `checkout.json`
//! records that path and the project id the checkout's committed
//! `project.yaml` named when last resolved; the project id names the project
//! and never selects a folder.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The folder under the home that holds every checkout's state folder.
pub const PROJECTS_DIR: &str = "projects";

/// The record inside a state folder that names its checkout.
pub const RECORD_FILE: &str = "checkout.json";

/// The project-level key holding the committed project id.
pub const PROJECT_ID_KEY: &str = "oxplow.projectId";

/// One checkout's local state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalState {
    /// `prj-` and 8 hex digits of a hash of the checkout's path.
    pub id: String,
    /// `<home>/projects/<id>/`.
    pub dir: PathBuf,
    /// The checkout's canonical path.
    pub checkout: PathBuf,
    /// The project id the checkout named when last resolved.
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
}

/// How many ids a path may take. A clash is rare (8 hex digits of a hash),
/// so a few are plenty; all are looked at before a folder counts as missing,
/// so deleting an earlier clashing folder never orphans a later one.
const MAX_CANDIDATES: u32 = 16;

/// The ids a path may take, best first; a clash with another checkout's
/// folder moves on to the next.
fn id_candidates(path: &Path) -> impl Iterator<Item = String> {
    let path = path.to_path_buf();
    (0..MAX_CANDIDATES).map(move |n| {
        let mut hash = Sha256::new();
        hash.update(path.to_string_lossy().as_bytes());
        hash.update([0]);
        hash.update(n.to_be_bytes());
        format!("prj-{}", hex::encode(&hash.finalize()[..4]))
    })
}

fn read_record(dir: &Path) -> std::io::Result<Option<Record>> {
    match std::fs::read(dir.join(RECORD_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{}: {e}", dir.join(RECORD_FILE).display()),
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// [`read_record`], a record that doesn't parse read as no checkout's (it
/// is logged): one damaged folder must not stop every checkout resolving.
fn read_record_or_skip(dir: &Path) -> std::io::Result<Result<Option<Record>, ()>> {
    match read_record(dir) {
        Ok(record) => Ok(Ok(record)),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            tracing::warn!(error = %e, "local state: a folder's record doesn't parse; passing it over");
            Ok(Err(()))
        }
        Err(e) => Err(e),
    }
}

fn record_bytes(record: &Record) -> std::io::Result<Vec<u8>> {
    serde_json::to_vec_pretty(record).map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{}: {e}", record.path.to_string_lossy()),
        )
    })
}

fn canonical(checkout: &Path) -> std::io::Result<PathBuf> {
    checkout.canonicalize()
}

/// What the candidates of `path` under `projects` hold: the folder that is
/// this checkout's, and the first id with no folder.
struct Scan {
    mine: Option<(String, Record)>,
    free: Option<String>,
}

fn scan(projects: &Path, path: &Path) -> std::io::Result<Scan> {
    let mut free = None;
    for id in id_candidates(path) {
        match read_record_or_skip(&projects.join(&id))? {
            Ok(Some(record)) if record.path == path => {
                return Ok(Scan {
                    mine: Some((id, record)),
                    free,
                })
            }
            Ok(None) if free.is_none() => free = Some(id),
            _ => {}
        }
    }
    Ok(Scan { mine: None, free })
}

fn no_free_id(path: &Path, projects: &Path) -> std::io::Error {
    std::io::Error::other(format!(
        "{} has no free local-state folder in {}: {MAX_CANDIDATES} ids are taken",
        path.display(),
        projects.display()
    ))
}

/// The project id `checkout`'s committed `project.yaml` names, if any. A file
/// that is missing or doesn't parse names none.
pub fn project_id(checkout: &Path) -> Option<String> {
    let text = std::fs::read_to_string(crate::config_path(checkout)).ok()?;
    let doc: serde_yaml::Value = serde_yaml::from_str(&text).ok()?;
    doc.get(PROJECT_ID_KEY)?
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

/// The project id `checkout` names, written into its `project.yaml` first when
/// it names none (the person commits it, so every clone shares it).
pub fn ensure_project_id(checkout: &Path) -> Result<String, crate::settings::SettingsError> {
    if let Some(id) = project_id(checkout) {
        return Ok(id);
    }
    let id = uuid::Uuid::new_v4().to_string();
    crate::settings::write_layer_key(
        &crate::config_path(checkout),
        PROJECT_ID_KEY,
        Some(&serde_json::Value::String(id.clone())),
    )?;
    // Another process may have written its own first: its id stands.
    Ok(project_id(checkout).unwrap_or(id))
}

/// `checkout`'s state folder if it has one; makes nothing.
pub fn find(home: &Path, checkout: &Path) -> std::io::Result<Option<LocalState>> {
    let path = canonical(checkout)?;
    let projects = home.join(PROJECTS_DIR);
    Ok(scan(&projects, &path)?.mine.map(|(id, record)| LocalState {
        dir: projects.join(&id),
        id,
        checkout: path,
        project_id: record.project_id,
    }))
}

/// `checkout`'s state folder, or the one [`resolve`] would make for it;
/// makes nothing. For a reader that must leave nothing behind: a folder not
/// made yet reads as empty.
pub fn locate(home: &Path, checkout: &Path) -> std::io::Result<LocalState> {
    let path = canonical(checkout)?;
    let projects = home.join(PROJECTS_DIR);
    match scan(&projects, &path)? {
        Scan {
            mine: Some((id, record)),
            ..
        } => Ok(LocalState {
            dir: projects.join(&id),
            id,
            checkout: path,
            project_id: record.project_id,
        }),
        Scan { free: Some(id), .. } => Ok(LocalState {
            dir: projects.join(&id),
            id,
            project_id: project_id(&path),
            checkout: path,
        }),
        Scan { free: None, .. } => Err(no_free_id(&path, &projects)),
    }
}

/// `checkout`'s state folder, made the first time. Its record follows the
/// project id the checkout names now.
pub fn resolve(home: &Path, checkout: &Path) -> std::io::Result<LocalState> {
    let path = canonical(checkout)?;
    let named = project_id(&path);
    let projects = home.join(PROJECTS_DIR);
    std::fs::create_dir_all(&projects)?;
    let found = match scan(&projects, &path)?.mine {
        Some(found) => found,
        None => make(&projects, &path, &named)?,
    };
    let (id, record) = found;
    let dir = projects.join(&id);
    if record.project_id != named {
        let record = Record {
            path: path.clone(),
            project_id: named.clone(),
        };
        crate::write_atomic(&dir.join(RECORD_FILE), &record_bytes(&record)?)?;
    }
    Ok(LocalState {
        id,
        dir,
        checkout: path,
        project_id: named,
    })
}

/// Make `path`'s folder at the first free id, or find the one another
/// process made for it meanwhile.
fn make(projects: &Path, path: &Path, named: &Option<String>) -> std::io::Result<(String, Record)> {
    let record = Record {
        path: path.to_path_buf(),
        project_id: named.clone(),
    };
    let bytes = record_bytes(&record)?;
    for id in id_candidates(path) {
        let dir = projects.join(&id);
        match read_record_or_skip(&dir)? {
            Ok(Some(found)) if found.path == path => return Ok((id, found)),
            Ok(None) => {}
            _ => continue,
        }
        // Stage the folder with its record, then rename it into place: a
        // reader sees no folder or a whole one, and of two processes making
        // it, the second finds the first's.
        let staging = projects.join(format!(".new-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&staging)?;
        std::fs::write(staging.join(RECORD_FILE), &bytes)?;
        match std::fs::rename(&staging, &dir) {
            Ok(()) => return Ok((id, record)),
            Err(_) if dir.is_dir() => {
                let _ = std::fs::remove_dir_all(&staging);
                match read_record_or_skip(&dir)? {
                    Ok(Some(found)) if found.path == path => return Ok((id, found)),
                    Ok(None) => {
                        return Err(std::io::Error::other(format!(
                            "{} has no {RECORD_FILE}",
                            dir.display()
                        )))
                    }
                    _ => continue,
                }
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(e);
            }
        }
    }
    Err(no_free_id(path, projects))
}

/// Every checkout's state folder under `home`.
pub fn list(home: &Path) -> std::io::Result<Vec<LocalState>> {
    let projects = home.join(PROJECTS_DIR);
    let entries = match std::fs::read_dir(&projects) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut states = Vec::new();
    for entry in entries {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if !id.starts_with("prj-") {
            continue;
        }
        if let Ok(Some(record)) = read_record_or_skip(&entry.path())? {
            states.push(LocalState {
                id,
                dir: entry.path(),
                checkout: record.path,
                project_id: record.project_id,
            });
        }
    }
    states.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(states)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkout(root: &Path, name: &str, project_id: Option<&str>) -> PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join(".oxplow")).unwrap();
        if let Some(id) = project_id {
            std::fs::write(
                dir.join(".oxplow/project.yaml"),
                format!("{PROJECT_ID_KEY}: {id}\n"),
            )
            .unwrap();
        }
        dir.canonicalize().unwrap()
    }

    #[test]
    fn a_checkouts_state_is_under_the_home_and_found_again() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = checkout(tmp.path(), "alpha", Some("p-1"));
        assert_eq!(find(&home, &dir).unwrap(), None, "nothing before resolve");
        let state = resolve(&home, &dir).unwrap();
        assert!(state.dir.starts_with(home.join(PROJECTS_DIR)));
        assert!(!state.dir.starts_with(&dir), "never inside the checkout");
        assert!(state.id.starts_with("prj-") && state.id.len() == 12);
        assert_eq!(state.checkout, dir);
        assert_eq!(state.project_id.as_deref(), Some("p-1"));
        assert_eq!(resolve(&home, &dir.join(".")).unwrap(), state);
        assert_eq!(find(&home, &dir).unwrap(), Some(state.clone()));
        assert_eq!(list(&home).unwrap(), vec![state]);
    }

    /// A reader learns where the folder is, or would be, and leaves nothing
    /// behind; once made, it is the folder [`resolve`] made.
    #[test]
    fn locate_names_the_folder_and_makes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = checkout(tmp.path(), "alpha", Some("p-1"));
        let planned = locate(&home, &dir).unwrap();
        assert!(!home.exists(), "nothing made");
        assert_eq!(planned.checkout, dir);
        assert_eq!(planned.project_id.as_deref(), Some("p-1"));
        let made = resolve(&home, &dir).unwrap();
        assert_eq!(planned, made);
        assert_eq!(locate(&home, &dir).unwrap(), made);
    }

    /// Two clones of one project (same committed id) keep their own state.
    #[test]
    fn two_checkouts_naming_one_project_have_their_own_state() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let a = resolve(&home, &checkout(tmp.path(), "a", Some("same"))).unwrap();
        let b = resolve(&home, &checkout(tmp.path(), "b", Some("same"))).unwrap();
        assert_ne!(a.dir, b.dir);
        assert_eq!(a.project_id, b.project_id);
    }

    /// A folder already holding another path's record (an id clash) is
    /// passed over for the next id.
    #[test]
    fn a_clash_moves_to_the_next_id() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = checkout(tmp.path(), "alpha", None);
        let first = id_candidates(&dir).next().unwrap();
        let taken = home.join(PROJECTS_DIR).join(&first);
        std::fs::create_dir_all(&taken).unwrap();
        std::fs::write(
            taken.join(RECORD_FILE),
            record_bytes(&Record {
                path: PathBuf::from("/elsewhere"),
                project_id: None,
            })
            .unwrap(),
        )
        .unwrap();
        let state = resolve(&home, &dir).unwrap();
        assert_ne!(state.id, first);
        assert_eq!(find(&home, &dir).unwrap(), Some(state));
    }

    /// The record follows the id the checkout names now.
    #[test]
    fn the_record_follows_the_checkouts_project_id() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = checkout(tmp.path(), "alpha", None);
        assert_eq!(resolve(&home, &dir).unwrap().project_id, None);
        let id = ensure_project_id(&dir).unwrap();
        assert_eq!(resolve(&home, &dir).unwrap().project_id, Some(id.clone()));
        assert_eq!(find(&home, &dir).unwrap().unwrap().project_id, Some(id));
    }

    /// After a clash, the earlier folder may go (its checkout deleted): the
    /// later one is still found, never orphaned by a new folder at the
    /// first id.
    #[test]
    fn a_later_candidate_is_found_when_an_earlier_one_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = checkout(tmp.path(), "alpha", None);
        let first = id_candidates(&dir).next().unwrap();
        let taken = home.join(PROJECTS_DIR).join(&first);
        std::fs::create_dir_all(&taken).unwrap();
        std::fs::write(
            taken.join(RECORD_FILE),
            record_bytes(&Record {
                path: PathBuf::from("/elsewhere"),
                project_id: None,
            })
            .unwrap(),
        )
        .unwrap();
        let state = resolve(&home, &dir).unwrap();
        std::fs::remove_dir_all(&taken).unwrap();
        assert_eq!(find(&home, &dir).unwrap(), Some(state.clone()));
        assert_eq!(locate(&home, &dir).unwrap(), state);
        assert_eq!(resolve(&home, &dir).unwrap(), state);
    }

    /// A candidate whose record doesn't parse is another checkout's, as far
    /// as this one knows: it is passed over, not an error.
    #[test]
    fn a_corrupt_record_is_passed_over() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = checkout(tmp.path(), "alpha", None);
        let first = id_candidates(&dir).next().unwrap();
        let broken = home.join(PROJECTS_DIR).join(&first);
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join(RECORD_FILE), "{ not json").unwrap();
        assert_eq!(find(&home, &dir).unwrap(), None);
        let state = resolve(&home, &dir).unwrap();
        assert_ne!(state.id, first);
        assert_eq!(find(&home, &dir).unwrap(), Some(state.clone()));
        assert_eq!(locate(&home, &dir).unwrap(), state.clone());
        assert_eq!(list(&home).unwrap(), vec![state]);
    }

    /// A path that is no UTF-8 can't be written in a record: an error, not
    /// a panic.
    #[test]
    #[cfg(unix)]
    fn a_path_that_is_no_utf8_is_an_error() {
        use std::os::unix::ffi::OsStrExt;
        let record = Record {
            path: PathBuf::from(std::ffi::OsStr::from_bytes(b"/work/\xffapp")),
            project_id: None,
        };
        let written = std::panic::catch_unwind(|| {
            let _ = record_bytes(&record);
        });
        assert!(written.is_ok(), "panicked");
        assert!(record_bytes(&record).is_err());
    }

    #[test]
    fn ensure_project_id_writes_one_id_and_keeps_it() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = checkout(tmp.path(), "alpha", None);
        std::fs::write(
            dir.join(".oxplow/project.yaml"),
            "# kept\noxplow.projectName: Alpha\n",
        )
        .unwrap();
        let id = ensure_project_id(&dir).unwrap();
        assert!(uuid::Uuid::parse_str(&id).is_ok(), "{id}");
        assert_eq!(ensure_project_id(&dir).unwrap(), id, "kept");
        let text = std::fs::read_to_string(dir.join(".oxplow/project.yaml")).unwrap();
        assert!(text.contains("# kept") && text.contains("oxplow.projectName: Alpha"));
        assert_eq!(project_id(&dir), Some(id));
    }

    #[test]
    fn a_missing_or_broken_project_yaml_names_no_id() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = checkout(tmp.path(), "alpha", None);
        assert_eq!(project_id(&dir), None);
        std::fs::write(dir.join(".oxplow/project.yaml"), ": : [").unwrap();
        assert_eq!(project_id(&dir), None);
    }
}

#[cfg(test)]
mod setting_tests {
    use super::*;

    /// The id is a registered project setting: a project.yaml naming one
    /// loads, and one naming a blank id is refused.
    #[test]
    fn the_project_id_is_a_registered_setting() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir_all(dir.join(".oxplow")).unwrap();
        let none = tmp.path().join("no-global");
        std::fs::write(crate::config_path(dir), format!("{PROJECT_ID_KEY}: abc\n")).unwrap();
        crate::load_project_config_with_global(
            &crate::layout::Layout::in_checkout(dir),
            Some(&none),
        )
        .unwrap();
        std::fs::write(
            crate::config_path(dir),
            format!("{PROJECT_ID_KEY}: \"  \"\n"),
        )
        .unwrap();
        let err = crate::load_project_config_with_global(
            &crate::layout::Layout::in_checkout(dir),
            Some(&none),
        )
        .unwrap_err();
        assert!(err.to_string().contains(PROJECT_ID_KEY), "{err}");
    }
}
