//! Adding to `.gitignore` keeps every rule already there: a file that isn't
//! UTF-8 is bytes to keep, and one that can't be read is an error, not empty.
#![allow(clippy::unwrap_used)]

use oxplow_git::append_to_gitignore;

#[test]
fn a_gitignore_that_is_not_utf8_keeps_its_rules() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".gitignore");
    std::fs::write(&path, b"# caf\xe9 build\nnode_modules/\n.env\n").unwrap();
    append_to_gitignore(dir.path(), "target/").unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"# caf\xe9 build\nnode_modules/\n.env\ntarget/\n"
    );
    // Idempotent over those bytes too, and CRLF lines count as the rule.
    std::fs::write(&path, b"# caf\xe9\r\ntarget/\r\n").unwrap();
    append_to_gitignore(dir.path(), "target/").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"# caf\xe9\r\ntarget/\r\n");
}

#[test]
fn a_gitignore_that_cannot_be_read_is_an_error_and_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    // A directory where the file should be: reading it fails, not "empty".
    std::fs::create_dir(dir.path().join(".gitignore")).unwrap();
    assert!(append_to_gitignore(dir.path(), "target/").is_err());
    assert!(dir.path().join(".gitignore").is_dir());
}

#[test]
fn a_missing_gitignore_is_made() {
    let dir = tempfile::tempdir().unwrap();
    append_to_gitignore(dir.path(), " target/ ").unwrap();
    assert_eq!(
        std::fs::read(dir.path().join(".gitignore")).unwrap(),
        b"target/\n"
    );
}
