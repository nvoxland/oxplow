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
///   1. `origin/HEAD` symbolic ref
///   2. `init.defaultBranch` config, when the repository has that branch (it
///      names the branch of *new* repositories, often for the whole machine)
///   3. `main` if it exists, else `master`
///   4. None when nothing matches
pub fn detect_default_branch(repo_path: &Path) -> Option<String> {
    let repo = git2::Repository::open(repo_path).ok()?;
    if let Ok(reference) = repo.find_reference("refs/remotes/origin/HEAD") {
        if let Ok(Some(target)) = reference.symbolic_target() {
            if let Some(name) = target.strip_prefix("refs/remotes/origin/") {
                return Some(name.to_string());
            }
        }
    }
    let configured = repo
        .config()
        .and_then(|c| c.get_string("init.defaultBranch"))
        .ok();
    configured
        .into_iter()
        .chain(["main", "master"].map(String::from))
        .find(|name| repo.find_branch(name, git2::BranchType::Local).is_ok())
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
/// can't be read is an error, never replaced. The entry is one pattern as
/// git reads it: spaces around it go, but for a space escaped at its end.
pub fn append_to_gitignore(repo_path: &Path, entry: &str) -> std::io::Result<()> {
    let path = repo_path.join(".gitignore");
    let existing = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let mut trimmed = entry.trim();
    let escapes = trimmed.len() - trimmed.trim_end_matches('\\').len();
    if escapes % 2 == 1 && entry.trim_start()[trimmed.len()..].starts_with(' ') {
        trimmed = &entry.trim_start()[..trimmed.len() + 1];
    }
    if trimmed.contains(['\n', '\r']) {
        return Err(std::io::Error::other(
            "a .gitignore entry is one line; this one has a line break",
        ));
    }
    let same = |line: &[u8]| line.strip_suffix(b"\r").unwrap_or(line) == trimmed.as_bytes();
    if existing
        .split(|b| *b == b'\n')
        .any(|line| same(line) || line.trim_ascii() == trimmed.as_bytes())
    {
        return Ok(());
    }
    let mut next = existing;
    if !next.is_empty() && !next.ends_with(b"\n") {
        next.push(b'\n');
    }
    next.extend_from_slice(trimmed.as_bytes());
    next.push(b'\n');
    std::fs::write(path, next)
}

/// Take paths back to their HEAD state, their index entries included: a file
/// HEAD has gets HEAD's content, one only git's index or the disk has
/// (added, untracked) goes. A path is a name, never a pattern; what git
/// ignores, git's own folder, and what lies past a symlink stay. A file or a
/// folder standing where HEAD has another thing is not deleted to make room:
/// unless it is one of `paths` too, nothing is changed and the error names it.
pub fn restore_paths(repo_path: &Path, paths: &[String]) -> std::io::Result<()> {
    for path in paths {
        let mut parts = Path::new(path).components().peekable();
        let inside = parts.peek().is_some()
            && parts.all(|c| match c {
                std::path::Component::Normal(name) => !name.eq_ignore_ascii_case(".git"),
                _ => false,
            });
        if !inside {
            return Err(std::io::Error::other(format!(
                "`{path}` is not a path in the repository"
            )));
        }
    }
    let mut at_head = Vec::new();
    let mut elsewhere = Vec::new();
    for path in paths {
        let files = files_at_head(repo_path, path)?;
        for file in &files {
            if let Some(there) = in_the_way(repo_path, file, paths) {
                return Err(std::io::Error::other(format!(
                    "`{there}` is where `{file}` was, and would be deleted: move or discard it first"
                )));
            }
        }
        if files.is_empty() {
            elsewhere.push(path);
        } else {
            at_head.push(path);
        }
    }
    // What HEAD doesn't have goes first: it may stand where the rest return.
    elsewhere
        .into_iter()
        .chain(at_head)
        .try_for_each(|path| restore_path(repo_path, path))
}

/// The files HEAD has at `path` or under it, from the repository's root
/// (submodules, which are folders of their own, left out).
fn files_at_head(repo_path: &Path, path: &str) -> std::io::Result<Vec<String>> {
    let out = crate::cli::git()
        .arg("-C")
        .arg(repo_path)
        .args(["ls-tree", "-r", "-z", "HEAD", "--", path])
        .bounded_output()?;
    // No HEAD yet: it has no files.
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter_map(|line| line.split_once('\t'))
        .filter(|(what, _)| what.contains(" blob "))
        .map(|(_, file)| file.to_string())
        .collect())
}

/// What on disk would be deleted to put the file `file` back, and isn't one
/// of `paths`: a file where one of its folders was, or a file in a folder that
/// stands at its place. Empty folders are nothing.
fn in_the_way(repo_path: &Path, file: &str, paths: &[String]) -> Option<String> {
    let picked = |p: &Path| paths.iter().any(|path| Path::new(path) == p);
    let folder = |p: &Path| std::fs::symlink_metadata(repo_path.join(p)).map(|m| m.is_dir());
    let file = Path::new(file);
    for parent in file.ancestors().skip(1) {
        if !parent.as_os_str().is_empty() && matches!(folder(parent), Ok(false)) && !picked(parent)
        {
            return Some(parent.to_string_lossy().into_owned());
        }
    }
    let mut folders = vec![file.to_path_buf()];
    while let Some(dir) = folders.pop() {
        if !matches!(folder(&dir), Ok(true)) {
            continue;
        }
        let mut names: Vec<_> = std::fs::read_dir(repo_path.join(&dir))
            .ok()?
            .filter_map(Result::ok)
            .map(|e| dir.join(e.file_name()))
            .collect();
        names.sort();
        for path in names {
            if matches!(folder(&path), Ok(true)) {
                folders.push(path);
            } else if !picked(&path) {
                return Some(path.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// [`restore_paths`] for one path, with nothing in its way.
fn restore_path(repo_path: &Path, path: &str) -> std::io::Result<()> {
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
            restore_paths(d, &[path.to_string()]).unwrap();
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
        assert!(restore_paths(d, &["../outside".to_string()]).is_err());
        assert!(restore_paths(d, &["/etc/hosts".to_string()]).is_err());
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
            let _ = restore_paths(d, &[path.to_string()]);
        }
        assert!(d.join(".git/config").exists(), "the repository stays");
        assert_eq!(std::fs::read_to_string(d.join(".env")).unwrap(), "secret");
        assert!(
            outside.path().join("notes.md").exists(),
            "nothing outside goes"
        );
        assert!(d.join("a").exists());

        restore_paths(d, &["a?.txt".to_string()]).unwrap();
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
        assert!(restore_paths(d, &["vendor".to_string()]).is_err());
        assert!(d.join("vendor/a.txt").exists() && d.join("vendor/z.txt").exists());
        assert!(d.join("vendor/lib/work.txt").exists());
    }

    fn git_in(d: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(d)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// A file and a folder that swapped places: discarding the one the
    /// person picked would delete what stands in its way, so it is refused
    /// and said; picking both is fine, in either order.
    #[test]
    fn discarding_never_deletes_what_stands_where_the_file_was() {
        let dir = init_repo();
        let d = dir.path();
        std::fs::write(d.join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(d.join("config"), "old").unwrap();
        std::fs::create_dir(d.join("d")).unwrap();
        std::fs::write(d.join("d/x"), "x").unwrap();
        git_in(d, &["add", "-A"]);
        git_in(d, &["commit", "-qm", "more"]);
        std::fs::remove_file(d.join("config")).unwrap();
        std::fs::create_dir(d.join("config")).unwrap();
        std::fs::write(d.join("config/a.log"), "ignored").unwrap();
        std::fs::write(d.join("config/new.txt"), "mine").unwrap();
        std::fs::remove_dir_all(d.join("d")).unwrap();
        std::fs::write(d.join("d"), "mine too").unwrap();

        let paths = |p: &[&str]| p.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        let why = restore_paths(d, &paths(&["config"]))
            .unwrap_err()
            .to_string();
        assert!(why.contains("config/a.log"), "{why}");
        let why = restore_paths(d, &paths(&["d/x"])).unwrap_err().to_string();
        assert!(why.contains("`d`"), "{why}");
        assert_eq!(std::fs::read(d.join("config/new.txt")).unwrap(), b"mine");
        assert_eq!(std::fs::read(d.join("d")).unwrap(), b"mine too");

        // The ignored file isn't a change: only the person can remove it.
        std::fs::remove_file(d.join("config/a.log")).unwrap();
        restore_paths(d, &paths(&["config", "config/new.txt"])).unwrap();
        assert_eq!(std::fs::read(d.join("config")).unwrap(), b"old");
        restore_paths(d, &paths(&["d/x", "d"])).unwrap();
        assert_eq!(std::fs::read(d.join("d/x")).unwrap(), b"x");
    }

    /// An empty folder where the file was holds nothing to lose.
    #[test]
    fn discarding_replaces_an_empty_folder() {
        let dir = init_repo();
        let d = dir.path();
        std::fs::remove_file(d.join("a")).unwrap();
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        restore_paths(d, &["a".to_string()]).unwrap();
        assert_eq!(std::fs::read(d.join("a")).unwrap(), b"x");
    }

    /// The default branch is one that exists: the remote's own word first,
    /// then the name new repositories get here, then the usual two.
    #[test]
    fn the_default_branch_exists() {
        let dir = init_repo();
        let d = dir.path();
        git_in(d, &["branch", "-m", "main", "master"]);
        assert_eq!(detect_default_branch(d), Some("master".into()));
        git_in(d, &["branch", "trunk"]);
        git_in(d, &["config", "init.defaultBranch", "trunk"]);
        assert_eq!(detect_default_branch(d), Some("trunk".into()));
        git_in(d, &["update-ref", "refs/remotes/origin/develop", "HEAD"]);
        git_in(
            d,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/develop",
            ],
        );
        assert_eq!(detect_default_branch(d), Some("develop".into()));
    }

    /// An entry is one line, and an escaped space at its end is part of it.
    #[test]
    fn a_gitignore_entry_is_one_line_and_keeps_an_escaped_space() {
        let dir = init_repo();
        let d = dir.path();
        append_to_gitignore(d, "/odd\\ ").unwrap();
        append_to_gitignore(d, " target/ \n").unwrap();
        append_to_gitignore(d, "/odd\\ ").unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join(".gitignore")).unwrap(),
            "/odd\\ \ntarget/\n"
        );
        assert!(append_to_gitignore(d, "a\nb").is_err());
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
