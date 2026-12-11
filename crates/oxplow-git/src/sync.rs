//! Git sync operations: fetch / pull / push / merge / rebase / commit / add.
//!
//! These shell out to `git` rather than going through `git2`, because:
//!
//! - `git2` doesn't drive remote auth credential helpers, so the user's
//!   configured `credential.helper` (Keychain on macOS, libsecret on
//!   Linux, manager-core on Windows) wouldn't be honored. The CLI does
//!   the right thing automatically.
//! - These ops are user-initiated and best-effort; capturing stdout +
//!   stderr in a typed result is enough for the UI.

use std::path::Path;

use crate::cli::Bounded;
use serde::{Deserialize, Serialize};
use specta::Type;

/// Result of a git sync operation.
///
/// `success` is true iff the underlying `git` exited 0. `stdout` /
/// `stderr` are captured verbatim; the UI surfaces them in a toast or
/// the operation log.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct GitOpResult {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
    pub status: Option<i32>,
    /// Number of files the smart-merge pass auto-resolved after git left
    /// them conflicted (0 for non-merge ops). Lets the UI report
    /// "N conflicts auto-resolved".
    #[serde(default)]
    pub auto_resolved: u32,
}

/// A refused op: nothing ran, `why` says so.
fn refused(why: &str) -> GitOpResult {
    GitOpResult {
        success: false,
        stdout: String::new(),
        stderr: why.to_string(),
        status: None,
        auto_resolved: 0,
    }
}

fn run(args: &[&str], cwd: &Path) -> std::io::Result<GitOpResult> {
    let output = crate::cli::git()
        .args(args)
        .current_dir(cwd)
        .bounded_output()?;
    Ok(GitOpResult {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        status: output.status.code(),
        auto_resolved: 0,
    })
}

pub fn fetch(repo: &Path, remote: Option<&str>) -> std::io::Result<GitOpResult> {
    let r = remote.unwrap_or("origin");
    run(&["fetch", r], repo)
}

pub fn pull(repo: &Path) -> std::io::Result<GitOpResult> {
    run(&["pull", "--ff-only"], repo)
}

pub fn pull_remote_into_current(
    repo: &Path,
    remote: &str,
    branch: &str,
) -> std::io::Result<GitOpResult> {
    // With no preference set, git refuses to pull a branch that went its own
    // way until it is told how: merge, as this app's other merges do.
    let mut args = vec!["pull", "--no-edit"];
    if !says_how_to_pull(repo) {
        args.push("--no-rebase");
    }
    args.extend([remote, branch]);
    run(&args, repo)
}

/// Whether the person's git config says what a pull does with a branch that
/// went its own way.
fn says_how_to_pull(repo: &Path) -> bool {
    let Ok(config) = git2::Repository::open(repo).and_then(|r| r.config()) else {
        return false;
    };
    let here = crate::detect_current_branch(repo).map(|b| format!("branch.{b}.rebase"));
    let set = |key: &str| config.get_entry(key).is_ok();
    set("pull.rebase") || set("pull.ff") || here.is_some_and(|key| set(&key))
}

/// Push the current branch to `remote` under its own name and make that its
/// upstream: what a branch with no upstream needs before a plain push works.
pub fn publish(repo: &Path, remote: Option<&str>) -> std::io::Result<GitOpResult> {
    let r = remote.unwrap_or("origin");
    run(&["push", "--set-upstream", r, "HEAD"], repo)
}

pub fn push(repo: &Path) -> std::io::Result<GitOpResult> {
    run(&["push"], repo)
}

pub fn push_current_to(repo: &Path, remote: &str, branch: &str) -> std::io::Result<GitOpResult> {
    run(&["push", remote, &format!("HEAD:{branch}")], repo)
}

pub fn merge(repo: &Path, source: &str) -> std::io::Result<GitOpResult> {
    run(&["merge", "--no-edit", source], repo)
}

pub fn rebase(repo: &Path, onto: &str) -> std::io::Result<GitOpResult> {
    run(&["rebase", onto], repo)
}

pub fn cherry_pick(repo: &Path, commit: &str) -> std::io::Result<GitOpResult> {
    run(&["cherry-pick", commit], repo)
}

pub fn revert(repo: &Path, commit: &str) -> std::io::Result<GitOpResult> {
    run(&["revert", "--no-edit", commit], repo)
}

/// Stage the workspace's changes — untracked files too when
/// `include_untracked` — and commit them.
pub fn commit(repo: &Path, message: &str, include_untracked: bool) -> std::io::Result<GitOpResult> {
    // Staging a conflicted path marks it resolved, markers and all.
    let unmerged = run(&["diff", "--name-only", "--diff-filter=U"], repo)?;
    if !unmerged.success {
        return Ok(unmerged);
    }
    if !unmerged.stdout.trim().is_empty() {
        return Ok(refused(&format!(
            "these files still have conflicts; resolve them first: {}",
            unmerged
                .stdout
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    // Git would refuse an empty message after the staging; refuse it before.
    if message.trim().is_empty() {
        return Ok(refused("a commit needs a message"));
    }
    // The index before: put back if the commit doesn't happen, so what the
    // person staged and what they didn't stay apart.
    let before = IndexCopy::take(repo)?;
    let staged = run(&["add", if include_untracked { "-A" } else { "-u" }], repo)?;
    if !staged.success {
        before.put_back();
        return Ok(staged);
    }
    let committed = run(&["commit", "-m", message], repo)?;
    if !committed.success {
        before.put_back();
    }
    Ok(committed)
}

/// The repository's index as it was: the file itself, since a tree of it
/// loses its flags (`skip-worktree`, which keeps a private edit out of every
/// commit, `assume-unchanged`, intent to add).
struct IndexCopy {
    path: std::path::PathBuf,
    /// Its bytes and when it was written; none when there was no index yet.
    held: Option<(Vec<u8>, std::time::SystemTime)>,
}

impl IndexCopy {
    fn take(repo: &Path) -> std::io::Result<Self> {
        // Git says where it is: a linked worktree has its own.
        let said = run(&["rev-parse", "--git-path", "index"], repo)?;
        if !said.success {
            return Err(std::io::Error::other(said.stderr));
        }
        let path = repo.join(said.stdout.trim_end_matches(['\n', '\r']));
        let held = match std::fs::read(&path) {
            Ok(bytes) => Some((bytes, std::fs::metadata(&path)?.modified()?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok(Self { path, held })
    }

    /// Best effort: the commit's own failure is what the caller is told.
    fn put_back(&self) {
        if let Err(error) = self.try_put_back() {
            tracing::warn!(%error, "couldn't put the index back after a refused commit");
        }
    }

    fn try_put_back(&self) -> std::io::Result<()> {
        // As git replaces it: under its lock, whole, or not at all.
        let lock = self.path.with_extension("lock");
        let mut file = std::fs::File::create_new(&lock)?;
        let done = match &self.held {
            // With its own time: git trusts an entry by comparing the two.
            Some((bytes, modified)) => std::io::Write::write_all(&mut file, bytes)
                .and_then(|()| file.set_modified(*modified))
                .and_then(|()| std::fs::rename(&lock, &self.path)),
            None => match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
        };
        // Renamed away when an index went back: a lock there now is another's.
        if done.is_err() || self.held.is_none() {
            let _ = std::fs::remove_file(&lock);
        }
        done
    }
}

/// Take back the commit `sha` that `parent` precedes: a soft reset, so
/// the head moves to `parent` and the commit's changes stay staged
/// (index and working tree untouched). Refused, with nothing changed,
/// when the head is no longer `sha`, `parent` isn't its parent, a remote
/// branch holds the commit (it was pushed), or the repository is
/// mid-merge, rebase, cherry-pick or revert, or the working tree has
/// changes (they would be staged with the commit's).
pub fn uncommit(repo: &Path, sha: &str, parent: &str) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    if let Some(op) = crate::conflict::get_repo_conflict_state(repo).operation {
        return Err(format!("a {op:?} is in progress; finish or abort it first").to_lowercase());
    }
    let head = run(&["rev-parse", "--verify", "HEAD^{commit}"], repo).map_err(io)?;
    if !head.success || head.stdout.trim() != sha {
        return Err("the head is no longer that commit (something was committed after it, or the branch moved)".into());
    }
    // A merge commit's reset would keep only its first parent: the merge
    // would be gone, though its changes stayed.
    let second = run(
        &["rev-parse", "--verify", "--quiet", &format!("{sha}^2")],
        repo,
    )
    .map_err(io)?;
    if second.success {
        return Err("the commit is a merge; revert it instead".into());
    }
    let actual = run(&["rev-parse", "--verify", &format!("{sha}^")], repo).map_err(io)?;
    if !actual.success || actual.stdout.trim() != parent {
        return Err("the commit's parent is not the one expected".into());
    }
    let remote = run(&["branch", "-r", "--contains", sha], repo).map_err(io)?;
    if !remote.success {
        return Err(remote.stderr.trim().to_string());
    }
    if !remote.stdout.trim().is_empty() {
        return Err("the commit was pushed (a remote branch holds it); revert it instead".into());
    }
    // The commit's changes come back staged; any other change in the tree
    // would be staged with them and could not be told apart.
    let status = run(&["status", "--porcelain"], repo).map_err(io)?;
    if !status.success {
        return Err(status.stderr.trim().to_string());
    }
    if !status.stdout.trim().is_empty() {
        return Err("the working tree has changes since; commit or discard them first".into());
    }
    let reset = run(&["reset", "--soft", parent], repo).map_err(io)?;
    if reset.success {
        Ok(())
    } else {
        Err(reset.stderr.trim().to_string())
    }
}

/// Switch the workspace to branch `name`, creating it at the current
/// head when `create`.
/// `switch`, never `checkout`: `checkout <path>` restores that file over
/// its edits, and a tag or commit would leave HEAD detached.
pub fn checkout_branch(repo: &Path, name: &str, create: bool) -> std::io::Result<GitOpResult> {
    if name.starts_with('-') {
        return Ok(refused(&format!("`{name}` is not a branch name")));
    }
    if create {
        run(&["switch", "-c", name], repo)
    } else {
        run(&["switch", name], repo)
    }
}

/// Settle a conflicted path by taking one side whole and staging it: the
/// file that side has, or its removal when that side deleted it.
/// Refused, with nothing changed, for a path that is not one of the
/// unmerged paths: a file with no conflict, a folder or `.` would lose
/// its unstaged edits to the checkout.
pub fn take_conflict_side(repo: &Path, path: &str, ours: bool) -> std::io::Result<GitOpResult> {
    let unmerged = run(&["diff", "--name-only", "--diff-filter=U", "-z"], repo)?;
    if !unmerged.success {
        return Ok(unmerged);
    }
    if !unmerged.stdout.split('\0').any(|p| p == path) {
        return Ok(refused(&format!("`{path}` has no conflict to settle")));
    }
    // A side with no entry of the file deleted it.
    let entries = run(&["ls-files", "-u", "-z", "--", path], repo)?;
    if !entries.success {
        return Ok(entries);
    }
    // `<mode> <id> <stage>\t<path>`
    let stage = if ours { " 2\t" } else { " 3\t" };
    if !entries.stdout.split('\0').any(|e| e.contains(stage)) {
        return run(&["rm", "-q", "--", path], repo);
    }
    let side = if ours { "--ours" } else { "--theirs" };
    let taken = run(&["checkout", side, "--", path], repo)?;
    if !taken.success {
        return Ok(taken);
    }
    run(&["add", "--", path], repo)
}

pub fn add_path(repo: &Path, path: &str) -> std::io::Result<GitOpResult> {
    run(&["add", "--", path], repo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as Cmd;
    use tempfile::tempdir;

    fn init_repo(dir: &Path) {
        Cmd::new("git")
            .args(["init", "-q", "--initial-branch=main"])
            .current_dir(dir)
            .output()
            .unwrap();
        Cmd::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(dir)
            .output()
            .unwrap();
        Cmd::new("git")
            .args(["config", "user.name", "test"])
            .current_dir(dir)
            .output()
            .unwrap();
    }

    #[test]
    fn add_then_commit_creates_commit() {
        let dir = tempdir().unwrap();
        init_repo(dir.path());
        std::fs::write(dir.path().join("a.txt"), "hello").unwrap();
        let r = commit(dir.path(), "initial", true).unwrap();
        assert!(r.success, "stderr: {}", r.stderr);
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Cmd::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// A commit that a hook refuses leaves the index as it was: what was
    /// staged, and the flags that keep a private edit out of every commit.
    #[cfg(unix)]
    #[test]
    fn a_refused_commit_leaves_the_index_as_it_was() {
        let dir = tempdir().unwrap();
        let d = dir.path();
        init_repo(d);
        std::fs::write(d.join("cfg"), "public").unwrap();
        std::fs::write(d.join("a.txt"), "one").unwrap();
        assert!(commit(d, "first", true).unwrap().success);
        git(d, &["update-index", "--skip-worktree", "cfg"]);
        std::fs::write(d.join("cfg"), "secret").unwrap();
        std::fs::write(d.join("staged.txt"), "s").unwrap();
        git(d, &["add", "staged.txt"]);
        std::fs::write(d.join("later.txt"), "l").unwrap();
        git(d, &["add", "--intent-to-add", "later.txt"]);
        std::fs::write(d.join("a.txt"), "two").unwrap();
        let hook = refuse_commits(d);
        let said = || {
            (
                git(d, &["ls-files", "-v"]),
                git(d, &["status", "--porcelain"]),
            )
        };
        let before = said();
        assert!(before.0.contains("S cfg"), "{before:?}");

        assert!(!commit(d, "refused", true).unwrap().success);
        assert_eq!(said(), before);

        std::fs::remove_file(&hook).unwrap();
        assert!(commit(d, "taken", true).unwrap().success);
        assert_eq!(git(d, &["show", "HEAD:cfg"]), "public");
    }

    /// A hook that refuses every commit of `d`; the file to remove to stop.
    #[cfg(unix)]
    fn refuse_commits(d: &Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let hook = d.join(".git/hooks/pre-commit");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        hook
    }

    /// The first commit refused: there was no index, so there is none.
    #[cfg(unix)]
    #[test]
    fn a_refused_first_commit_leaves_nothing_staged() {
        let dir = tempdir().unwrap();
        let d = dir.path();
        init_repo(d);
        std::fs::write(d.join("a.txt"), "one").unwrap();
        refuse_commits(d);
        assert!(!commit(d, "refused", true).unwrap().success);
        assert_eq!(git(d, &["status", "--porcelain"]), "?? a.txt\n");
    }

    /// Pulling a branch that went its own way merges it when the person
    /// set no preference, and follows the preference when they did.
    #[test]
    fn pulling_a_diverged_branch_merges_unless_git_is_told_otherwise() {
        for (key, value, parents) in [("", "", 2), ("pull.rebase", "true", 1)] {
            let dir = tempdir().unwrap();
            let (theirs, ours) = (dir.path().join("theirs"), dir.path().join("ours"));
            std::fs::create_dir(&theirs).unwrap();
            init_repo(&theirs);
            std::fs::write(theirs.join("a.txt"), "one").unwrap();
            assert!(commit(&theirs, "first", true).unwrap().success);
            git(dir.path(), &["clone", "-q", "theirs", "ours"]);
            git(&ours, &["config", "user.email", "t@example.com"]);
            git(&ours, &["config", "user.name", "t"]);
            if !key.is_empty() {
                git(&ours, &["config", key, value]);
            }
            std::fs::write(theirs.join("b.txt"), "b").unwrap();
            assert!(commit(&theirs, "theirs", true).unwrap().success);
            std::fs::write(ours.join("c.txt"), "c").unwrap();
            assert!(commit(&ours, "ours", true).unwrap().success);
            let r = pull_remote_into_current(&ours, "origin", "main").unwrap();
            assert!(r.success, "{key}: {}", r.stderr);
            assert!(ours.join("b.txt").exists() && ours.join("c.txt").exists());
            let said = git(&ours, &["log", "-1", "--format=%P"]);
            assert_eq!(said.split_whitespace().count(), parents, "{key}");
        }
    }

    /// A name that is a path is no branch: switching to it fails and the
    /// file keeps its edit (`git checkout <path>` restored it silently).
    #[test]
    fn checking_out_a_path_changes_nothing() {
        let dir = tempdir().unwrap();
        init_repo(dir.path());
        std::fs::write(dir.path().join("a.txt"), "one").unwrap();
        assert!(commit(dir.path(), "initial", true).unwrap().success);
        std::fs::write(dir.path().join("a.txt"), "edited").unwrap();
        for name in ["a.txt", "."] {
            let r = checkout_branch(dir.path(), name, false).unwrap();
            assert!(!r.success, "{name}");
            assert_eq!(
                std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
                "edited"
            );
        }
    }

    /// A merge with conflicts in progress is not committed (the markers
    /// would be), and a merge commit is not uncommitted (its second parent
    /// would be lost).
    #[test]
    fn a_conflicted_merge_is_not_committed_and_a_merge_is_not_uncommitted() {
        let dir = tempdir().unwrap();
        let d = dir.path();
        init_repo(d);
        std::fs::write(d.join("a.txt"), "base\n").unwrap();
        assert!(commit(d, "base", true).unwrap().success);
        git(d, &["switch", "-q", "-c", "side"]);
        std::fs::write(d.join("a.txt"), "side\n").unwrap();
        assert!(commit(d, "side", true).unwrap().success);
        git(d, &["switch", "-q", "main"]);
        std::fs::write(d.join("a.txt"), "main\n").unwrap();
        assert!(commit(d, "main", true).unwrap().success);
        git(d, &["merge", "-q", "side"]);
        let r = commit(d, "merged", true).unwrap();
        assert!(!r.success, "committed the conflict");
        assert!(git(d, &["log", "-1", "--format=%s"]).trim() == "main");

        std::fs::write(d.join("a.txt"), "resolved\n").unwrap();
        git(d, &["add", "a.txt"]);
        git(d, &["commit", "-q", "--no-edit"]);
        let head = git(d, &["rev-parse", "HEAD"]).trim().to_string();
        let parent = git(d, &["rev-parse", "HEAD^"]).trim().to_string();
        assert!(uncommit(d, &head, &parent).is_err(), "uncommitted a merge");
        assert_eq!(git(d, &["rev-parse", "HEAD"]).trim(), head);
    }

    #[test]
    fn fetch_with_no_remote_fails_gracefully() {
        let dir = tempdir().unwrap();
        init_repo(dir.path());
        let r = fetch(dir.path(), None).unwrap();
        // No `origin` configured → non-zero exit; stderr explains.
        assert!(!r.success);
    }
}
