//! Branch lifecycle operations: rename, delete, ahead/behind,
//! commits-ahead-of, default branch detection, refs grouping.
//!
//! Aggregates the assorted branch operations from
//! `src/git/git.ts` that didn't fit into the basic `branch` module.

use std::path::Path;

use thiserror::Error;

use crate::cli::Bounded;
use crate::log::GitLogCommit;

#[derive(Debug, Error)]
pub enum BranchOpError {
    #[error("git2: {0}")]
    Git2(#[from] git2::Error),
    #[error("not a repository")]
    NotARepo,
    #[error("branch not found: {0}")]
    NotFound(String),
    #[error("branch `{0}` is not fully merged: its commits would be lost (delete it with force)")]
    NotFullyMerged(String),
}

/// Rename a local branch.
pub fn rename_branch(repo_path: &Path, from: &str, to: &str) -> Result<(), BranchOpError> {
    let repo = git2::Repository::open(repo_path)?;
    let mut branch = repo
        .find_branch(from, git2::BranchType::Local)
        .map_err(|_| BranchOpError::NotFound(from.into()))?;
    branch.rename(to, false)?;
    Ok(())
}

/// Delete a local branch. Like `git branch -d`, a branch whose head
/// isn't reachable from HEAD or from its upstream is refused as
/// [`BranchOpError::NotFullyMerged`] (its commits would be lost);
/// `force = true` is `git branch -D`. libgit2's `Branch::delete` never
/// refuses, so the check is ours.
pub fn delete_branch(repo_path: &Path, branch: &str, force: bool) -> Result<(), BranchOpError> {
    let repo = git2::Repository::open(repo_path)?;
    let mut b = repo
        .find_branch(branch, git2::BranchType::Local)
        .map_err(|_| BranchOpError::NotFound(branch.into()))?;
    if !force {
        if let Some(tip) = b.get().target() {
            let upstream = b.upstream().ok().and_then(|u| u.get().target());
            let head = repo.head().ok().and_then(|h| h.target());
            let contains = |base: Option<git2::Oid>| {
                base.is_some_and(|base| {
                    base == tip || repo.graph_descendant_of(base, tip).unwrap_or(false)
                })
            };
            if !contains(head) && !contains(upstream) {
                return Err(BranchOpError::NotFullyMerged(branch.into()));
            }
        }
    }
    b.delete()?;
    Ok(())
}

/// Best-effort default-branch detection.
///
/// Order:
///   1. `init.defaultBranch` config (if present)
///   2. `origin/HEAD` symbolic ref
///   3. `main` if it exists, else `master`
///   4. None when nothing matches
pub fn detect_default_branch(repo_path: &Path) -> Option<String> {
    let repo = git2::Repository::open(repo_path).ok()?;
    if let Ok(config) = repo.config() {
        if let Ok(val) = config.get_string("init.defaultBranch") {
            if !val.trim().is_empty() {
                return Some(val);
            }
        }
    }
    if let Ok(reference) = repo.find_reference("refs/remotes/origin/HEAD") {
        if let Ok(Some(target)) = reference.symbolic_target() {
            if let Some(name) = target.strip_prefix("refs/remotes/origin/") {
                return Some(name.to_string());
            }
        }
    }
    for candidate in &["main", "master"] {
        if repo.find_branch(candidate, git2::BranchType::Local).is_ok() {
            return Some((*candidate).to_string());
        }
    }
    None
}

/// First N commits `head` has that aren't on `base`. Equivalent to
/// `git log base..head -n LIMIT`.
pub fn get_commits_ahead_of(
    repo_path: &Path,
    base: &str,
    head: &str,
    limit: usize,
) -> Vec<GitLogCommit> {
    let Ok(repo) = git2::Repository::open(repo_path) else {
        return vec![];
    };
    let Ok(mut walk) = repo.revwalk() else {
        return vec![];
    };
    let _ = walk.set_sorting(git2::Sort::TIME | git2::Sort::TOPOLOGICAL);
    let resolve = |name: &str| repo.revparse_single(name).ok().map(|o| o.id());
    let Some(head_oid) = resolve(head) else {
        return vec![];
    };
    let Some(base_oid) = resolve(base) else {
        return vec![];
    };
    if walk.push(head_oid).is_err() {
        return vec![];
    }
    if walk.hide(base_oid).is_err() {
        return vec![];
    }

    let mut out = Vec::with_capacity(limit);
    for oid in walk.flatten().take(limit) {
        let Ok(commit) = repo.find_commit(oid) else {
            continue;
        };
        let author = commit.author();
        out.push(GitLogCommit {
            sha: oid.to_string(),
            short_sha: oid.to_string()[..7].to_string(),
            author: author.name().unwrap_or("").to_string(),
            email: author.email().unwrap_or("").to_string(),
            timestamp_secs: commit.time().seconds(),
            subject: commit.summary().ok().flatten().unwrap_or("").to_string(),
            parents: commit.parent_ids().map(|p| p.to_string()).collect(),
        });
    }
    out
}

/// Append a line to `.gitignore`, creating it if needed. Idempotent —
/// duplicate entries are skipped. The file is bytes (a comment in another
/// encoding is still a comment): only a missing file is empty, and one that
/// can't be read is an error, never replaced.
pub fn append_to_gitignore(repo_path: &Path, entry: &str) -> std::io::Result<()> {
    let path = repo_path.join(".gitignore");
    let existing = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let trimmed = entry.trim().as_bytes();
    if existing
        .split(|b| *b == b'\n')
        .any(|line| line.trim_ascii() == trimmed)
    {
        return Ok(());
    }
    let mut next = existing;
    if !next.is_empty() && !next.ends_with(b"\n") {
        next.push(b'\n');
    }
    next.extend_from_slice(trimmed);
    next.push(b'\n');
    std::fs::write(path, next)
}

/// Take a path back to its HEAD state, its index entry included: a file
/// HEAD has gets HEAD's content, one only git's index or the disk has
/// (added, untracked) goes. The path is a name, never a pattern; what
/// git ignores, git's own folder, and what lies past a symlink stay.
pub fn restore_path(repo_path: &Path, path: &str) -> std::io::Result<()> {
    let parts: Vec<_> = Path::new(path).components().collect();
    let inside = !parts.is_empty()
        && parts.iter().all(|c| match c {
            std::path::Component::Normal(name) => !name.eq_ignore_ascii_case(".git"),
            _ => false,
        });
    if !inside {
        return Err(std::io::Error::other(format!(
            "`{path}` is not a path in the repository"
        )));
    }
    let git = |args: &[&str]| -> std::io::Result<std::process::Output> {
        crate::cli::git()
            .arg("--literal-pathspecs")
            .arg("-C")
            .arg(repo_path)
            .args(args)
            .bounded_output()
    };
    let tracked = git(&["cat-file", "-e", &format!("HEAD:{path}")])?
        .status
        .success()
        || git(&["ls-files", "--error-unmatch", "--", path])?
            .status
            .success();
    if !tracked {
        // Only the files git lists as untracked changes: never an ignored
        // one, never one reached through a symlink.
        let out = git(&[
            "ls-files",
            "-z",
            "--others",
            "--exclude-standard",
            "--",
            path,
        ])?;
        if !out.status.success() {
            return Err(std::io::Error::other(
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ));
        }
        let untracked: Vec<&[u8]> = out
            .stdout
            .split(|&b| b == 0)
            .filter(|f| !f.is_empty())
            .collect();
        if untracked.is_empty() {
            return match std::fs::symlink_metadata(repo_path.join(path)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                _ => Err(std::io::Error::other(format!(
                    "`{path}` is not a change git sees: left as is"
                ))),
            };
        }
        // Another repository inside (listed as a folder): its work isn't
        // this repository's to discard, so nothing here is touched.
        if let Some(nested) = untracked.iter().find(|f| f.ends_with(b"/")) {
            return Err(std::io::Error::other(format!(
                "`{}` is another git repository: `{path}` left as is",
                String::from_utf8_lossy(nested).trim_end_matches('/')
            )));
        }
        for file in untracked {
            let file = String::from_utf8_lossy(file);
            match std::fs::remove_file(repo_path.join(file.as_ref())) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        // A folder the files emptied goes too; one still holding ignored
        // files stays.
        remove_empty_dirs(&repo_path.join(path));
        return Ok(());
    }
    let out = git(&[
        "restore",
        "--source=HEAD",
        "--staged",
        "--worktree",
        "--",
        path,
    ])?;
    if !out.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    Ok(())
}

/// Remove `dir` and the folders under it that hold nothing.
fn remove_empty_dirs(dir: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.filter_map(Result::ok) {
            remove_empty_dirs(&entry.path());
        }
    }
    let _ = std::fs::remove_dir(dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn init_repo() -> tempfile::TempDir {
        let dir = tempdir().unwrap();
        // Pin the initial branch to "main" via init options so the
        // tests don't depend on the system-wide init.defaultBranch
        // (CI runners often default to "master").
        let mut opts = git2::RepositoryInitOptions::new();
        opts.initial_head("main");
        let repo = git2::Repository::init_opts(dir.path(), &opts).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "test").unwrap();
        config.set_str("user.email", "t@example.com").unwrap();
        config.set_str("init.defaultBranch", "main").unwrap();
        let sig = repo.signature().unwrap();
        std::fs::write(dir.path().join("a"), "x").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(std::path::Path::new("a")).unwrap();
        let tree_id = idx.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
        dir
    }

    /// Discarding a path takes it back to HEAD whether its change is
    /// staged or not, and removes a file HEAD doesn't have.
    #[test]
    fn restoring_a_path_takes_it_back_to_head() {
        let dir = init_repo();
        let d = dir.path();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(d)
                .output()
                .unwrap()
        };
        std::fs::write(d.join("a"), "staged edit").unwrap();
        git(&["add", "a"]);
        std::fs::write(d.join("new"), "added").unwrap();
        git(&["add", "new"]);
        std::fs::write(d.join("-u"), "untracked").unwrap();
        for path in ["a", "new", "-u"] {
            restore_path(d, path).unwrap();
        }
        assert_eq!(std::fs::read_to_string(d.join("a")).unwrap(), "x");
        assert!(!d.join("new").exists());
        assert!(!d.join("-u").exists());
        let status = git(&["status", "--porcelain"]);
        assert!(
            status.stdout.is_empty(),
            "{}",
            String::from_utf8_lossy(&status.stdout)
        );
        assert!(restore_path(d, "../outside").is_err());
        assert!(restore_path(d, "/etc/hosts").is_err());
    }

    /// Discard deletes only what git lists as an untracked change, and
    /// reads the path as a name, not a pattern.
    #[test]
    fn discarding_deletes_only_untracked_changes_and_reads_no_patterns() {
        let dir = init_repo();
        let d = dir.path();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(d)
                .output()
                .unwrap()
        };
        std::fs::write(d.join(".gitignore"), ".env\n").unwrap();
        std::fs::write(d.join("ab.txt"), "1").unwrap();
        git(&["add", ".gitignore", "ab.txt"]);
        git(&["commit", "-qm", "more"]);
        std::fs::write(d.join(".env"), "secret").unwrap();
        std::fs::write(d.join("ab.txt"), "edited").unwrap();
        let outside = tempdir().unwrap();
        std::fs::write(outside.path().join("notes.md"), "mine").unwrap();
        std::os::unix::fs::symlink(outside.path(), d.join("docs")).unwrap();
        git(&["add", "docs"]);
        git(&["commit", "-qm", "link"]);

        for path in ["", ".git", ".git/config", ".env", "docs/notes.md"] {
            let _ = restore_path(d, path);
        }
        assert!(d.join(".git/config").exists(), "the repository stays");
        assert_eq!(std::fs::read_to_string(d.join(".env")).unwrap(), "secret");
        assert!(
            outside.path().join("notes.md").exists(),
            "nothing outside goes"
        );
        assert!(d.join("a").exists());

        restore_path(d, "a?.txt").unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join("ab.txt")).unwrap(),
            "edited",
            "a pattern matches no other file"
        );
    }

    /// An untracked folder holding another repository is left whole, with
    /// nothing in it deleted: that repository may hold work.
    #[test]
    fn discarding_a_folder_with_a_repository_in_it_deletes_nothing() {
        let dir = init_repo();
        let d = dir.path();
        std::fs::create_dir_all(d.join("vendor/lib")).unwrap();
        std::fs::write(d.join("vendor/a.txt"), "a").unwrap();
        std::fs::write(d.join("vendor/z.txt"), "z").unwrap();
        git2::Repository::init(d.join("vendor/lib")).unwrap();
        std::fs::write(d.join("vendor/lib/work.txt"), "mine").unwrap();
        assert!(restore_path(d, "vendor").is_err());
        assert!(d.join("vendor/a.txt").exists() && d.join("vendor/z.txt").exists());
        assert!(d.join("vendor/lib/work.txt").exists());
    }

    #[test]
    fn rename_renames() {
        let dir = init_repo();
        let repo = git2::Repository::open(dir.path()).unwrap();
        rename_branch(dir.path(), "main", "trunk").unwrap();
        assert!(repo.find_branch("trunk", git2::BranchType::Local).is_ok());
        assert!(repo.find_branch("main", git2::BranchType::Local).is_err());
    }

    #[test]
    fn delete_removes_branch() {
        let dir = init_repo();
        let repo = git2::Repository::open(dir.path()).unwrap();
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        repo.branch("feature", &head, false).unwrap();
        delete_branch(dir.path(), "feature", false).unwrap();
        assert!(repo
            .find_branch("feature", git2::BranchType::Local)
            .is_err());
    }

    #[test]
    fn an_unmerged_branch_needs_force() {
        let dir = init_repo();
        let repo = git2::Repository::open(dir.path()).unwrap();
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        repo.branch("feature", &head, false).unwrap();
        // A commit only `feature` has.
        let tree = head.tree().unwrap();
        let sig = repo.signature().unwrap();
        repo.commit(
            Some("refs/heads/feature"),
            &sig,
            &sig,
            "only on feature",
            &tree,
            &[&head],
        )
        .unwrap();
        let err = delete_branch(dir.path(), "feature", false).unwrap_err();
        assert!(matches!(err, BranchOpError::NotFullyMerged(_)), "{err:?}");
        assert!(err.to_string().contains("not fully merged"), "{err}");
        assert!(repo.find_branch("feature", git2::BranchType::Local).is_ok());
        delete_branch(dir.path(), "feature", true).unwrap();
        assert!(repo
            .find_branch("feature", git2::BranchType::Local)
            .is_err());
    }

    #[test]
    fn detect_default_uses_init_default_branch() {
        let dir = init_repo();
        // We set init.defaultBranch=main in the fixture; HEAD's branch
        // should be main.
        assert_eq!(detect_default_branch(dir.path()), Some("main".into()));
    }

    #[test]
    fn commits_ahead_of_lists_only_new_commits() {
        let dir = init_repo();
        let repo = git2::Repository::open(dir.path()).unwrap();
        let base_head = repo.head().unwrap().peel_to_commit().unwrap();
        repo.branch("feature", &base_head, false).unwrap();
        // Switch to feature and add a commit.
        repo.set_head("refs/heads/feature").unwrap();
        std::fs::write(dir.path().join("b"), "y").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(std::path::Path::new("b")).unwrap();
        let tree_id = idx.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = repo.signature().unwrap();
        repo.commit(
            Some("HEAD"),
            &sig,
            &sig,
            "feature commit",
            &tree,
            &[&base_head],
        )
        .unwrap();

        let commits = get_commits_ahead_of(dir.path(), "main", "feature", 10);
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].subject, "feature commit");
    }

    #[test]
    fn append_to_gitignore_idempotent() {
        let dir = init_repo();
        append_to_gitignore(dir.path(), "target/").unwrap();
        append_to_gitignore(dir.path(), "target/").unwrap();
        let body = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert_eq!(body.matches("target/").count(), 1);
    }
}
