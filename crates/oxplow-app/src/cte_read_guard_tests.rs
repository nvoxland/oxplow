//! A CTE is read once. SQLite pushes a `WHERE` into a CTE it reads once,
//! not into one it reads again: that one is computed whole before any
//! filter reaches it (`.context/performance.md` "Per-change datasets", where
//! it cost a change's review seconds), and SQLite 3.54.1 refuses one such
//! shape outright. The guard reads every core dataset, every shipped
//! extension's datasets and every page loader of theirs
//! (`oxplow_db::sql_tokens::cte_reads`).
//!
//! The sites that stay (`KEPT`) each say why, and the list must match the
//! source exactly: a new site fails, and a fixed one must leave the list.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The sites that read a CTE more than once on purpose: source, the CTEs
/// read more than once (each `name×reads`), and why it stays. A read twice
/// costs when the CTE is large and a filter from outside could have reached
/// it; a CTE already filtered to a few rows (one person's tasks, one page's
/// row) costs nothing read again, and a rewrite of it would read worse.
const KEPT: &[(&str, &str, &str)] = &[
    (
        "crates/oxplow-db/datasets/tree_fact.sql",
        "latest_full×2, rel×4, winners×2",
        "read whole or by stream, so no filter reaches it; rel is the producers of a measure, a few rows, read by each restated arm (the delta capture's rows, what HEAD changed there, the full capture's tree); folding the arms needs an OR join that loses idx_fact_measure_path; latest_full is a row per (stream, producer), joined once per anchor_tree arm so each seeks its own table (one join over a union of file_snapshot and head_file_log would build the whole log)",
    ),
    (
        "extensions/oxplow-bundled/datasets/co_change_pair.sql",
        "recent×3",
        "a self-join of a commit's files (pairs), materialized: read once per commit-index move",
    ),
    (
        "extensions/oxplow-bundled/datasets/deviation.sql",
        "area×2, files×2, scored×2",
        "its CTEs are MATERIALIZED on purpose (built once, read by index); a read-once rewrite ran 0.76 s to 3.5 s",
    ),
    (
        "extensions/oxplow-bundled/datasets/thread_tasks.sql",
        "doing×2, epic×3, item×6",
        "an epic is a join of a thread's items to their children, from a doing item's parent or the epic itself in progress; no window makes the (thread, epic) rows",
    ),
    (
        "extensions/oxplow-bundled/pages/assigned-to-you.yaml#lines",
        "epic×2, grouped×3",
        "one person's open tasks, filtered inside the CTE; the epic header line is a join of them",
    ),
    (
        "extensions/oxplow-foundation/pages/new-session.yaml#earlier",
        "convs×3, rich×3",
        "a harness's saved conversations beside the thread's sessions, both small and read whole",
    ),
    (
        "extensions/oxplow-foundation/pages/session-transcript.yaml#session_transcript",
        "s×2",
        "one session's row, filtered inside the CTE; its turns are selected by it and its columns joined to each",
    ),
    (
        "extensions/oxplow-foundation/pages/streams.yaml#streams",
        "apart×3",
        "a branch's divergence from the base, filtered inside the CTE: a row per stream",
    ),
    (
        "extensions/oxplow-foundation/pages/symbols.yaml#symbols",
        "matched×3",
        "a symbol's parent is another matched row (a self-join)",
    ),
    (
        "extensions/oxplow-foundation/pages/thread-sessions.yaml#thread_sessions",
        "ss×2",
        "one thread's sessions, filtered inside the CTE; the subagent arm joins them",
    ),
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every `*.sql` file under `dir`, by its path from the repository's root.
fn sql_files(dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "sql") {
            let text = std::fs::read_to_string(&path).unwrap();
            out.push((relative(&path), text));
        }
    }
    out
}

fn relative(path: &Path) -> String {
    path.strip_prefix(repo_root().canonicalize().unwrap())
        .or_else(|_| path.strip_prefix(repo_root()))
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Every page loader's SQL under `dir`'s `pages/`: `path#loader`.
fn loaders(dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir.join("pages")) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.extension().is_some_and(|e| e == "yaml") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let Ok(doc) = serde_yaml::from_str::<serde_yaml::Value>(&text) else {
            continue;
        };
        let Some(map) = doc.get("loaders").and_then(|l| l.as_mapping()) else {
            continue;
        };
        for (name, loader) in map {
            if let (Some(name), Some(sql)) =
                (name.as_str(), loader.get("sql").and_then(|s| s.as_str()))
            {
                out.push((format!("{}#{name}", relative(&path)), sql.to_string()));
            }
        }
    }
    out
}

/// Every source the guard reads.
fn sources() -> Vec<(String, String)> {
    let root = repo_root().canonicalize().unwrap();
    let mut out = sql_files(&root.join("crates/oxplow-db/datasets"));
    let mut extensions: Vec<PathBuf> = std::fs::read_dir(root.join("extensions"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    extensions.sort();
    for ext in extensions {
        out.extend(sql_files(&ext.join("datasets")));
        out.extend(loaders(&ext));
    }
    out
}

#[test]
fn each_cte_is_read_once_ratchet() {
    let mut found: BTreeMap<String, String> = BTreeMap::new();
    for (source, sql) in sources() {
        let reads =
            oxplow_db::sql_tokens::cte_reads(&sql).unwrap_or_else(|e| panic!("{source}: {e}"));
        if !reads.is_empty() {
            let mut reads = reads;
            reads.sort();
            let said: Vec<String> = reads.iter().map(|(n, k)| format!("{n}×{k}")).collect();
            found.insert(source, said.join(", "));
        }
    }
    let kept: BTreeMap<String, String> = KEPT
        .iter()
        .map(|(s, r, why)| {
            assert!(!why.is_empty(), "{s}: say why it stays");
            (s.to_string(), r.to_string())
        })
        .collect();
    let listing: String = found
        .iter()
        .map(|(s, r)| format!("    (\"{s}\", \"{r}\", \"<why>\"),\n"))
        .collect();
    assert_eq!(
        found, kept,
        "a CTE read more than once is computed whole before any filter reaches it: \
         read it once (or let each UNION arm spell its own join), or say in KEPT why it stays. Today's sites:\n{listing}"
    );
}
