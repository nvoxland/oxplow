//! Cube-vs-facts equivalence on a REAL database copy.
//!
//! For every spec in the catalog: take the fact-served series (the oracle),
//! build the cube, re-read, and demand exact equality. Each base spec is also
//! probed through `cube_series` directly, so a read that silently DECLINED
//! cannot pass vacuously as "equal because both sides were fact-served" —
//! the trap, and the reason the oracle must be taken BEFORE the build.
//!
//! Run against a consistent copy, never the live file (second arg = the repo
//! the DB describes, for the ancestry resolver; defaults to the cwd):
//!     sqlite3 "$(cargo run -q -p oxplow-dev -- state path)/local.sqlite" "VACUUM INTO '/tmp/cube-eq.sqlite'"
//!     cargo run -p oxplow-app --example cube_equivalence --release -- /tmp/cube-eq.sqlite
//!
//! Opening the copy migrates it — the migrations clear the cube, so the oracle
//! pass on a fresh copy is genuinely fact-served. The empty-cube assert below
//! catches a re-used (already built) copy.

// Dev-only verification tool — `unwrap()` is fine here, so relax the
// workspace `unwrap_used` guardrail for this example.
#![allow(clippy::unwrap_used)]

use std::time::Instant;

use oxplow_app::metric_cube::{cube_series, MetricCubeBuilder};
use oxplow_app::metric_engine::{parse_capture_scope, spec_aggregation, spec_filter, MetricEngine};
use oxplow_app::metric_visibility::VisibilityResolver;
use oxplow_db::{Database, SqliteFactStore};

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: cube_equivalence <path to a DB COPY> [repo dir]");
    let repo_dir = std::env::args()
        .nth(2)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().expect("cwd"));
    let db = Database::open(&path).expect("open db copy (migrates it, incl. the cube clears)");
    let facts = SqliteFactStore::new(db.clone());
    // Mirror production wiring exactly: the SAME resolver on the engine and
    // the builder — anything else verifies a configuration the app
    // never runs.
    let resolver = std::sync::Arc::new(VisibilityResolver::new(
        oxplow_db::SqliteSnapshotStore::new(db),
        oxplow_domain::vcs::Vcs::revision_graph(
            &oxplow_app::vcs::GitProvider::default(),
            &repo_dir,
        ),
    ));
    let engine = MetricEngine::new(facts.clone()).with_visibility(resolver.clone());
    // The cube pass reads through its own engine, so nothing the oracle
    // pass left in an engine's memory can pass for the cube's speed.
    let cube_engine = MetricEngine::new(facts.clone()).with_visibility(resolver.clone());
    let builder = MetricCubeBuilder::new(facts.clone()).with_visibility(resolver);

    let measures = facts.list_measures().await.unwrap();
    for m in &measures {
        assert!(
            facts
                .cube_rows_for_measure(m.id, None)
                .await
                .unwrap()
                .is_empty(),
            "cube already built for `{}` — the oracle below would just be the cube \
             confirming itself; start from a fresh pre-build copy",
            m.key
        );
    }

    // Entity metrics read the project's datasets (an extension's, which a
    // bare database open doesn't have), not facts: the cube has no part in them.
    let specs: Vec<_> = facts
        .list_specs()
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.entity_json.is_none())
        .collect();
    eprintln!("{} specs over {} measures", specs.len(), measures.len());

    // The ORACLE: every spec fact-served, timed.
    let t = Instant::now();
    let mut oracles = Vec::new();
    let mut fact_times = Vec::new();
    for s in &specs {
        let one = Instant::now();
        oracles.push(engine.series_for_spec(s, None).await.unwrap());
        fact_times.push(one.elapsed().as_secs_f64() * 1000.0);
    }
    let fact_ms = t.elapsed().as_millis();
    eprintln!("FACT : {} specs in {fact_ms} ms", specs.len());

    let t = Instant::now();
    let folded = builder.build_all().await;
    eprintln!(
        "BUILD: {folded} captures folded in {} ms",
        t.elapsed().as_millis()
    );
    assert!(
        folded > 0,
        "the build folded nothing — nothing was verified"
    );

    // The CUBE pass: same reads, and per-spec, did the cube actually answer?
    let t = Instant::now();
    let mut diverged: Vec<String> = Vec::new();
    let mut served = 0usize;
    let mut declined: Vec<String> = Vec::new();
    let mut cube_times = Vec::new();
    for (s, oracle) in specs.iter().zip(&oracles) {
        let one = Instant::now();
        let read = cube_engine.series_for_spec(s, None).await.unwrap();
        cube_times.push(one.elapsed().as_secs_f64() * 1000.0);
        if &read != oracle {
            diverged.push(s.key.clone());
        }
        // Probe the navigation decision for BASE specs (a formula spec reads
        // through its inputs, which are themselves probed here).
        let Some(measure_key) = s.source_measure.as_deref() else {
            continue;
        };
        let Some(measure) = facts.get_measure(measure_key).await.unwrap() else {
            continue;
        };
        let scope = parse_capture_scope(measure_key, &measure.capture_scope).unwrap();
        let agg = spec_aggregation(s).unwrap();
        let filter = spec_filter(s).unwrap();
        match cube_series(&facts, &measure, scope, agg, &filter, None, None, None)
            .await
            .unwrap()
        {
            Some(_) => served += 1,
            None => declined.push(format!("{} ({})", s.key, s.aggregation)),
        }
    }
    let cube_ms = t.elapsed().as_millis();
    eprintln!("CUBE : {} specs in {cube_ms} ms", specs.len());
    eprintln!(
        "        {served} cube-served, {} declined to facts:",
        declined.len()
    );
    for d in &declined {
        eprintln!("        - {d}");
    }

    // Per spec, slowest fact read first: fact-served ms, cube pass ms.
    let mut rows: Vec<(&str, f64, f64)> = specs
        .iter()
        .zip(fact_times.iter().zip(&cube_times))
        .map(|(s, (f, c))| (s.key.as_str(), *f, *c))
        .collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1));
    eprintln!("SPEC : fact ms -> cube ms");
    for (key, f, c) in &rows {
        eprintln!("        {key}: {f:.1} -> {c:.1}");
    }

    assert!(
        diverged.is_empty(),
        "cube-served series DIVERGED from the fact oracle: {diverged:?}"
    );
    eprintln!(
        "OK   : all {} series identical; read time {fact_ms} ms -> {cube_ms} ms",
        specs.len()
    );
}
