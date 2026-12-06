//! The request-outcome collector's input is read each time a turn ends, in a
//! 5-second query budget: its plan must reach a request's test runs by the
//! request's turns, never by scanning every capture's JSON.

const INPUT: &str = include_str!("../../../extensions/oxplow-foundation/extension.yaml");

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

/// The collector's `input` query, with a turn in place of `:turn_id`.
fn input() -> String {
    let start = INPUT.find("id: oxplow.request_outcome").unwrap();
    let from = INPUT[start..].find("input: |").unwrap() + start + "input: |".len();
    let to = INPUT[from..].find("facts:").unwrap() + from;
    INPUT[from..to]
        .lines()
        .map(|l| l.trim_start())
        .collect::<Vec<_>>()
        .join("\n")
        .replace(":turn_id", "1")
}

/// A request's test runs are read by the run (`WHERE run_id = tr.id`), each
/// run's cases from its own capture. Joined to the whole `v_test_case` view
/// SQLite materializes it first: every test case of every capture ever
/// recorded, as JSON parsed and expanded on each turn's end, and the query
/// timed out at 5 s.
#[tokio::test(flavor = "multi_thread")]
async fn the_input_reads_each_runs_cases_from_its_own_capture() {
    let f = crate::test_fixtures::services_with_thread().await;
    let lines = plan(&f.svc, &input()).await;
    let bad: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("MATERIALIZE v_test_case") || l.contains("AUTOMATIC"))
        .collect();
    assert!(bad.is_empty(), "{bad:?}:\n{}", lines.join("\n"));
}
