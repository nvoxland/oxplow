//! Removing a worktree never loses work: it refuses what it can't prove
//! is safe (and says why), and leaves the files where they are.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

/// The rules a Rust and a Node project's build output has.
fn globs() -> oxplow_fs_watch::BuildOutputGlobs {
    let g = oxplow_fs_watch::BuildOutputGlobs::default();
    g.set(["**/target/**".to_string(), "**/node_modules/**".to_string()]);
    g
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init(p: &Path) {
    git(p, &["init", "-q", "--initial-branch=main"]);
    git(p, &["config", "user.email", "t@example.com"]);
    git(p, &["config", "user.name", "t"]);
}

fn commit_file(p: &Path, file: &str, contents: &str, msg: &str) {
    std::fs::write(p.join(file), contents).unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-q", "-m", msg]);
}

/// A repository with a worktree `wt` on branch `feat`.
fn with_worktree() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
    let repo = tempfile::tempdir().unwrap();
    init(repo.path());
    commit_file(repo.path(), ".gitignore", ".env\nideas/\n", "base");
    let parent = tempfile::tempdir().unwrap();
    let wt = parent.path().join("wt");
    oxplow_git::ensure_worktree(repo.path(), &wt, "feat", "main").unwrap();
    (repo, parent, wt)
}

#[test]
fn a_clean_worktree_is_removed() {
    let (repo, _parent, wt) = with_worktree();
    oxplow_git::remove_worktree(repo.path(), &wt, &globs()).unwrap();
    assert!(!wt.exists());
}

#[test]
fn a_worktree_with_a_changed_file_is_not_removed() {
    let (repo, _parent, wt) = with_worktree();
    std::fs::write(wt.join(".gitignore"), "changed\n").unwrap();
    std::fs::write(wt.join("new.txt"), "untracked\n").unwrap();
    let err = oxplow_git::remove_worktree(repo.path(), &wt, &globs()).unwrap_err();
    assert!(!err.is_empty());
    assert_eq!(
        std::fs::read_to_string(wt.join("new.txt")).unwrap(),
        "untracked\n"
    );
}

/// libgit2 can't read a split index, so a status through it says "clean";
/// the removal decides from git itself.
#[test]
fn a_split_index_does_not_hide_changes_from_the_removal() {
    let (repo, _parent, wt) = with_worktree();
    git(&wt, &["update-index", "--split-index"]);
    std::fs::write(wt.join("a.txt"), "uncommitted work\n").unwrap();
    assert!(oxplow_git::remove_worktree(repo.path(), &wt, &globs()).is_err());
    assert!(wt.join("a.txt").exists());
}

#[test]
fn commits_on_no_branch_keep_the_worktree() {
    let (repo, _parent, wt) = with_worktree();
    git(&wt, &["switch", "-q", "--detach"]);
    commit_file(&wt, "a.txt", "work on a detached head\n", "detached work");
    let err = oxplow_git::remove_worktree(repo.path(), &wt, &globs()).unwrap_err();
    assert!(err.contains("no branch"), "{err}");
    assert!(wt.join("a.txt").exists());
}

#[test]
fn ignored_files_are_refused_not_deleted() {
    let (repo, _parent, wt) = with_worktree();
    std::fs::create_dir_all(wt.join("ideas")).unwrap();
    std::fs::write(wt.join("ideas/plan.md"), "weeks of notes\n").unwrap();
    std::fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
    let err = oxplow_git::remove_worktree(repo.path(), &wt, &globs()).unwrap_err();
    assert!(err.contains("ignored") && err.contains("ideas"), "{err}");
    assert!(wt.join("ideas/plan.md").exists() && wt.join(".env").exists());
}

#[test]
fn a_merge_in_progress_keeps_the_worktree() {
    let (repo, _parent, wt) = with_worktree();
    commit_file(&wt, "f.txt", "base\n", "f");
    git(&wt, &["switch", "-q", "-c", "side"]);
    commit_file(&wt, "f.txt", "side\n", "side");
    git(&wt, &["switch", "-q", "feat"]);
    commit_file(&wt, "f.txt", "feat\n", "feat");
    let merged = Command::new("git")
        .args(["merge", "--no-edit", "side"])
        .current_dir(&wt)
        .output()
        .unwrap();
    assert!(!merged.status.success(), "the merge must conflict");
    let err = oxplow_git::remove_worktree(repo.path(), &wt, &globs()).unwrap_err();
    assert!(err.contains("merge"), "{err}");
    assert!(wt.exists());
    let _ = repo;
}

#[test]
fn ignored_build_output_goes_with_the_worktree_but_other_ignored_files_stay() {
    let (repo, _parent, wt) = with_worktree();
    std::fs::write(wt.join(".gitignore"), "target/\nnode_modules/\n.env\n").unwrap();
    git(&wt, &["add", ".gitignore"]);
    git(&wt, &["commit", "-q", "-m", "ignore"]);
    for dir in ["target/debug", "node_modules/pkg"] {
        std::fs::create_dir_all(wt.join(dir)).unwrap();
        std::fs::write(wt.join(dir).join("x"), "built\n").unwrap();
    }
    std::fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
    let err = oxplow_git::remove_worktree(repo.path(), &wt, &globs()).unwrap_err();
    assert!(err.contains(".env") && !err.contains("target"), "{err}");
    assert!(wt.join(".env").exists());
    std::fs::remove_file(wt.join(".env")).unwrap();
    oxplow_git::remove_worktree(repo.path(), &wt, &globs()).unwrap();
    assert!(!wt.exists());
}

#[test]
fn the_refusal_names_a_few_ignored_files_and_counts_the_rest() {
    let (repo, _parent, wt) = with_worktree();
    std::fs::write(wt.join(".gitignore"), "*.secret\n").unwrap();
    git(&wt, &["add", ".gitignore"]);
    git(&wt, &["commit", "-q", "-m", "ignore"]);
    for i in 0..6 {
        std::fs::write(wt.join(format!("{i}.secret")), "x").unwrap();
    }
    let err = oxplow_git::remove_worktree(repo.path(), &wt, &globs()).unwrap_err();
    assert!(err.contains("and 3 more"), "{err}");
}
