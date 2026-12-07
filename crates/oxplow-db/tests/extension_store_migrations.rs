//! What an extension's migrations do to its store: each takes effect once,
//! and one that can't is an error, never a silent skip.
#![allow(clippy::unwrap_used)]

use oxplow_db::extension_store::{ExtensionStore, Statement};

fn m(file: &str, sql: &str) -> (String, String) {
    (file.to_string(), sql.to_string())
}

fn tables(store: &ExtensionStore) -> Vec<String> {
    let answer = store
        .read(&Statement {
            sql: "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '\\_%' ESCAPE '\\' ORDER BY name".into(),
            params: vec![],
            expect_changes: None,
        })
        .unwrap();
    answer.rows[0]
        .iter()
        .map(|r| r["name"].as_str().unwrap().to_string())
        .collect()
}

/// Two migration files with the same version number (two branches each
/// added a `V2__…`): the second one must run or the migrate must fail.
/// It is skipped without a word.
#[test]
fn two_migrations_with_one_version_both_take_effect_or_fail() {
    let dir = tempfile::tempdir().unwrap();
    let store = ExtensionStore::open(&dir.path().join("s.sqlite")).unwrap();
    let result = store.migrate(&[
        m(
            "V1__base.sql",
            "CREATE TABLE base (id INTEGER PRIMARY KEY);",
        ),
        m(
            "V2__books.sql",
            "CREATE TABLE books (id INTEGER PRIMARY KEY);",
        ),
        m(
            "V2__authors.sql",
            "CREATE TABLE authors (id INTEGER PRIMARY KEY);",
        ),
    ]);
    let have = tables(&store);
    assert!(
        result.is_err() || have == ["authors", "base", "books"],
        "migrate said {result:?} but the file holds only {have:?}"
    );
}

/// A migration whose text changed after it ran (an edit to V1 during
/// development, redeployed): the store keeps the old schema; the migrate
/// must say so. It reports success.
#[test]
fn an_edited_migration_is_applied_or_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = ExtensionStore::open(&dir.path().join("s.sqlite")).unwrap();
    store
        .migrate(&[m(
            "V1__book.sql",
            "CREATE TABLE book (id INTEGER PRIMARY KEY);",
        )])
        .unwrap();
    let result = store.migrate(&[m(
        "V1__book.sql",
        "CREATE TABLE book (id INTEGER PRIMARY KEY, title TEXT NOT NULL);",
    )]);
    let wrote = store.write(&[Statement {
        sql: "INSERT INTO book (title) VALUES ('x')".into(),
        params: vec![],
        expect_changes: None,
    }]);
    assert!(
        result.is_err() || wrote.is_ok(),
        "migrate said {result:?}, yet the new schema isn't there: {:?}",
        wrote.err().map(|e| e.to_string())
    );
}

/// A copy of the store runs the pending migrations; the store itself is
/// not touched, and a migration that fails says so before it is deployed.
#[test]
fn a_dry_run_of_pending_migrations_changes_nothing_and_reports_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.sqlite");
    let store = ExtensionStore::open(&path).unwrap();
    store
        .migrate(&[m(
            "V1__base.sql",
            "CREATE TABLE base (id INTEGER PRIMARY KEY);",
        )])
        .unwrap();
    let all = [
        m(
            "V1__base.sql",
            "CREATE TABLE base (id INTEGER PRIMARY KEY);",
        ),
        m(
            "V2__more.sql",
            "CREATE TABLE more (id INTEGER PRIMARY KEY);",
        ),
    ];
    ExtensionStore::dry_run(&path, &all).unwrap();
    assert_eq!(tables(&store), ["base"], "the store is untouched");
    let broken = [
        all[0].clone(),
        m("V2__bad.sql", "CREATE TABLE more (id INTEGER PRIMARY KEY"),
    ];
    let err = ExtensionStore::dry_run(&path, &broken).unwrap_err();
    assert!(err.0.contains("V2__bad.sql"), "{err}");
    // No store yet: the migrations run on a new file all the same.
    let fresh = dir.path().join("none.sqlite");
    ExtensionStore::dry_run(&fresh, &all).unwrap();
    assert!(!fresh.exists());
}
