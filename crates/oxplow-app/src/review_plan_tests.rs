//! A review read is one change's: `WHERE change_id = ?` on the review's
//! signal list must reach each source by that change's own rows, never
//! compute every change's first. SQLite doesn't push a filter into a CTE
//! that is read more than once (or `MATERIALIZED`), so a source written that
//! way scans every change on each read: with 1,500 changes of 10 files it
//! took seconds where the pushed-in plan takes milliseconds
//! (`.context/performance.md` "Per-change datasets").

/// The tables keyed by a change (`change_id`): a scan of one in a read of
/// one change is the whole history computed.
const PER_CHANGE: &[&str] = &[
    "change",
    "change_file",
    "change_function",
    "change_import",
    "change_duplicate",
    "change_test_file",
    "change_hunk",
    "file_kind_rule_decl",
];

/// The tables a review looks up by a file's path, once per file of the
/// change: a scan of one is the whole table read for each file (a merge
/// of 1,447 files over 80,000 co-change pairs timed out).
const BY_PATH: &[&str] = &["m_v_oxplow_co_change_pair"];

/// The plan lines (`EXPLAIN QUERY PLAN` details) of `sql`.
async fn plan(svc: &crate::Services, sql: &str) -> Vec<String> {
    let sql = format!("EXPLAIN QUERY PLAN {sql}");
    svc.db
        .read(move |c| {
            let mut st = c.prepare(&sql).map_err(oxplow_db::map_sql_err)?;
            let rows = st
                .query_map([], |r| r.get::<_, String>(3))
                .map_err(oxplow_db::map_sql_err)?;
            rows.collect::<Result<_, _>>()
                .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap()
}

/// Many changes of ten files each, so a plan that scans them is the one
/// that costs.
async fn many_changes(svc: &crate::Services, n: i64) {
    svc.db
        .transaction(move |tx| {
            for id in 1..=n {
                tx.execute(
                    "INSERT INTO change (id, stream_id, kind, target, status, head_revision)
                     VALUES (?1, 1, 'range', ?2, 'done', 'working')",
                    rusqlite::params![id, format!("t{id}")],
                )
                .map_err(oxplow_db::map_sql_err)?;
                for f in 0..10 {
                    tx.execute(
                        "INSERT INTO change_file (change_id, path, status, additions, deletions, is_test)
                         VALUES (?1, ?2, 'modified', 1, 0, ?3)",
                        rusqlite::params![id, format!("src/f{f}.rs"), f % 3 == 0],
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
}

/// The per-change and by-path tables a plan scans.
fn scanned(plan: &[String]) -> Vec<String> {
    plan.iter()
        .filter(|line| {
            let line = line.trim_start();
            PER_CHANGE.iter().chain(BY_PATH).any(|t| {
                line.strip_prefix("SCAN ")
                    .is_some_and(|rest| rest == *t || rest.starts_with(&format!("{t} ")))
            })
        })
        .cloned()
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_one_changes_review_signals_scans_no_change_table() {
    let f = crate::test_fixtures::services_with_thread().await;
    many_changes(&f.svc, 300).await;
    let lines = plan(
        &f.svc,
        "SELECT * FROM v_oxplow_review_signal_shown WHERE change_id = 7",
    )
    .await;
    let bad = scanned(&lines);
    assert!(
        bad.is_empty(),
        "a read of one change scans {bad:?}:\n{}",
        lines.join("\n")
    );
}

/// Each contributor's own plan, so a failure names the source.
#[tokio::test(flavor = "multi_thread")]
async fn reading_one_changes_signals_per_source_scans_no_change_table() {
    let f = crate::test_fixtures::services_with_thread().await;
    many_changes(&f.svc, 300).await;
    let names: Vec<String> = f
        .svc
        .db
        .read(|c| {
            let mut st = c
                .prepare("SELECT name FROM sqlite_master WHERE type = 'view' AND name LIKE 'v_oxplow_review_signal_%' AND name <> 'v_oxplow_review_signal_shown' ORDER BY 1")
                .map_err(oxplow_db::map_sql_err)?;
            let rows = st.query_map([], |r| r.get(0)).map_err(oxplow_db::map_sql_err)?;
            rows.collect::<Result<_, _>>().map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap();
    assert!(names.len() > 5, "{names:?}");
    let mut report = Vec::new();
    for name in names {
        let lines = plan(&f.svc, &format!("SELECT * FROM {name} WHERE change_id = 7")).await;
        let bad = scanned(&lines);
        if !bad.is_empty() {
            report.push(format!("{name}: {bad:?}"));
        }
    }
    assert!(report.is_empty(), "{}", report.join("\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_one_changes_facts_scans_no_change_table() {
    let f = crate::test_fixtures::services_with_thread().await;
    many_changes(&f.svc, 300).await;
    let lines = plan(&f.svc, "SELECT * FROM v_change_fact WHERE change_id = 7").await;
    let bad = scanned(&lines);
    assert!(
        bad.is_empty(),
        "a read of one change scans {bad:?}:\n{}",
        lines.join("\n")
    );
}

/// A change's facts pick each path's winning capture with one lookup per
/// (change, path, producer), each arm of it starting from the path:
/// - the lookup is computed once a row in each arm of the UNION: a lookup
///   that returned a packed string read at several places was repeated at
///   each (five times), one that returns the capture id is read twice;
/// - the delta arm starts from the path's snapshot rows, the asserted arm
///   from the path's facts, never from every capture of the producer (this
///   repo has over a thousand delta captures a producer).
///
/// On this repo's database a 55-file change read in 6.7 s before, 1.0 s after.
#[tokio::test(flavor = "multi_thread")]
async fn a_changes_facts_look_each_winner_up_once_from_the_path() {
    let f = crate::test_fixtures::services_with_thread().await;
    many_changes(&f.svc, 300).await;
    let lines = plan(&f.svc, "SELECT * FROM v_change_fact WHERE change_id = 7").await;
    let walks: Vec<&String> = lines
        .iter()
        .filter(|l| {
            let l = l.trim_start();
            l == "SEARCH c USING INDEX idx_metric_capture_stream_producer_snapshot (stream_id=? AND producer=?)"
                || l == "SEARCH c USING INDEX idx_metric_capture_stream_producer_snapshot (stream_id=? AND producer=? AND snapshot_id<?)"
        })
        .collect();
    assert!(
        walks.is_empty(),
        "an arm walks every capture of a producer {walks:?}:\n{}",
        lines.join("\n")
    );
    let mut copies: std::collections::BTreeMap<&str, usize> = Default::default();
    for l in &lines {
        let l = l.trim_start();
        if l.starts_with("CORRELATED SCALAR SUBQUERY") {
            *copies.entry(l).or_default() += 1;
        }
    }
    let repeated: Vec<_> = copies.iter().filter(|(_, n)| **n > 2).collect();
    assert!(
        repeated.is_empty(),
        "a lookup is repeated at each use {repeated:?}:\n{}",
        lines.join("\n")
    );
}

/// A change's analyzer findings come from its request's latest
/// static-analysis observation, looked up by the request
/// (`request_observation`'s key starts with `request_id`). Matched on `seq`
/// alone, the plan scanned every observation once per changed hunk: 6.4 s
/// for a 13-file change on this repo, 57 s for a 55-file one.
#[tokio::test(flavor = "multi_thread")]
async fn a_changes_analyzer_findings_look_the_observation_up_by_its_request() {
    let f = crate::test_fixtures::services_with_thread().await;
    many_changes(&f.svc, 300).await;
    let lines = plan(
        &f.svc,
        "SELECT * FROM v_oxplow_review_signal_findings WHERE change_id = 7",
    )
    .await;
    let scans: Vec<&String> = lines
        .iter()
        .filter(|l| {
            let l = l.trim_start();
            l == "SCAN o" || l.starts_with("SCAN request_observation")
        })
        .collect();
    assert!(
        scans.is_empty(),
        "the findings scan every observation {scans:?}:\n{}",
        lines.join("\n")
    );
}
