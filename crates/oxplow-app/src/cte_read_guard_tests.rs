//! A CTE is read once. SQLite pushes a `WHERE` into a CTE it reads once,
//! not into one it reads again: that one is computed whole before any
//! filter reaches it (`.context/performance.md` "Per-change datasets", where
//! it cost a change's review seconds), and SQLite 3.54.1 refuses one such
//! shape outright. The guard reads every core dataset, every shipped
//! extension's datasets and every page loader of theirs
//! (`oxplow_db::sql_tokens::cte_reads`).
//!
//! Today's sites are a ratchet (`KEPT`): the list must match the source
//! exactly, so a new site fails, and a fixed one must leave the list.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Sites still to read each CTE once: source -> the CTEs read more than
/// once, each `name×reads`.
const KEPT: &[(&str, &str)] = &[
    ("crates/oxplow-db/datasets/ref_pin.sql", "pins×3"),
    ("crates/oxplow-db/datasets/subagent.sql", "calls×2, ev×2"),
    (
        "crates/oxplow-db/datasets/tree_fact.sql",
        "rel×4, winners×2",
    ),
    (
        "extensions/oxplow-bundled/datasets/co_change_pair.sql",
        "recent×3",
    ),
    (
        "extensions/oxplow-bundled/datasets/deviation.sql",
        "area×2, files×2, scored×2",
    ),
    ("extensions/oxplow-bundled/datasets/struggle.sql", "calls×2"),
    (
        "extensions/oxplow-bundled/datasets/thread_tasks.sql",
        "doing×2, epic×3, item×5",
    ),
    (
        "extensions/oxplow-bundled/pages/assigned-to-you.yaml#lines",
        "epic×2, grouped×3",
    ),
    (
        "extensions/oxplow-bundled/pages/change-review-signals.yaml#signals",
        "s×2",
    ),
    (
        "extensions/oxplow-bundled/pages/metrics-recorded.yaml#metrics",
        "pts×2",
    ),
    (
        "extensions/oxplow-foundation/pages/commit.yaml#branch",
        "reach×2",
    ),
    (
        "extensions/oxplow-foundation/pages/definition.yaml#usage",
        "p×5",
    ),
    (
        "extensions/oxplow-foundation/pages/diff-view.yaml#files",
        "ch×2",
    ),
    (
        "extensions/oxplow-foundation/pages/diff-view.yaml#header",
        "shown×2",
    ),
    (
        "extensions/oxplow-foundation/pages/diff-view.yaml#row",
        "res×4",
    ),
    (
        "extensions/oxplow-foundation/pages/git-history.yaml#graph",
        "ordered×2",
    ),
    (
        "extensions/oxplow-foundation/pages/git-history.yaml#history",
        "matches×2",
    ),
    (
        "extensions/oxplow-foundation/pages/management.yaml#capabilities",
        "p×2",
    ),
    (
        "extensions/oxplow-foundation/pages/metric.yaml#about",
        "agg×2, pts×5",
    ),
    (
        "extensions/oxplow-foundation/pages/metric.yaml#chart",
        "agg×3",
    ),
    (
        "extensions/oxplow-foundation/pages/new-session.yaml#earlier",
        "convs×3, rich×3",
    ),
    (
        "extensions/oxplow-foundation/pages/problems.yaml#problems",
        "shown×2",
    ),
    (
        "extensions/oxplow-foundation/pages/streams.yaml#streams",
        "apart×3",
    ),
    (
        "extensions/oxplow-foundation/pages/symbols.yaml#symbols",
        "matched×3",
    ),
    (
        "extensions/oxplow-foundation/pages/thread-sessions.yaml#thread_sessions",
        "ss×2",
    ),
    (
        "extensions/oxtask/datasets/ready_queue.sql",
        "below×2, epics×3, head×2, held×2, items×4, ready×2",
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
        .map(|(s, r)| (s.to_string(), r.to_string()))
        .collect();
    let listing: String = found
        .iter()
        .map(|(s, r)| format!("    (\"{s}\", \"{r}\"),\n"))
        .collect();
    assert_eq!(
        found, kept,
        "a CTE read more than once is computed whole before any filter reaches it: \
         read it once (or let each UNION arm spell its own join). Today's sites:\n{listing}"
    );
}
