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
    run(&["pull", remote, branch], repo)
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
    // What was staged before: put back if the commit doesn't happen, so
    // what the person staged and what they didn't stay apart.
    let before = run(&["write-tree"], repo)?;
    if !before.success {
        return Ok(before);
    }
    let staged = run(&["add", if include_untracked { "-A" } else { "-u" }], repo)?;
    if !staged.success {
        restore_index(repo, before.stdout.trim());
        return Ok(staged);
    }
    let committed = run(&["commit", "-m", message], repo)?;
    if !committed.success {
        restore_index(repo, before.stdout.trim());
    }
    Ok(committed)
}

/// Make the index `tree` again (the working tree is untouched). Best
/// effort: the commit's own failure is what the caller is told.
fn restore_index(repo: &Path, tree: &str) {
    if let Ok(r) = run(&["read-tree", tree], repo) {
        if !r.success {
            tracing::warn!(stderr = %r.stderr, "couldn't put the index back after a refused commit");
        }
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

/// Settle a conflicted path by taking one side whole and staging it.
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
