//! A commit that doesn't happen leaves the index as it was: what the person
//! staged and what they didn't can still be told apart.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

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

/// A repository with `a.txt` and `b.txt` committed, `a.txt` changed and
/// staged, `b.txt` changed and not staged, and `new.txt` untracked.
fn staged_partly() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "--initial-branch=main"]);
    git(p, &["config", "user.email", "t@example.com"]);
    git(p, &["config", "user.name", "t"]);
    std::fs::write(p.join("a.txt"), "one\n").unwrap();
    std::fs::write(p.join("b.txt"), "one\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-q", "-m", "base"]);
    std::fs::write(p.join("a.txt"), "two\n").unwrap();
    git(p, &["add", "a.txt"]);
    std::fs::write(p.join("b.txt"), "two\n").unwrap();
    std::fs::write(p.join("new.txt"), "new\n").unwrap();
    dir
}

#[cfg(unix)]
#[test]
fn a_commit_a_hook_refuses_leaves_the_index_as_it_was() {
    use std::os::unix::fs::PermissionsExt;
    let dir = staged_partly();
    let p = dir.path();
    assert_eq!(git(p, &["diff", "--cached", "--name-only"]), "a.txt");
    let hook = p.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\necho lint failed >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    let r = oxplow_git::commit(p, "work", true).unwrap();
    assert!(!r.success, "the hook refuses the commit");

    assert_eq!(git(p, &["diff", "--cached", "--name-only"]), "a.txt");
}

#[test]
fn an_empty_message_is_refused_before_anything_is_staged() {
    let dir = staged_partly();
    let p = dir.path();
    for message in ["", "  \n\t"] {
        let r = oxplow_git::commit(p, message, true).unwrap();
        assert!(!r.success, "{message:?}");
    }
    assert_eq!(git(p, &["diff", "--cached", "--name-only"]), "a.txt");
}
