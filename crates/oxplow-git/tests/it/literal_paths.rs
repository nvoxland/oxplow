//! A path is a path: never a pattern, and taking a side of a conflict
//! touches only a path that is conflicted.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

use oxplow_git::{add_path, take_conflict_side};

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

/// `main` and `side` each changed `file` from `a`: the merge of `side`
/// stops at the conflict.
fn conflicted(p: &Path, file: &str) {
    init(p);
    commit_file(p, file, "a\n", "base");
    git(p, &["switch", "-q", "-c", "side"]);
    commit_file(p, file, "c\n", "side");
    git(p, &["switch", "-q", "main"]);
    commit_file(p, file, "b\n", "main");
    let merged = Command::new("git")
        .args(["merge", "--no-edit", "side"])
        .current_dir(p)
        .output()
        .unwrap();
    assert!(!merged.status.success(), "the merge must conflict");
}

#[test]
fn taking_a_side_of_a_path_with_no_conflict_keeps_its_edit() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    init(p);
    commit_file(p, "a.txt", "one\n", "base");
    std::fs::write(p.join("a.txt"), "my unstaged edit\n").unwrap();
    assert!(!take_conflict_side(p, "a.txt", true).unwrap().success);
    assert_eq!(
        std::fs::read_to_string(p.join("a.txt")).unwrap(),
        "my unstaged edit\n"
    );
}

#[test]
fn taking_a_side_of_the_whole_tree_keeps_other_edits() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    conflicted(p, "cfg.txt");
    std::fs::write(p.join("notes.txt"), "v1\n").unwrap();
    git(p, &["add", "notes.txt"]);
    std::fs::write(p.join("notes.txt"), "v2 unstaged\n").unwrap();
    for whole in [".", "", "*"] {
        assert!(
            !take_conflict_side(p, whole, true).unwrap().success,
            "{whole:?}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(p.join("notes.txt")).unwrap(),
        "v2 unstaged\n"
    );
}

#[test]
fn a_conflicted_path_takes_its_side() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    conflicted(p, "cfg.txt");
    assert!(take_conflict_side(p, "cfg.txt", true).unwrap().success);
    assert_eq!(std::fs::read_to_string(p.join("cfg.txt")).unwrap(), "b\n");
}

/// One side deleted the file, the other edited it: taking the side that
/// deleted it removes it, taking the other keeps the edit.
#[test]
fn taking_the_side_that_deleted_a_file_removes_it() {
    for (ours, left) in [(true, None), (false, Some("edited\n"))] {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        init(p);
        commit_file(p, "keep.txt", "k\n", "keep");
        commit_file(p, "g.txt", "a\n", "base");
        git(p, &["switch", "-q", "-c", "side"]);
        commit_file(p, "g.txt", "edited\n", "side");
        git(p, &["switch", "-q", "main"]);
        git(p, &["rm", "-q", "g.txt"]);
        git(p, &["commit", "-q", "-m", "gone"]);
        let merged = Command::new("git")
            .args(["merge", "--no-edit", "side"])
            .current_dir(p)
            .output()
            .unwrap();
        assert!(!merged.status.success(), "the merge must conflict");
        let taken = take_conflict_side(p, "g.txt", ours).unwrap();
        assert!(taken.success, "ours={ours}: {}", taken.stderr);
        let now = std::fs::read_to_string(p.join("g.txt")).ok();
        assert_eq!(now.as_deref(), left, "ours={ours}");
        assert_eq!(git(p, &["ls-files", "-u"]), "", "ours={ours}");
    }
}

#[test]
fn staging_one_path_stages_no_other_file() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    init(p);
    std::fs::write(p.join("[id].tsx"), "1\n").unwrap();
    std::fs::write(p.join("i.tsx"), "1\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-q", "-m", "base"]);
    std::fs::write(p.join("[id].tsx"), "2\n").unwrap();
    std::fs::write(p.join("i.tsx"), "2\n").unwrap();
    assert!(add_path(p, "[id].tsx").unwrap().success);
    assert_eq!(git(p, &["diff", "--cached", "--name-only"]), "[id].tsx");
}

#[test]
fn taking_a_side_of_one_path_touches_no_other_file() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    init(p);
    std::fs::write(p.join("i.tsx"), "1\n").unwrap();
    commit_file(p, "[id].tsx", "a\n", "base");
    git(p, &["switch", "-q", "-c", "side"]);
    commit_file(p, "[id].tsx", "c\n", "side");
    git(p, &["switch", "-q", "main"]);
    commit_file(p, "[id].tsx", "b\n", "main");
    let merged = Command::new("git")
        .args(["merge", "--no-edit", "side"])
        .current_dir(p)
        .output()
        .unwrap();
    assert!(!merged.status.success());
    std::fs::write(p.join("i.tsx"), "my unstaged edit\n").unwrap();
    assert!(take_conflict_side(p, "[id].tsx", true).unwrap().success);
    assert_eq!(
        std::fs::read_to_string(p.join("i.tsx")).unwrap(),
        "my unstaged edit\n"
    );
}
