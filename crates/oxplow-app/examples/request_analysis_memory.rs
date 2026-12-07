//! What one request's analysis costs in time and memory on a REAL database
//! copy: the asset recomputes a request's metric deltas and observations
//! when a run lands in its turns (a test run's `tests` capture), and the
//! daemon's memory jumps by gigabytes then.
//!
//! Run against a copy, never the live file:
//!     sqlite3 "$(cargo run -q -p oxplow-dev -- state path)/local.sqlite" "VACUUM INTO '/tmp/ra.sqlite'"
//!     cargo run -p oxplow-app --example request_analysis_memory -- /tmp/ra.sqlite [requests]
//!
//! It analyses the most recent requests whose turns made a `tests`
//! capture, and prints per step the time, the RSS after it and the
//! process's peak RSS so far.

// Dev-only measurement tool — `unwrap()` is fine here.
#![allow(clippy::unwrap_used)]

use std::time::Instant;

use oxplow_db::Database;

/// Counts every byte allocated. With `ALLOC_SITES=1` it also samples one
/// call stack per [`counting::SAMPLE`] bytes allocated (byte-weighted, so a
/// site's share of the samples is its share of the bytes) and groups them by
/// the oxplow source lines on the stack. Only steps after `services` are
/// sampled.
mod counting {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Mutex;

    pub static TOTAL: AtomicU64 = AtomicU64::new(0);
    pub static SAMPLING: AtomicBool = AtomicBool::new(false);
    static SITES: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
    pub const SAMPLE: u64 = 4 * 1024 * 1024;

    thread_local! {
        static IN_HOOK: Cell<bool> = const { Cell::new(false) };
    }

    pub struct Counting;

    fn note(size: usize) {
        let before = TOTAL.fetch_add(size as u64, Ordering::Relaxed);
        if before / SAMPLE == (before + size as u64) / SAMPLE || !SAMPLING.load(Ordering::Relaxed) {
            return;
        }
        if IN_HOOK.with(|h| h.replace(true)) {
            return;
        }
        let bt = std::backtrace::Backtrace::force_capture().to_string();
        let frames: Vec<String> = bt
            .lines()
            .map(str::trim)
            .filter(|l| {
                l.starts_with("at ") && l.contains("/crates/oxplow-") && !l.contains("/examples/")
            })
            .map(|l| l.rsplit("/crates/").next().unwrap_or(l).to_string())
            .take(4)
            .collect();
        let key = frames.join(" < ");
        if let Ok(mut g) = SITES.lock() {
            *g.get_or_insert_with(HashMap::new).entry(key).or_default() += SAMPLE;
        }
        IN_HOOK.with(|h| h.set(false));
    }

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            note(layout.size());
            // SAFETY: forwarded unchanged to the system allocator.
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: forwarded unchanged to the system allocator.
            unsafe { System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            note(new_size);
            // SAFETY: forwarded unchanged to the system allocator.
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    pub fn total_mb() -> u64 {
        TOTAL.load(Ordering::Relaxed) / 1024 / 1024
    }

    pub fn report() {
        let g = SITES.lock().unwrap();
        let Some(map) = g.as_ref() else { return };
        let mut rows: Vec<_> = map.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1));
        eprintln!(
            "-- bytes allocated by site (sampled every {} MB)",
            SAMPLE / 1024 / 1024
        );
        for (k, bytes) in rows.into_iter().take(25) {
            eprintln!("{:>6} MB  {k}", bytes / 1024 / 1024);
        }
    }
}

#[global_allocator]
static ALLOC: counting::Counting = counting::Counting;

fn rss_mb() -> u64 {
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .unwrap_or(0)
        / 1024
}

fn peak_mb() -> u64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: getrusage writes into the struct we own.
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    // Bytes on macOS, kilobytes on Linux.
    let max = usage.ru_maxrss as u64;
    if cfg!(target_os = "macos") {
        max / 1024 / 1024
    } else {
        max / 1024
    }
}

fn line(step: &str, t: Instant) {
    eprintln!(
        "{step:<40} {:>7} ms   rss {:>6} MB   peak {:>6} MB   allocated so far {:>7} MB",
        t.elapsed().as_millis(),
        rss_mb(),
        peak_mb(),
        counting::total_mb()
    );
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args
        .get(1)
        .expect("usage: request_analysis_memory <path to a DB COPY> [requests]");
    let count: usize = args.get(2).map(|n| n.parse().unwrap()).unwrap_or(3);
    // A throwaway project: a git repository of its own, so nothing is
    // written beside the real checkout.
    let project = tempfile::tempdir().unwrap();
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(project.path())
        .status()
        .unwrap();
    let t = Instant::now();
    let db = Database::open(path).expect("open the db copy");
    let svc = oxplow_app::Services::on_machine_with_database(
        project.path(),
        project.path().join("global"),
        std::sync::Arc::new(oxplow_ai::secrets::MemorySecrets::default()),
        oxplow_app::providers::host::process_env(),
        db.clone(),
    )
    .await
    .unwrap();
    line("services", t);
    if std::env::var_os("ALLOC_SITES").is_some() {
        counting::SAMPLING.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    let requests: Vec<(i64, i64)> = db
        .read(move |tx| {
            let mut st = tx
                .prepare(
                    "SELECT t.request_id, th.stream_id, max(c.captured_at) AS at
                       FROM metric_capture c
                       JOIN agent_turn t ON t.id = c.turn_id
                       JOIN threads th ON th.id = t.thread_id
                      WHERE c.producer = 'tests' AND t.request_id IS NOT NULL
                      GROUP BY 1, 2 ORDER BY at DESC LIMIT ?1",
                )
                .map_err(oxplow_db::map_sql_err)?;
            let rows = st
                .query_map([count as i64], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(oxplow_db::map_sql_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(oxplow_db::map_sql_err)?;
            Ok(rows)
        })
        .await
        .unwrap();

    for (request, stream) in requests {
        eprintln!("-- request {request} on stream {stream}");
        let t = Instant::now();
        let Some((window, _)) = oxplow_app::collection::request_window(&svc, request, stream)
            .await
            .unwrap()
        else {
            eprintln!("   no window");
            continue;
        };
        line("window", t);
        let t = Instant::now();
        let deltas = svc.collection.metric_deltas(&window).await;
        line(&format!("metric_deltas ({} rows)", deltas.len()), t);
        let t = Instant::now();
        let observations = svc.collection.observations(&window, None).await;
        line(&format!("observations ({} rows)", observations.len()), t);
    }
    counting::report();
    // Hold the process so a heap tool (`malloc_history`, `heap`) can read
    // what is still allocated.
    if let Ok(secs) = std::env::var("HOLD_SECS") {
        eprintln!("holding {secs} s, pid {}", std::process::id());
        std::thread::sleep(std::time::Duration::from_secs(secs.parse().unwrap()));
    }
}
