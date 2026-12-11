//! Where a checkout's machine-local state lives: one folder per checkout under
//! the home, `<home>/projects/<local id>/`, never inside the checkout, so no
//! commit or branch switch can write it (`.context/architecture.md` "Local
//! state").
//!
//! A checkout's folder is found by its canonical path. Its `checkout.json`
//! records that path and the project id the checkout's committed
//! `project.yaml` named when last resolved; the project id names the project
//! and never selects a folder. Only a person moves a folder to another
//! checkout or project: [`resolve`] stops on a [`Question`] (a moved
//! checkout, another project at a reused path), which [`answer`] applies.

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
    /// Let go of by its checkout (another project took the path, and the
    /// person started fresh): no checkout's, until one of its project takes
    /// it over.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unlinked: bool,
}

/// Written in a state folder that a moved checkout took over: the path the
/// checkout had, which its database still names. The daemon rewrites those
/// paths at its next open and removes the file.
pub const MOVED_FROM_FILE: &str = "moved-from";

/// What a person must say before a checkout gets its state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub kind: QuestionKind,
    /// The checkout being opened (canonical).
    pub checkout: PathBuf,
    /// The state folder asked about, by id.
    pub state: String,
    /// The checkout that folder records.
    pub recorded_path: PathBuf,
    /// The project id that folder records.
    pub recorded_project: Option<String>,
    /// The question, for a person. Neither answer is a default: either can
    /// lose or give away state (a project id can be copied, and ids change
    /// while a team first adopts one), so the person picks.
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QuestionKind {
    /// The checkout has no state folder, and a folder of its project lost
    /// its checkout (moved or renamed): take it over?
    TakeOver,
    /// The checkout's folder holds another project's state (a clone of
    /// another project at a path that was reused): keep it?
    OtherProject,
}

/// A person's answer to a [`Question`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Answer {
    /// Take over, or keep, the folder asked about.
    Keep,
    /// Start with an empty folder; the one asked about stays, unlinked.
    Fresh,
}

/// Why a checkout's state was not resolved.
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A person must answer this first ([`answer`]).
    #[error("{}", .0.text)]
    Ask(Box<Question>),
}

impl From<ResolveError> for std::io::Error {
    fn from(e: ResolveError) -> Self {
        match e {
            ResolveError::Io(e) => e,
            ResolveError::Ask(q) => {
                std::io::Error::other(format!("{} Open the project in oxplow to answer.", q.text))
            }
        }
    }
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

/// The path a checkout's state is found by: its canonical path, or for a
/// checkout in a linked git worktree the same folder in the main worktree
/// ([`main_checkout`]): a worktree has no state of its own.
fn canonical(checkout: &Path) -> std::io::Result<PathBuf> {
    let path = checkout.canonicalize()?;
    Ok(main_checkout(&path).unwrap_or(path))
}

/// For `path` (canonical) inside a linked git worktree (its `.git` is a
/// file naming a folder with a `commondir`), the same folder in the main
/// worktree, when that folder is there. None for any other checkout: a main
/// worktree, a submodule (no `commondir`), a worktree of a bare repository.
pub fn main_checkout(path: &Path) -> Option<PathBuf> {
    let root = path
        .ancestors()
        .find(|dir| std::fs::symlink_metadata(dir.join(".git")).is_ok())?;
    let dot_git = root.join(".git");
    if !std::fs::symlink_metadata(&dot_git).ok()?.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let gitdir = root.join(text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim());
    let common = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let common = gitdir.join(common.trim()).canonicalize().ok()?;
    if common.file_name()? != ".git" {
        return None;
    }
    let main = common.parent()?.join(path.strip_prefix(root).ok()?);
    let main = main.canonicalize().ok()?;
    (main != path).then_some(main)
}

/// What the candidates of `path` under `projects` hold: the folder that is
/// this checkout's, and the first id with no folder.
struct Scan {
    mine: Option<(String, Record)>,
    free: Option<String>,
}

fn scan(projects: &Path, path: &Path) -> std::io::Result<Scan> {
    let mut found = Scan {
        mine: None,
        free: None,
    };
    for id in id_candidates(path) {
        if found.mine.is_some() && found.free.is_some() {
            break;
        }
        match read_record_or_skip(&projects.join(&id))? {
            Ok(Some(record)) if found.mine.is_none() && record.path == path && !record.unlinked => {
                found.mine = Some((id, record));
            }
            Ok(None) if found.free.is_none() => found.free = Some(id),
            _ => {}
        }
    }
    Ok(found)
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

/// What a person must answer before `checkout` gets its state; reads only.
/// [`resolve`] stops on it; [`answer`] applies the person's answer.
pub fn question(home: &Path, checkout: &Path) -> std::io::Result<Option<Question>> {
    let path = canonical(checkout)?;
    let named = project_id(&path);
    let projects = home.join(PROJECTS_DIR);
    Ok(ask(&projects, &path, &named, &scan(&projects, &path)?))
}

/// The question `path`, naming `named`, stands on, given its [`Scan`]. A
/// folder of the project `named` with no checkout is offered first, even
/// when the path's own folder holds another project: a folder let go of by
/// starting fresh is never stranded.
fn ask(projects: &Path, path: &Path, named: &Option<String>, scanned: &Scan) -> Option<Question> {
    let named = named.as_deref()?;
    let orphan =
        || orphan_of(projects, named).map(|(id, record)| Question::take_over(path, &id, &record));
    match &scanned.mine {
        Some((id, record)) => match record.project_id.as_deref() {
            Some(held) if held != named => {
                Some(orphan().unwrap_or_else(|| Question::other_project(path, id, record)))
            }
            _ => None,
        },
        None => orphan(),
    }
}

/// A folder of the project `named` with no checkout: its checkout is gone
/// (moved or renamed), or it was let go of. A folder whose checkout is still
/// there is a second clone's, never offered.
fn orphan_of(projects: &Path, named: &str) -> Option<(String, Record)> {
    let entries = std::fs::read_dir(projects).ok()?;
    let mut found: Vec<(String, Record)> = entries
        .flatten()
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().into_owned();
            let record = read_record(&e.path()).ok().flatten()?;
            Some((id, record))
        })
        .filter(|(id, record)| {
            id.starts_with("prj-")
                && record.project_id.as_deref() == Some(named)
                && (record.unlinked || !record.path.exists())
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.into_iter().next()
}

impl Question {
    fn take_over(path: &Path, id: &str, record: &Record) -> Self {
        let name = record
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| id.to_string());
        Question {
            kind: QuestionKind::TakeOver,
            checkout: path.to_path_buf(),
            state: id.to_string(),
            recorded_path: record.path.clone(),
            recorded_project: record.project_id.clone(),
            text: format!(
                "Take over the state of {name} from {}?",
                record.path.display()
            ),
        }
    }

    fn other_project(path: &Path, id: &str, record: &Record) -> Self {
        let held = record.project_id.as_deref().unwrap_or("another project");
        Question {
            kind: QuestionKind::OtherProject,
            checkout: path.to_path_buf(),
            state: id.to_string(),
            recorded_path: record.path.clone(),
            recorded_project: record.project_id.clone(),
            text: format!(
                "This folder held another project ({held}); keep its local state, or start fresh?"
            ),
        }
    }

    /// Whether `other` asks about the same folder in the same way.
    fn same(&self, other: &Question) -> bool {
        (self.kind, &self.checkout, &self.state, &self.recorded_path)
            == (
                other.kind,
                &other.checkout,
                &other.state,
                &other.recorded_path,
            )
    }
}

/// What [`answer`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answered {
    /// The checkout's state now.
    pub state: LocalState,
    /// Whether the answer was applied; not when the question no longer
    /// stood and the state resolved as it is.
    pub applied: bool,
}

/// `checkout`'s state as a person answered `asked`. A question that no
/// longer stands is not applied: the one that stands now is asked
/// ([`ResolveError::Ask`]), and with none the state resolves as it is.
pub fn answer(
    home: &Path,
    checkout: &Path,
    asked: &Question,
    answer: Answer,
) -> Result<Answered, ResolveError> {
    let path = canonical(checkout)?;
    let named = project_id(&path);
    let projects = home.join(PROJECTS_DIR);
    std::fs::create_dir_all(&projects)?;
    let scanned = scan(&projects, &path)?;
    match ask(&projects, &path, &named, &scanned) {
        None => {
            return Ok(Answered {
                state: resolve(home, &path)?,
                applied: false,
            })
        }
        Some(now) if !now.same(asked) => return Err(ResolveError::Ask(Box::new(now))),
        Some(_) => {}
    }
    let asked_dir = projects.join(&asked.state);
    // A take-over question for a path whose folder holds another project:
    // that folder is let go of either way, kept for its own project.
    if asked.kind == QuestionKind::TakeOver {
        if let Some((id, _)) = &scanned.mine {
            unlink(&projects.join(id))?;
        }
    }
    match (asked.kind, answer) {
        (QuestionKind::TakeOver, Answer::Keep) => {
            let free = scanned.free.ok_or_else(|| no_free_id(&path, &projects))?;
            take_over(&asked_dir, &projects.join(&free), &path, &named)?;
        }
        (QuestionKind::OtherProject, Answer::Keep) => {
            let record = Record {
                path: path.clone(),
                project_id: named.clone(),
                unlinked: false,
            };
            crate::write_atomic(&asked_dir.join(RECORD_FILE), &record_bytes(&record)?)?;
        }
        (QuestionKind::OtherProject, Answer::Fresh) => {
            unlink(&asked_dir)?;
            make(&projects, &path, &named)?;
        }
        (QuestionKind::TakeOver, Answer::Fresh) => {
            make(&projects, &path, &named)?;
        }
    }
    Ok(Answered {
        state: resolve(home, &path)?,
        applied: true,
    })
}

/// Mark the folder `dir` let go of by its checkout: no checkout's, found
/// by a checkout of its project later ([`orphan_of`]).
fn unlink(dir: &Path) -> std::io::Result<()> {
    let _held = hold_unused(dir)?;
    let mut record = read_record(dir)?
        .ok_or_else(|| std::io::Error::other(format!("{} has no {RECORD_FILE}", dir.display())))?;
    record.unlinked = true;
    crate::write_atomic(&dir.join(RECORD_FILE), &record_bytes(&record)?)
}

/// The folder `dir`'s instance lock, taken: an oxplow running on it refuses
/// a change of whose it is.
fn hold_unused(dir: &Path) -> std::io::Result<std::fs::File> {
    use fs2::FileExt;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("instance.lock"))?;
    file.try_lock_exclusive().map_err(|_| {
        std::io::Error::other(format!(
            "{} is in use by a running oxplow; quit it first",
            dir.display()
        ))
    })?;
    Ok(file)
}

/// Re-point the folder `from` at the checkout `path`: it moves to `to`, an
/// id `path` takes, so it is found by path like any other. The paths its
/// database names are rewritten by the daemon later ([`MOVED_FROM_FILE`]).
fn take_over(from: &Path, to: &Path, path: &Path, named: &Option<String>) -> std::io::Result<()> {
    let held = hold_unused(from)?;
    let record = read_record(from)?
        .ok_or_else(|| std::io::Error::other(format!("{} has no {RECORD_FILE}", from.display())))?;
    // The first path stands when an earlier take-over's is not rewritten yet.
    let moved_from = from.join(MOVED_FROM_FILE);
    if !moved_from.exists() && record.path != path {
        crate::write_atomic(&moved_from, record.path.to_string_lossy().as_bytes())?;
    }
    std::fs::rename(from, to)?;
    drop(held);
    let record = Record {
        path: path.to_path_buf(),
        project_id: named.clone(),
        unlinked: false,
    };
    crate::write_atomic(&to.join(RECORD_FILE), &record_bytes(&record)?)
}

/// `checkout`'s state folder, made the first time. Its record follows the
/// project id the checkout names now. A checkout a person must be asked
/// about first ([`question`]) is not resolved: [`ResolveError::Ask`]. A
/// process with no person to ask stops there; one with a person asks and
/// calls [`answer`].
pub fn resolve(home: &Path, checkout: &Path) -> Result<LocalState, ResolveError> {
    let path = canonical(checkout)?;
    let named = project_id(&path);
    let projects = home.join(PROJECTS_DIR);
    std::fs::create_dir_all(&projects)?;
    let scanned = scan(&projects, &path)?;
    if let Some(q) = ask(&projects, &path, &named, &scanned) {
        return Err(ResolveError::Ask(Box::new(q)));
    }
    let found = match scanned.mine {
        Some(found) => found,
        None => make(&projects, &path, &named)?,
    };
    let (id, record) = found;
    let dir = projects.join(&id);
    if record.project_id != named {
        let record = Record {
            path: path.clone(),
            project_id: named.clone(),
            unlinked: false,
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
        unlinked: false,
    };
    let bytes = record_bytes(&record)?;
    for id in id_candidates(path) {
        let dir = projects.join(&id);
        match read_record_or_skip(&dir)? {
            Ok(Some(found)) if found.path == path && !found.unlinked => return Ok((id, found)),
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
                let adopted = adopt_cache(&staging, &dir);
                let _ = std::fs::remove_dir_all(&staging);
                adopted?;
                match read_record_or_skip(&dir)? {
                    Ok(Some(found)) if found.path == path && !found.unlinked => {
                        return Ok((id, found))
                    }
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

/// Give `dir`, a folder with no record, the one in `staging`. A reader may
/// cache the extensions that ship with oxplow in the folder a checkout will
/// get before any oxplow opened it ([`locate`]), so such a folder is the
/// checkout's. One that holds a database is left as it is: it lost its
/// record, and nothing says whose it is. A record another process wrote
/// meanwhile stands (a link never replaces a file).
fn adopt_cache(staging: &Path, dir: &Path) -> std::io::Result<()> {
    if crate::layout::Layout::new(dir, dir).db().exists() {
        return Ok(());
    }
    match std::fs::hard_link(staging.join(RECORD_FILE), dir.join(RECORD_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

/// Every checkout's state folder under `home`; one let go of is no
/// checkout's.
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
            if record.unlinked {
                continue;
            }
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

    /// A reader (`oxplow extension check`) may cache the extensions that ship
    /// with oxplow in the folder a checkout will get, before any oxplow
    /// opened it. The first open takes that folder, with what it holds.
    #[test]
    fn a_folder_a_reader_cached_into_first_becomes_the_checkouts() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let alpha = checkout(tmp.path(), "alpha", None);
        let located = locate(&home, &alpha).unwrap();
        std::fs::create_dir_all(located.dir.join("runtime")).unwrap();
        std::fs::write(located.dir.join("runtime/cached"), "x").unwrap();

        let state = resolve(&home, &alpha).unwrap();
        assert_eq!(state.dir, located.dir);
        assert!(state.dir.join("runtime/cached").exists());
        assert_eq!(find(&home, &alpha).unwrap(), Some(state));
    }

    /// A folder with a project's database but no record says nothing of
    /// whose it is: it is refused, not taken.
    #[test]
    fn a_folder_with_a_database_and_no_record_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let alpha = checkout(tmp.path(), "alpha", None);
        let dir = locate(&home, &alpha).unwrap().dir;
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("local.sqlite"), "x").unwrap();

        let err = resolve(&home, &alpha).expect_err("refused");
        assert!(err.to_string().contains("has no checkout.json"), "{err}");
        assert!(!dir.join(RECORD_FILE).exists());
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
                unlinked: false,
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
                unlinked: false,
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
            unlinked: false,
        };
        let written = std::panic::catch_unwind(|| {
            let _ = record_bytes(&record);
        });
        assert!(written.is_ok(), "panicked");
        assert!(record_bytes(&record).is_err());
    }

    /// The question `resolve` stops on, or a panic naming what it gave.
    fn asked(home: &Path, dir: &Path) -> Question {
        match resolve(home, dir) {
            Err(ResolveError::Ask(q)) => *q,
            other => panic!("expected a question, got {other:?}"),
        }
    }

    /// A checkout moved to `to`: its old folder is gone.
    fn move_checkout(from: &Path, to: &Path) -> PathBuf {
        std::fs::rename(from, to).unwrap();
        to.canonicalize().unwrap()
    }

    /// A moved checkout finds its project's folder, whose checkout is gone,
    /// and asks before it takes it over; nothing is made or moved first.
    #[test]
    fn a_moved_checkout_asks_before_it_takes_over() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let old = checkout(tmp.path(), "alpha", Some("p-1"));
        let before = resolve(&home, &old).unwrap();
        std::fs::write(before.dir.join("local.sqlite"), "mine").unwrap();
        let new = move_checkout(&old, &tmp.path().join("beta"));

        let q = asked(&home, &new);
        assert_eq!(q.kind, QuestionKind::TakeOver);
        assert_eq!(
            (q.state.as_str(), q.recorded_path.as_path()),
            (before.id.as_str(), old.as_path())
        );
        assert!(
            q.text.contains("alpha") && q.text.contains(&*old.to_string_lossy()),
            "{}",
            q.text
        );
        assert_eq!(question(&home, &new).unwrap(), Some(q.clone()));
        assert_eq!(list(&home).unwrap(), vec![before.clone()], "nothing made");
        assert_eq!(find(&home, &new).unwrap(), None);

        let taken = answer(&home, &new, &q, Answer::Keep).unwrap().state;
        assert_eq!(taken.checkout, new);
        assert_eq!(taken.project_id.as_deref(), Some("p-1"));
        assert_eq!(
            std::fs::read_to_string(taken.dir.join("local.sqlite")).unwrap(),
            "mine"
        );
        assert_eq!(
            std::fs::read_to_string(taken.dir.join(MOVED_FROM_FILE)).unwrap(),
            old.to_string_lossy()
        );
        assert_eq!(find(&home, &new).unwrap(), Some(taken.clone()));
        assert_eq!(resolve(&home, &new).unwrap(), taken);
        assert_eq!(list(&home).unwrap(), vec![taken], "re-pointed, not copied");
    }

    /// A take-over moved twice before the daemon rewrote its paths keeps
    /// the first path: the database still names that one.
    #[test]
    fn a_second_move_keeps_the_first_moved_from() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let a = checkout(tmp.path(), "a", Some("p-1"));
        resolve(&home, &a).unwrap();
        let b = move_checkout(&a, &tmp.path().join("b"));
        answer(&home, &b, &asked(&home, &b), Answer::Keep).unwrap();
        let c = move_checkout(&b, &tmp.path().join("c"));
        let taken = answer(&home, &c, &asked(&home, &c), Answer::Keep)
            .unwrap()
            .state;
        assert_eq!(
            std::fs::read_to_string(taken.dir.join(MOVED_FROM_FILE)).unwrap(),
            a.to_string_lossy()
        );
    }

    /// Starting fresh makes a new folder and leaves the old one where it
    /// was; the checkout is not asked again.
    #[test]
    fn a_moved_checkout_may_start_fresh() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let old = checkout(tmp.path(), "alpha", Some("p-1"));
        let before = resolve(&home, &old).unwrap();
        let new = move_checkout(&old, &tmp.path().join("beta"));
        let fresh = answer(&home, &new, &asked(&home, &new), Answer::Fresh)
            .unwrap()
            .state;
        assert_ne!(fresh.dir, before.dir);
        assert!(
            before.dir.join(RECORD_FILE).is_file(),
            "the old folder stays"
        );
        assert_eq!(resolve(&home, &new).unwrap(), fresh);
        assert_eq!(question(&home, &new).unwrap(), None);
    }

    /// A folder of the project whose checkout is still there is a second
    /// clone's: a new clone starts fresh without a question.
    #[test]
    fn a_second_clone_starts_fresh_without_asking() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let a = resolve(&home, &checkout(tmp.path(), "a", Some("p-1"))).unwrap();
        let b_dir = checkout(tmp.path(), "b", Some("p-1"));
        assert_eq!(question(&home, &b_dir).unwrap(), None);
        let b = resolve(&home, &b_dir).unwrap();
        assert_ne!(a.dir, b.dir);
    }

    /// Another project cloned at a path that was reused does not inherit
    /// the folder: it is asked.
    #[test]
    fn another_project_at_the_same_path_is_asked() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = checkout(tmp.path(), "alpha", Some("p-1"));
        let old = resolve(&home, &dir).unwrap();
        std::fs::write(
            dir.join(".oxplow/project.yaml"),
            format!("{PROJECT_ID_KEY}: p-2\n"),
        )
        .unwrap();

        let q = asked(&home, &dir);
        assert_eq!(q.kind, QuestionKind::OtherProject);
        assert_eq!(q.state, old.id);
        assert_eq!(q.recorded_project.as_deref(), Some("p-1"));
        assert!(q.text.contains("p-1"), "{}", q.text);
        assert_eq!(
            find(&home, &dir).unwrap().unwrap().project_id.as_deref(),
            Some("p-1"),
            "unchanged until answered"
        );

        let fresh = answer(&home, &dir, &q, Answer::Fresh).unwrap().state;
        assert_ne!(fresh.dir, old.dir);
        assert_eq!(fresh.project_id.as_deref(), Some("p-2"));
        assert_eq!(resolve(&home, &dir).unwrap(), fresh);
        assert!(
            old.dir.join(RECORD_FILE).is_file(),
            "the old folder is kept"
        );

        // Unlinked, it is found by a checkout of its own project later.
        let other = checkout(tmp.path(), "elsewhere", Some("p-1"));
        let later = asked(&home, &other);
        assert_eq!(
            (later.kind, later.state.as_str()),
            (QuestionKind::TakeOver, old.id.as_str())
        );
        let taken = answer(&home, &other, &later, Answer::Keep).unwrap().state;
        assert_eq!(taken.checkout, other);
        assert_eq!(
            resolve(&home, &dir).unwrap(),
            fresh,
            "the fresh folder is untouched"
        );
    }

    /// Keeping the folder makes its record follow the new project id.
    #[test]
    fn another_project_may_keep_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = checkout(tmp.path(), "alpha", Some("p-1"));
        let old = resolve(&home, &dir).unwrap();
        std::fs::write(
            dir.join(".oxplow/project.yaml"),
            format!("{PROJECT_ID_KEY}: p-2\n"),
        )
        .unwrap();
        let kept = answer(&home, &dir, &asked(&home, &dir), Answer::Keep)
            .unwrap()
            .state;
        assert_eq!(kept.dir, old.dir);
        assert_eq!(kept.project_id.as_deref(), Some("p-2"));
        assert_eq!(resolve(&home, &dir).unwrap(), kept);
    }

    /// A checkout that names no project id yet (its first boot writes one)
    /// is not another project.
    #[test]
    fn a_checkout_with_no_project_id_is_not_another_project() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = checkout(tmp.path(), "alpha", Some("p-1"));
        let old = resolve(&home, &dir).unwrap();
        std::fs::remove_file(dir.join(".oxplow/project.yaml")).unwrap();
        assert_eq!(question(&home, &dir).unwrap(), None);
        assert_eq!(resolve(&home, &dir).unwrap().dir, old.dir);
    }

    /// An answer to a question that no longer stands is not applied: the
    /// question that stands now is asked instead.
    #[test]
    fn an_answer_to_a_question_that_no_longer_stands_is_asked_again() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = checkout(tmp.path(), "alpha", Some("p-1"));
        resolve(&home, &dir).unwrap();
        std::fs::write(
            dir.join(".oxplow/project.yaml"),
            format!("{PROJECT_ID_KEY}: p-2\n"),
        )
        .unwrap();
        let mut stale = asked(&home, &dir);
        stale.state = "prj-00000000".into();
        match answer(&home, &dir, &stale, Answer::Keep) {
            Err(ResolveError::Ask(q)) => assert_eq!(q.kind, QuestionKind::OtherProject),
            other => panic!("expected the question again, got {other:?}"),
        }
    }

    /// A folder another oxplow holds open is not taken over under it.
    #[test]
    fn a_folder_in_use_is_not_taken_over() {
        use fs2::FileExt;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let old = checkout(tmp.path(), "alpha", Some("p-1"));
        let before = resolve(&home, &old).unwrap();
        let held = std::fs::File::create(before.dir.join("instance.lock")).unwrap();
        held.lock_exclusive().unwrap();
        let new = move_checkout(&old, &tmp.path().join("beta"));
        let err = answer(&home, &new, &asked(&home, &new), Answer::Keep).unwrap_err();
        assert!(err.to_string().contains("in use"), "{err}");
        assert!(before.dir.is_dir(), "left where it was");
    }

    /// After a person started fresh on a changed id, the folder let go of
    /// is still offered: the path naming its project again is asked to
    /// take it back, and taking it back keeps the fresh one, unlinked.
    #[test]
    fn a_fresh_start_strands_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = checkout(tmp.path(), "alpha", Some("p-1"));
        let old = resolve(&home, &dir).unwrap();
        std::fs::write(old.dir.join("local.sqlite"), "p-1's").unwrap();
        let name = |id: &str| {
            std::fs::write(
                dir.join(".oxplow/project.yaml"),
                format!("{PROJECT_ID_KEY}: {id}\n"),
            )
            .unwrap()
        };
        name("p-2");
        let fresh = answer(&home, &dir, &asked(&home, &dir), Answer::Fresh)
            .unwrap()
            .state;
        // A merge names the first id again.
        name("p-1");
        let q = asked(&home, &dir);
        assert_eq!(
            (q.kind, q.recorded_project.as_deref()),
            (QuestionKind::TakeOver, Some("p-1"))
        );
        let back = answer(&home, &dir, &q, Answer::Keep).unwrap().state;
        assert_eq!(
            std::fs::read_to_string(back.dir.join("local.sqlite")).unwrap(),
            "p-1's"
        );
        assert_eq!(resolve(&home, &dir).unwrap(), back);
        assert_eq!(list(&home).unwrap(), vec![back], "one folder a checkout");
        assert!(
            fresh.dir.join(RECORD_FILE).is_file(),
            "the fresh one is kept"
        );
        // And p-2's folder is offered in turn.
        name("p-2");
        assert_eq!(asked(&home, &dir).recorded_project.as_deref(), Some("p-2"));
    }

    /// A git worktree linked to `main` at `name`, as git writes it.
    fn linked_worktree(root: &Path, main: &Path, name: &str) -> PathBuf {
        let wt = root.join(name);
        let admin = main.join(".git/worktrees").join(name);
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::create_dir_all(wt.join(".oxplow")).unwrap();
        std::fs::write(admin.join("commondir"), "../..\n").unwrap();
        std::fs::write(
            admin.join("gitdir"),
            format!("{}\n", wt.join(".git").display()),
        )
        .unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        wt.canonicalize().unwrap()
    }

    /// A linked worktree has no state of its own: it resolves to its main
    /// worktree's folder, and a deleted worktree leaves no folder behind
    /// to ask a later one about.
    #[test]
    fn a_worktree_shares_its_main_worktrees_state() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let main = checkout(tmp.path(), "main", Some("p-1"));
        std::fs::create_dir_all(main.join(".git")).unwrap();
        let state = resolve(&home, &main).unwrap();
        let wt = linked_worktree(tmp.path(), &main, "wt");
        assert_eq!(resolve(&home, &wt).unwrap(), state);
        assert_eq!(find(&home, &wt).unwrap(), Some(state.clone()));
        std::fs::remove_dir_all(&wt).unwrap();
        let again = linked_worktree(tmp.path(), &main, "wt2");
        assert_eq!(question(&home, &again).unwrap(), None);
        assert_eq!(resolve(&home, &again).unwrap(), state);
        assert_eq!(list(&home).unwrap(), vec![state]);
    }

    /// A project in a subfolder of the repository: the worktree's subfolder
    /// is the main worktree's.
    #[test]
    fn a_worktrees_subfolder_project_is_the_main_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let main_root = tmp.path().join("main");
        std::fs::create_dir_all(main_root.join(".git")).unwrap();
        let main = checkout(&main_root, "sub", Some("p-1"));
        let state = resolve(&home, &main).unwrap();
        let wt = linked_worktree(tmp.path(), &main_root.canonicalize().unwrap(), "wt");
        let wt_sub = checkout(&wt, "sub", Some("p-1"));
        assert_eq!(resolve(&home, &wt_sub).unwrap(), state);
    }

    /// A submodule's `.git` is a file too, with no `commondir`: it is a
    /// checkout of its own.
    #[test]
    fn a_submodule_is_its_own_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let sub = checkout(tmp.path(), "sub", Some("p-1"));
        let modules = tmp.path().join("super/.git/modules/sub");
        std::fs::create_dir_all(&modules).unwrap();
        std::fs::write(sub.join(".git"), format!("gitdir: {}\n", modules.display())).unwrap();
        assert_eq!(resolve(&home, &sub).unwrap().checkout, sub);
    }

    /// An answer to a question that no longer stands applies nothing, and
    /// says so.
    #[test]
    fn an_answer_says_whether_it_was_applied() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let old = checkout(tmp.path(), "alpha", Some("p-1"));
        resolve(&home, &old).unwrap();
        let new = move_checkout(&old, &tmp.path().join("beta"));
        let q = asked(&home, &new);
        std::fs::remove_file(new.join(".oxplow/project.yaml")).unwrap();
        let answered = answer(&home, &new, &q, Answer::Keep).unwrap();
        assert!(!answered.applied);
        assert_eq!(list(&home).unwrap().len(), 2, "made fresh, nothing taken");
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
