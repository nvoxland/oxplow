//! Entity metrics: metrics computed over a semantic-layer view
//! (`v_thread`, an extension's `v_*`, …) instead of a measure's facts, sliced by
//! entity dimensions (a SQL expression over the same view, with an optional
//! join).
//!
//! Two kinds:
//! - an **event** metric has a `time` expression: rows bucket by when they
//!   happened and the series is computed live (this module);
//! - a **state** metric has none: its current value is captured as a fact on
//!   a synthesized measure (the `entity-metric` producer in
//!   `metrics_service`), so its history reads through the fact path. Only its
//!   grouped reads come from here, as the current value per group.
//!
//! Everything aggregates in SQL — one row per (bucket, group) comes back, never
//! the entity's rows — so the semantic layer's row cap can't truncate a
//! metric. Median / p90 use a `ROW_NUMBER()` window (p90 is nearest-rank).
//! Queries run through [`SemanticLayer`], so they're read-only by
//! construction. The metric's `where` / `time` / `value` are evaluated over
//! its view alone (aliased `e`); only a dimension's `expr` sees its `join`. See `.context/metrics.md`.

use oxplow_config::{EntityDimensionSpec, EntitySpec};
use oxplow_db::{Dimension, MetricSpec, SqlCell};
use oxplow_domain::{DomainError, Timestamp};

use crate::metric_bucket::TimeBucket;
use crate::metric_engine::{SeriesPoint, TimeWindow};

/// The entity half of a stored spec, if it is an entity metric.
pub fn entity_of(spec: &MetricSpec) -> Option<EntitySpec> {
    serde_json::from_str(spec.entity_json.as_deref()?).ok()
}

/// The entity half of a stored dimension, if it is an entity dimension.
pub fn entity_dim_of(d: &Dimension) -> Option<EntityDimensionSpec> {
    serde_json::from_str(d.entity_json.as_deref()?).ok()
}

/// Whether an aggregation adds up across buckets (so a missing bucket is a
/// real zero, and a headline is the total).
pub fn additive(aggregation: &str) -> bool {
    matches!(aggregation, "count" | "count_distinct" | "sum")
}

/// Whether an aggregation's buckets add up to the whole range's value.
/// A distinct count doesn't: something seen on two days counts once.
pub fn sums_across_buckets(aggregation: &str) -> bool {
    matches!(aggregation, "count" | "sum")
}

/// One aggregate read over an entity.
pub struct EntityRead<'a> {
    pub spec: &'a EntitySpec,
    pub dim: Option<&'a EntityDimensionSpec>,
    pub bucket: Option<TimeBucket>,
    pub window: Option<TimeWindow>,
}

/// The SQL for a read: columns `b` (bucket start date or NULL), `g` (group or
/// NULL), `value`, `n` (rows aggregated), ordered by bucket then group.
pub fn build_sql(read: &EntityRead) -> (String, Vec<(String, SqlCell)>) {
    let s = read.spec;
    let time = s.time.as_deref();
    let bucket = match (read.bucket, time) {
        (Some(TimeBucket::Day), Some(t)) => format!("date({t})"),
        (Some(TimeBucket::Week), Some(t)) => format!("date({t}, '-6 days', 'weekday 1')"),
        (Some(TimeBucket::Month), Some(t)) => format!("date({t}, 'start of month')"),
        _ => "NULL".into(),
    };
    let group = read
        .dim
        .map(|d| format!("({})", d.expr))
        .unwrap_or_else(|| "NULL".into());
    let value = s
        .value
        .as_deref()
        .map(|v| format!("({v})"))
        .unwrap_or_else(|| "1".into());
    let join = read.dim.and_then(|d| d.join.as_deref()).unwrap_or("");
    let mut conds = vec![s
        .where_
        .as_deref()
        .map(|w| format!("({w})"))
        .unwrap_or_else(|| "1".into())];
    let mut params = Vec::new();
    if let Some(t) = time {
        // An event read covers the rows that happened, bucketed or not.
        conds.push(format!("({t}) IS NOT NULL"));
        if let Some(w) = read.window {
            let text = |ts: Timestamp| {
                SqlCell::Text(
                    serde_json::to_value(ts)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_default(),
                )
            };
            if let Some(from) = w.from {
                conds.push(format!("julianday({t}) >= julianday(:from)"));
                params.push(("from".to_string(), text(from)));
            }
            if let Some(to) = w.to {
                conds.push(format!("julianday({t}) <= julianday(:to)"));
                params.push(("to".to_string(), text(to)));
            }
        }
    }
    // The metric's own fragments see only its view; the dimension's join
    // applies outside, so a bare column in `where` can't turn ambiguous.
    let base = format!(
        "SELECT e.__b AS b, {group} AS g, e.__v AS v
         FROM (SELECT e.*, {bucket} AS __b, {value} AS __v FROM {view} e WHERE {conds}) e {join}",
        view = s.view,
        conds = conds.join(" AND ")
    );
    let pick = match s.aggregation.as_str() {
        "median" => Some("rn IN ((cnt + 1) / 2, (cnt + 2) / 2)"),
        "p90" => Some("rn = (9 * cnt + 9) / 10"),
        _ => None,
    };
    let sql = match pick {
        Some(cond) => format!(
            "WITH base AS ({base}), ranked AS (
               SELECT b, g, v,
                      ROW_NUMBER() OVER (PARTITION BY b, g ORDER BY v) AS rn,
                      COUNT(*) OVER (PARTITION BY b, g) AS cnt
               FROM base WHERE v IS NOT NULL)
             SELECT b, g, AVG(v) AS value, MAX(cnt) AS n FROM ranked WHERE {cond}
             GROUP BY b, g ORDER BY b, g"
        ),
        None => {
            let agg = match s.aggregation.as_str() {
                "count_distinct" => "COUNT(DISTINCT v)",
                "sum" => "TOTAL(v)",
                "avg" => "AVG(v)",
                "min" => "MIN(v)",
                "max" => "MAX(v)",
                _ => "COUNT(*)",
            };
            format!(
                "WITH base AS ({base})
                 SELECT b, g, {agg} AS value, COUNT(*) AS n FROM base
                 GROUP BY b, g ORDER BY b, g"
            )
        }
    };
    (sql, params)
}

/// Check that a metric (and optionally a dimension over it) compiles against
/// the current schema, without running it; what it would read.
pub async fn check(
    layer: &crate::sql_gateway::SqlGateway,
    spec: &EntitySpec,
    dim: Option<&EntityDimensionSpec>,
) -> Result<oxplow_db::Reads, DomainError> {
    let (sql, _) = build_sql(&EntityRead {
        spec,
        dim,
        bucket: spec.time.as_ref().map(|_| TimeBucket::Day),
        window: None,
    });
    layer.check(&sql).await
}

/// One aggregated row of a read.
#[derive(Debug, Clone, PartialEq)]
pub struct EntityRow {
    pub bucket: Option<String>,
    pub group: Option<String>,
    pub value: Option<f64>,
    pub rows: i64,
}

fn text(c: &SqlCell) -> Option<String> {
    match c {
        SqlCell::Null(()) => None,
        SqlCell::Text(s) => Some(s.clone()),
        SqlCell::Int(i) => Some(i.to_string()),
        SqlCell::Real(r) => Some(r.to_string()),
        SqlCell::Bool(b) => Some(b.to_string()),
    }
}

fn number(c: &SqlCell) -> Option<f64> {
    match c {
        SqlCell::Int(i) => Some(*i as f64),
        SqlCell::Real(r) => Some(*r),
        SqlCell::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

/// Run a read. One row comes back per (bucket, group); past the row cap
/// the newest ones would be lost, so that's an error rather than a short
/// answer.
pub async fn run(
    layer: &crate::sql_gateway::SqlGateway,
    read: &EntityRead<'_>,
) -> Result<Vec<EntityRow>, DomainError> {
    let (sql, params) = build_sql(read);
    let cap = oxplow_db::semantic_layer::MAX_ROW_LIMIT;
    let out = layer
        .run(
            oxplow_db::SqlQuery::new(&sql)
                .named(params)
                .limit(Some(cap)),
        )
        .await?;
    if out.truncated {
        return Err(DomainError::Invalid(format!(
            "this read has more than {cap} rows (buckets × groups); use a coarser bucket, a narrower window or a dimension with fewer values"
        )));
    }
    Ok(out
        .rows
        .iter()
        .map(|r| EntityRow {
            bucket: text(&r[0]),
            group: text(&r[1]),
            value: number(&r[2]),
            rows: number(&r[3]).unwrap_or(0.0) as i64,
        })
        .collect())
}

fn day_start(date: &str) -> Option<Timestamp> {
    serde_json::from_value(serde_json::Value::String(format!("{date}T00:00:00Z"))).ok()
}

/// The next bucket start after `at`.
fn next_bucket(at: Timestamp, bucket: TimeBucket) -> Timestamp {
    let date = at.0.date();
    let next = match bucket {
        TimeBucket::Day => date.next_day().unwrap_or(date),
        TimeBucket::Week => date + time::Duration::days(7),
        TimeBucket::Month => {
            let (y, m) = (date.year(), date.month());
            let (y, m) = if m == time::Month::December {
                (y + 1, m.next())
            } else {
                (y, m.next())
            };
            time::Date::from_calendar_date(y, m, 1).unwrap_or(date)
        }
    };
    Timestamp(next.midnight().assume_utc())
}

/// An event metric's series: one point per bucket (and group). An ungrouped
/// additive series (count / sum) is zero-filled across the window (one with no
/// end runs to now), or across the span it covers when unwindowed, so a quiet day reads 0 rather than
/// vanishing.
pub async fn series(
    layer: &crate::sql_gateway::SqlGateway,
    spec: &EntitySpec,
    dim: Option<&EntityDimensionSpec>,
    bucket: TimeBucket,
    window: Option<TimeWindow>,
) -> Result<Vec<SeriesPoint>, DomainError> {
    let rows = run(
        layer,
        &EntityRead {
            spec,
            dim,
            bucket: Some(bucket),
            window,
        },
    )
    .await?;
    let mut points: Vec<SeriesPoint> = rows
        .into_iter()
        // Rows with nothing to average (or order) make no point, never a 0.
        .filter_map(|r| Some(point(day_start(r.bucket.as_deref()?)?, r.value?, r.group)))
        .collect();
    if dim.is_none() && additive(&spec.aggregation) {
        let first = window
            .and_then(|w| w.from)
            .map(|f| bucket.start_of(f))
            .or_else(|| points.first().map(|p| p.captured_at));
        let last = window
            .and_then(|w| w.to.or_else(|| w.from.map(|_| Timestamp::now())))
            .map(|t| bucket.start_of(t))
            .or_else(|| points.last().map(|p| p.captured_at));
        if let (Some(mut at), Some(last)) = (first, last) {
            let mut filled = Vec::new();
            let mut have = points.into_iter().peekable();
            while at <= last {
                match have.peek() {
                    Some(p) if p.captured_at == at => filled.push(have.next().expect("peeked")),
                    _ => filled.push(point(at, 0.0, None)),
                }
                at = next_bucket(at, bucket);
            }
            filled.extend(have);
            points = filled;
        }
    }
    Ok(points)
}

/// An event metric's headline for its (ungrouped) `series` over the whole
/// range: one aggregate over every row for an additive metric (so a
/// distinct count isn't summed across buckets), else the latest bucket.
/// `None` when the series is empty.
pub async fn headline(
    layer: &crate::sql_gateway::SqlGateway,
    spec: &EntitySpec,
    series: &[SeriesPoint],
) -> Result<Option<f64>, DomainError> {
    if series.is_empty() {
        return Ok(None);
    }
    if !additive(&spec.aggregation) {
        return Ok(series.last().map(|p| p.value));
    }
    let rows = run(
        layer,
        &EntityRead {
            spec,
            dim: None,
            bucket: None,
            window: None,
        },
    )
    .await?;
    Ok(Some(rows.first().and_then(|r| r.value).unwrap_or(0.0)))
}

fn point(at: Timestamp, value: f64, group: Option<String>) -> SeriesPoint {
    SeriesPoint {
        capture_id: 0,
        captured_at: at,
        value,
        numerator: None,
        denominator: None,
        group,
        branch: None,
        provenance: Some("observed".into()),
        vcs_rev: None,
        source: Some("entity".into()),
    }
}

/// The value right now (a state metric's capture), or per group.
pub async fn current(
    layer: &crate::sql_gateway::SqlGateway,
    spec: &EntitySpec,
    dim: Option<&EntityDimensionSpec>,
) -> Result<Vec<EntityRow>, DomainError> {
    // A state read ignores `time`: it's the whole entity as it stands.
    let state = EntitySpec {
        time: None,
        ..spec.clone()
    };
    run(
        layer,
        &EntityRead {
            spec: &state,
            dim,
            bucket: None,
            window: None,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxplow_db::Database;

    async fn layer() -> crate::sql_gateway::SqlGateway {
        crate::sql_gateway::SqlGateway::new(seeded_db().await)
    }

    async fn seeded_db() -> Database {
        let db = Database::in_memory();
        db.transaction(|c| {
            c.execute_batch(
                "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
                   VALUES (1, 'primary', 'p', 'main', 'refs/heads/main', 'local', '/r', '2026-01-01', '2026-01-01');
                 -- Threads as the rows to measure: three closed on known days, with
                 -- a colour (the dimension) and an order (the number to aggregate).
                 INSERT INTO threads (id, stream_id, title, created_at, updated_at, closed_at, mark, sort_index) VALUES
                   (1, 1, 'a', '2026-09-01T00:00:00Z', '2026-09-01T00:00:00Z', '2026-09-21T09:00:00Z', 'red', 10),
                   (2, 1, 'b', '2026-09-01T00:00:00Z', '2026-09-01T00:00:00Z', '2026-09-21T17:30:00Z', 'green', 20),
                   (3, 1, 'c', '2026-09-01T00:00:00Z', '2026-09-01T00:00:00Z', '2026-09-23T12:00:00Z', 'red', 30),
                   (4, 1, 'd', '2026-09-01T00:00:00Z', '2026-09-01T00:00:00Z', NULL, 'red', 40),
                   (5, 1, 'e', '2026-09-01T00:00:00Z', '2026-09-01T00:00:00Z', NULL, 'amber', 50);",
            )
            .map_err(|e| DomainError::Invalid(e.to_string()))
        })
        .await
        .unwrap();
        db
    }

    fn done() -> EntitySpec {
        EntitySpec {
            view: "v_thread".into(),
            where_: Some("closed_at IS NOT NULL".into()),
            time: Some("closed_at".into()),
            value: None,
            aggregation: "count".into(),
        }
    }

    fn priority() -> EntityDimensionSpec {
        EntityDimensionSpec {
            view: "v_thread".into(),
            expr: "e.mark".into(),
            join: None,
        }
    }

    fn day(p: &SeriesPoint) -> String {
        serde_json::to_value(p.captured_at)
            .unwrap()
            .as_str()
            .unwrap()[..10]
            .to_string()
    }

    /// Rows with no value to average are no data, never 0.
    #[tokio::test]
    async fn a_bucket_whose_rows_have_no_value_has_no_point() {
        let l = layer().await;
        for aggregation in ["avg", "min", "max", "median"] {
            let spec = EntitySpec {
                value: Some("CASE WHEN title = 'c' THEN NULL ELSE 5 END".into()),
                aggregation: aggregation.into(),
                ..done()
            };
            let s = series(&l, &spec, None, TimeBucket::Day, None)
                .await
                .unwrap();
            let got: Vec<_> = s.iter().map(|p| (day(p), p.value)).collect();
            assert_eq!(got, vec![("2026-09-21".to_string(), 5.0)], "{aggregation}");
            assert_eq!(headline(&l, &spec, &s).await.unwrap(), Some(5.0));
        }
    }

    #[tokio::test]
    async fn an_event_metric_counts_per_day_and_zero_fills_quiet_days() {
        let l = layer().await;
        let s = series(&l, &done(), None, TimeBucket::Day, None)
            .await
            .unwrap();
        let got: Vec<_> = s.iter().map(|p| (day(p), p.value)).collect();
        assert_eq!(
            got,
            vec![
                ("2026-09-21".to_string(), 2.0),
                ("2026-09-22".to_string(), 0.0),
                ("2026-09-23".to_string(), 1.0)
            ]
        );
        let weekly = series(&l, &done(), None, TimeBucket::Week, None)
            .await
            .unwrap();
        assert_eq!(
            weekly.iter().map(|p| (day(p), p.value)).collect::<Vec<_>>(),
            vec![("2026-09-21".to_string(), 3.0)]
        );
        // A window bounds the rows and the fill.
        let w = TimeWindow {
            from: Some(serde_json::from_str("\"2026-09-22T00:00:00Z\"").unwrap()),
            to: Some(serde_json::from_str("\"2026-09-24T12:00:00Z\"").unwrap()),
        };
        let windowed = series(&l, &done(), None, TimeBucket::Day, Some(w))
            .await
            .unwrap();
        assert_eq!(
            windowed
                .iter()
                .map(|p| (day(p), p.value))
                .collect::<Vec<_>>(),
            vec![
                ("2026-09-22".to_string(), 0.0),
                ("2026-09-23".to_string(), 1.0),
                ("2026-09-24".to_string(), 0.0)
            ]
        );
    }

    /// "Since …" runs to now: what went quiet reads 0 up to today.
    #[tokio::test]
    async fn a_window_with_no_end_is_filled_to_today() {
        let l = layer().await;
        let w = TimeWindow {
            from: Some(serde_json::from_str("\"2026-09-22T00:00:00Z\"").unwrap()),
            to: None,
        };
        let s = series(&l, &done(), None, TimeBucket::Day, Some(w))
            .await
            .unwrap();
        assert_eq!(day(&s[0]), "2026-09-22");
        let last = s.last().unwrap();
        let today = TimeBucket::Day.start_of(Timestamp::now());
        assert_eq!((last.captured_at, last.value), (today, 0.0));
    }

    #[tokio::test]
    async fn grouped_by_an_entity_dimension() {
        let l = layer().await;
        let s = series(&l, &done(), Some(&priority()), TimeBucket::Day, None)
            .await
            .unwrap();
        let got: Vec<_> = s
            .iter()
            .map(|p| (day(p), p.group.clone().unwrap(), p.value))
            .collect();
        assert_eq!(
            got,
            vec![
                ("2026-09-21".to_string(), "green".to_string(), 1.0),
                ("2026-09-21".to_string(), "red".to_string(), 1.0),
                ("2026-09-23".to_string(), "red".to_string(), 1.0)
            ]
        );
        // With a join: the dimension may read another view.
        let by_thread = EntityDimensionSpec {
            view: "v_thread".into(),
            expr: "s.title".into(),
            join: Some("LEFT JOIN v_stream s ON s.id = e.stream_id".into()),
        };
        let rows = current(&l, &done(), Some(&by_thread)).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].group.as_deref(), rows[0].value, rows[0].rows),
            (Some("p"), Some(3.0), 3)
        );
    }

    #[tokio::test]
    async fn state_values_and_order_statistics() {
        let l = layer().await;
        let open = EntitySpec {
            where_: Some("closed_at IS NULL".into()),
            time: None,
            ..done()
        };
        let now = current(&l, &open, None).await.unwrap();
        assert_eq!(now[0].value, Some(2.0));
        let stat = |agg: &str| EntitySpec {
            where_: None,
            value: Some("e.sort_index".into()),
            aggregation: agg.into(),
            ..done()
        };
        let one = |agg: &'static str| {
            let l = l.clone();
            async move {
                current(&l, &stat(agg), None).await.unwrap()[0]
                    .value
                    .unwrap()
            }
        };
        // order 10..50: median 30, nearest-rank p90 of 5 = 5th = 50.
        assert_eq!(one("median").await, 30.0);
        assert_eq!(one("p90").await, 50.0);
        assert_eq!(one("sum").await, 150.0);
        assert_eq!(one("avg").await, 30.0);
        let by_prio = current(&l, &stat("count_distinct"), Some(&priority()))
            .await
            .unwrap();
        let high = by_prio
            .iter()
            .find(|r| r.group.as_deref() == Some("red"))
            .unwrap();
        assert_eq!(high.value, Some(3.0));
    }

    /// A distinct count doesn't add across buckets: the headline is one
    /// count over the whole range, not the sum of the daily ones.
    #[tokio::test]
    async fn a_distinct_headline_counts_across_the_range() {
        let l = layer().await;
        let prios = EntitySpec {
            value: Some("e.mark".into()),
            aggregation: "count_distinct".into(),
            ..done()
        };
        let s = series(&l, &prios, None, TimeBucket::Day, None)
            .await
            .unwrap();
        // 09-21 {red, green}, 09-22 none, 09-23 {red}.
        assert_eq!(
            s.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![2.0, 0.0, 1.0]
        );
        assert_eq!(headline(&l, &prios, &s).await.unwrap(), Some(2.0));
        let count = series(&l, &done(), None, TimeBucket::Day, None)
            .await
            .unwrap();
        assert_eq!(headline(&l, &done(), &count).await.unwrap(), Some(3.0));
        let latest = EntitySpec {
            value: Some("e.sort_index".into()),
            aggregation: "max".into(),
            ..done()
        };
        let s = series(&l, &latest, None, TimeBucket::Day, None)
            .await
            .unwrap();
        assert_eq!(headline(&l, &latest, &s).await.unwrap(), Some(30.0));
        assert_eq!(headline(&l, &prios, &[]).await.unwrap(), None);
    }

    /// Past the row cap a read would lose its newest buckets; it errors
    /// instead.
    #[tokio::test]
    async fn a_read_past_the_row_cap_errors() {
        let db = seeded_db().await;
        let l = crate::sql_gateway::SqlGateway::new(db.clone());
        let by_id = EntityDimensionSpec {
            view: "v_thread".into(),
            expr: "e.uri".into(),
            join: None,
        };
        db.transaction(|c| {
            c.execute_batch(
                "WITH RECURSIVE n(i) AS (SELECT 100 UNION ALL SELECT i + 1 FROM n WHERE i < 10100)
                 INSERT INTO threads (id, stream_id, title, created_at, updated_at, sort_index)
                 SELECT i, 1, 't', '2026-09-01T00:00:00Z', '2026-09-01T00:00:00Z', i FROM n;",
            )
            .map_err(|e| DomainError::Invalid(e.to_string()))
        })
        .await
        .unwrap();
        let all = EntitySpec {
            where_: None,
            time: None,
            ..done()
        };
        let err = current(&l, &all, Some(&by_id)).await.unwrap_err();
        assert!(err.to_string().contains("rows"), "{err}");
    }

    #[tokio::test]
    async fn a_bad_fragment_is_caught_without_running() {
        let l = layer().await;
        check(&l, &done(), Some(&priority())).await.unwrap();
        let bad = EntitySpec {
            where_: Some("no_such_column = 1".into()),
            ..done()
        };
        assert!(check(&l, &bad, None).await.is_err());
    }
}
