use super::*;

/// `observe: { <kind>: { .. } }`: a fact oxplow only learns from what
/// happens around it, made through the API core makes it with.
///
/// - `event: { type, v?, payload, subject?, anchors? }`: an event logged
///   and delivered, the extension's effects reacting.
/// - `commit: { sha, at?, subject, files?, .. }`: a commit the indexer read
///   (a file's `blob` links it to the requests that left the file so).
/// - `change: { kind?, target, files?, functions? }`: a change's analysis,
///   as the change analysis stores it (`kind` is `commit` by default).
/// - `test_run: { turn, at?, cases?: [{ name, status, suite?, classname? }], asserted_failed? }`:
///   a test run a turn made, as a run recorder writes it.
/// - `snapshot: { trigger?, elapsed_ms?, budget_ms?, revision?, branch?, files?: [{ path, hash, blob? }] }` (a `turn_end` take is the latest turn's):
///   one take in the stream's snapshot log.
/// - `diagnostics: { path, language?, items?: [{ severity, message, line?, col?, source?, code? }] }`:
///   what a language server reported for a file.
/// - `symbols: { path, language?, items?: [{ name, kind, id?, container?, signature?, line?, col? }] }`:
///   the definitions the index read from a file at a snapshot of it.
/// - `run: { extension, contribution, kind?, outcome?, days_ago?, cpu_ms?, ai_calls?, error?, live?, caused_by? }`:
///   a run of an extension's code, as the host records it (`caused_by`: the
///   latest logged event of that type caused it).
/// - `health: { namespace, contribution, kind?, disable }`: a contribution
///   disabled after failures, with the reason.
/// - `token_usage: { thread?, session?, model?, prompt?, input_tokens?,
///   output_tokens?, cache_creation_input_tokens?, cache_read_input_tokens?, turn? }`:
///   the tokens a turn spent.
/// - `hint: { hint, evaluated?, thread? }`: a hint's query ran that many times.
/// - `nudge: { kind, message, thread?, audience?, delivered? }`: a
///   nudge a hint raised.
/// - `analysis: { turn, findings?: [{ path, line?, column?, severity, rule?, message }] }`:
///   an analyzer run in the turn, recorded as a run with a parsed report is
///   (`Collection::record_static_analysis`): the request's static-analysis
///   observation is the latest run's.
/// - `analyze: { kind: working | commit | …, sha?, streamId? }`: a change
///   analyzed now (`change_analysis::ensure_change`), so its files and
///   functions are there to read.
/// - `refs: { branches?, tags?, heads? }`: the branches, tags and stream
///   heads the git indexer read (each replaces what was stored).
/// - `visit: { page, kind?, label?, thread?, device?, duration_ms? }`: a page the person
///   opened, as the shell records it.
/// - `facts: { measure, producer?, items?: [{ value?, path?, line?, rule?, severity?, detail?, subject?, dims? }] }`:
///   what a collector found, recorded as one capture of the measure.
/// - `retention: { days }`: the log's retention sweep, run as it is `days`
///   from now: payloads past their keep are expired, envelopes stay.
/// - `detail_compaction: { keep }`: old run detail compacted, as the daily
///   pass does, keeping each producer's newest `keep` captures' whole.
/// - `turn: { prompt?, during?: [{ command, input?, as? }], tools?: [{ name, kind, paths?, root?, command?, detail?,
///   ok?, exit_code? }], write?: { path, body } | [{ path, body }], answer?, compactions?: n,
///   context?: { tokens, window? }, thread?, session?, subagent?, peer?, open? }`:
///   one turn on `thread` (thr1), in `session`, as
///   its harness's hooks report it — the prompt, each tool call, the file
///   the turn wrote (a snapshot of the worktree is taken after it), the
///   context compactions, and the turn's end with the agent's last message
///   and how full its context was (none with `open: true`: it is still
///   running). A tool's `root` (`local`, `home`, `agent:<id>`) makes its
///   `paths` absolute under that root's folder in the test's oxplow, as an
///   agent names a file outside its worktree.
pub(super) async fn observe(host: &Host, ext: &Extension, observed: &Value) -> Result<(), String> {
    let Some(map) = observed.as_object().filter(|m| m.len() == 1) else {
        return Err("name one kind — fix: `observe: { turn: { .. } }`".into());
    };
    let (kind, body) = map.iter().next().expect("one key");
    match kind.as_str() {
        "turn" => observe_turn(host, body).await,
        "event" => observe_event(host, ext, body).await,
        "commit" => observe_commit(host, body).await,
        "change" => observe_change(host, body).await,
        "test_run" => observe_test_run(host, body).await,
        "analysis" => observe_analysis(host, body).await,
        "snapshot" => observe_snapshot(host, body).await,
        "diagnostics" => observe_diagnostics(host, body).await,
        "symbols" => observe_symbols(host, body).await,
        "retention" => observe_retention(host, body).await,
        "detail_compaction" => observe_detail_compaction(host, body).await,
        "facts" => observe_facts(host, body).await,
        "visit" => observe_visit(host, body).await,
        "refs" => observe_refs(host, body).await,
        "analyze" => observe_analyze(host, body).await,
        "run" => Box::pin(observe_run(host, body)).await,
        "health" => observe_health(host, body).await,
        "token_usage" => observe_token_usage(host, body).await,
        "hint" => observe_hint(host, body).await,
        "nudge" => observe_nudge(host, body).await,
        "conversation" => observe_conversation(host, body).await,
        other => {
            return Err(format!(
                "`{other}` isn't a kind — fix: `turn`, `event`, `commit`, `change`, `test_run`, `analysis`, `snapshot`, `diagnostics`, `symbols`, `retention`, `detail_compaction`, `facts`, `visit`, `refs`, `analyze`, `run`, `health`, `token_usage`, `hint`, `nudge` or `conversation`"
            ))
        }
    }?;
    // What the log now holds reaches the datasets, as a command's events do;
    // a reaction's own events (a checkpoint, a policy's answer to it) are
    // heard in turn.
    host.settle().await;
    host.svc
        .event_pump
        .deliver_projections()
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `event: { type, v?, payload, subject?, anchors? }`: an event oxplow
/// logs when something outside it happens (a contribution disabled after
/// failing, say), logged and delivered as a fixture's `when: { event }` is,
/// the extension's effects reacting to it.
pub(super) async fn observe_event(
    host: &Host,
    ext: &Extension,
    body: &Value,
) -> Result<(), String> {
    start_effects(host, ext).await?;
    let view = EventView::fixture(body, &host.svc.vocabulary.current()).map_err(|e| e.message())?;
    let mut env = oxplow_domain::events::Envelope::new(
        view.event_type.clone(),
        view.v,
        "fixture",
        view.payload.clone(),
    )
    .map_err(|e| e.to_string())?;
    env.subject = view.subject.clone();
    env.anchors = view.anchors.clone();
    host.svc
        .event_log_store
        .append(env)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The stream the throwaway's thread lives in.
pub(super) async fn first_stream(host: &Host) -> Result<oxplow_domain::StreamId, String> {
    host.svc
        .streams
        .list_streams()
        .await
        .map_err(|e| e.to_string())?
        .first()
        .map(|s| s.id)
        .ok_or_else(|| "no stream".to_string())
}

/// `change: { kind?, target, files?: [{ path, status?, additions?,
/// deletions?, is_test?, staged?, untracked? }], functions?: [{ path, symbol, name?, status?,
/// container?, signature_changed?, body_changed?, start_line?, visibility?,
/// is_test?, length?, params_before?, params_after?, complexity?, complexity_delta? }] }`:
/// what the change analysis stored for a change (`SqliteChangeStore::
/// store_results`). A `working` change's head is the working
/// tree; a `commit`'s is the commit `target`.
pub(super) async fn observe_change(host: &Host, body: &Value) -> Result<(), String> {
    use oxplow_db::{ChangeFileRow, ChangeFunctionRow, ChangeResults};
    use oxplow_domain::vcs::Revision;
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_string);
    let kind = text(body, "kind").unwrap_or_else(|| "commit".into());
    let target = text(body, "target").ok_or("`change.target` names what the change is of")?;
    let head = match kind.as_str() {
        "working" => Revision::Working,
        _ => Revision::git(target.clone()),
    };
    let int = |v: &Value, key: &str| v.get(key).and_then(Value::as_i64);
    let flag = |v: &Value, key: &str| v.get(key).and_then(Value::as_bool).unwrap_or(false);
    let list = |key: &str| {
        body.get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut results = ChangeResults::default();
    for f in list("files") {
        results.files.push(ChangeFileRow {
            path: text(&f, "path").ok_or("a change file names its `path`")?,
            status: text(&f, "status").unwrap_or_else(|| "modified".into()),
            additions: int(&f, "additions").unwrap_or(0),
            deletions: int(&f, "deletions").unwrap_or(0),
            is_test: flag(&f, "is_test"),
            // A working tree's file: in the index, or not tracked yet.
            staged: f.get("staged").and_then(Value::as_bool),
            untracked: f.get("untracked").and_then(Value::as_bool),
        });
    }
    for f in list("functions") {
        let path = text(&f, "path").ok_or("a change function names its `path`")?;
        let symbol = text(&f, "symbol").ok_or("a change function names its `symbol`")?;
        results.functions.push(ChangeFunctionRow {
            symbol_ref: oxplow_domain::uri::build::symbol_uri(&path, &symbol),
            name: text(&f, "name").unwrap_or_else(|| symbol.clone()),
            container: text(&f, "container").unwrap_or_default(),
            status: text(&f, "status").unwrap_or_else(|| "modified".into()),
            signature_changed: flag(&f, "signature_changed"),
            body_changed: flag(&f, "body_changed"),
            start_line: int(&f, "start_line").unwrap_or(1),
            visibility: text(&f, "visibility").unwrap_or_else(|| "public".into()),
            is_test: flag(&f, "is_test"),
            length: int(&f, "length"),
            params_before: int(&f, "params_before"),
            params_after: int(&f, "params_after"),
            complexity: f.get("complexity").and_then(Value::as_f64),
            complexity_delta: f.get("complexity_delta").and_then(Value::as_f64),
            path,
            ..Default::default()
        });
    }
    // How many of its files the analysis read: every one, unless it says.
    results.analyzed_files = int(body, "analyzed_files").unwrap_or(results.files.len() as i64);
    let stream = first_stream(host).await?;
    let (row, _) = host
        .svc
        .change_store
        .get_or_create(stream.value(), &kind, &target, None, &head)
        .await
        .map_err(|e| e.to_string())?;
    host.svc
        .change_store
        .store_results(row.id, results, None, 0, 0, None)
        .await
        .map_err(|e| e.to_string())
}

/// `test_run: { turn, at?, producer?, branch?, cases?: [{ name, status,
/// suite?, classname? }], asserted_failed? }`: a run a turn made, as a run
/// recorder writes it (a case's suite defaults to `suite`, its classname to
/// `mod`):
/// a `tests` capture with its detail and an `oxplow.test_case` fact per
/// case (or per failure asserted as a count with no report), through the
/// fact store. A `producer` other than `tests` is a record without
/// measurements.
pub(super) async fn observe_test_run(host: &Host, body: &Value) -> Result<(), String> {
    let turn = body
        .get("turn")
        .and_then(Value::as_i64)
        .ok_or("`test_run.turn` is a turn's id, like `1`")?;
    let rows = host
        .svc
        .sql
        .query_sql(
            &format!("SELECT thread_id FROM v_agent_turn WHERE id = {turn}"),
            vec![],
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        .rows;
    let Some([oxplow_db::SqlCell::Int(thread)]) = rows.first().map(Vec::as_slice) else {
        return Err(format!("no turn {turn}"));
    };
    record_test_run(host, body, *thread, Some(turn)).await
}

/// `analysis: { turn, findings?: [..] }`: an analyzer run in turn `turn`,
/// through the recorder a real run reaches with its parsed report.
pub(super) async fn observe_analysis(host: &Host, body: &Value) -> Result<(), String> {
    use oxplow_coverage::{AnalysisFinding, AnalysisReport, Severity};
    let turn = body
        .get("turn")
        .and_then(Value::as_i64)
        .ok_or("`analysis.turn` is a turn's id, like `1`")?;
    let rows = host
        .svc
        .sql
        .query_sql(
            &format!("SELECT thread_id FROM v_agent_turn WHERE id = {turn}"),
            vec![],
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        .rows;
    let Some([oxplow_db::SqlCell::Int(thread)]) = rows.first().map(Vec::as_slice) else {
        return Err(format!("no turn {turn}"));
    };
    let mut findings = Vec::new();
    for f in body
        .get("findings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let text = |key: &str| f.get(key).and_then(Value::as_str).map(str::to_string);
        let number = |key: &str| f.get(key).and_then(Value::as_u64).map(|n| n as u32);
        let severity = match f.get("severity").and_then(Value::as_str) {
            Some("error") => Severity::Error,
            Some("warning") => Severity::Warning,
            Some("info") => Severity::Info,
            Some("note") => Severity::Note,
            other => {
                return Err(format!(
                    "a finding's `severity` is `error`, `warning`, `info` or `note`, not {other:?}"
                ))
            }
        };
        findings.push(AnalysisFinding {
            path: text("path").ok_or("a finding names its `path`")?,
            line: number("line"),
            column: number("column"),
            severity,
            rule: text("rule"),
            message: text("message").ok_or("a finding has a `message`")?,
        });
    }
    let report = AnalysisReport { findings };
    host.svc
        .collection
        .record_static_analysis(
            &oxplow_domain::ThreadId::new(*thread),
            "cargo clippy",
            Some(&report),
            &["clippy".to_string()],
            "hook",
            Some(turn),
        )
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// One test run, as a run recorder writes it, owned by `thread` and the
/// turn it ran in.
/// A fixture run's test case.
struct Case {
    suite: String,
    classname: String,
    name: String,
    status: String,
}

async fn record_test_run(
    host: &Host,
    body: &Value,
    thread: i64,
    turn: Option<i64>,
) -> Result<(), String> {
    use oxplow_domain::Timestamp;
    let at = match body.get("at").and_then(Value::as_str) {
        Some(at) => Timestamp::parse(at).map_err(|e| format!("`test_run.at`: {e}"))?,
        None => Timestamp::now(),
    };
    let producer = body
        .get("producer")
        .and_then(Value::as_str)
        .unwrap_or("tests");
    let branch = body.get("branch").and_then(Value::as_str).unwrap_or("main");
    let asserted_failed = body
        .get("asserted_failed")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut cases = Vec::new();
    for c in body
        .get("cases")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let text = |key: &str| c.get(key).and_then(Value::as_str).map(str::to_string);
        cases.push(Case {
            suite: text("suite").unwrap_or_else(|| "suite".into()),
            classname: text("classname").unwrap_or_else(|| "mod".into()),
            name: text("name").ok_or("a test case names its `name`")?,
            status: text("status").ok_or("a test case names its `status`")?,
        });
    }
    let failed = cases.iter().filter(|c| c.status == "failed").count() as i64 + asserted_failed;
    // Its cases' suites, in the order they first appear.
    let mut suites: Vec<Value> = Vec::new();
    for c in &cases {
        let case = json!({ "classname": c.classname, "name": c.name, "status": c.status });
        let cases_of = suites
            .iter_mut()
            .find(|s| s["name"] == c.suite.as_str())
            .and_then(|s| s["cases"].as_array_mut());
        match cases_of {
            Some(cases) => cases.push(case),
            None => suites.push(json!({ "name": c.suite, "cases": [case] })),
        }
    }
    // The counts a run recorder writes beside a report's suites: a run
    // with cases has its passed and total (a report-less one only what it
    // asserted).
    let mut payload = json!({ "command": "cargo test", "failed": failed, "suites": suites });
    if !cases.is_empty() {
        let count = |s: &str| cases.iter().filter(|c| c.status == s).count() as i64;
        payload["passed"] = json!(count("passed"));
        payload["skipped"] = json!(count("skipped"));
        payload["total"] = json!(cases.len() as i64 + asserted_failed);
    }
    let facts = &host.svc.fact_store;
    let case = facts
        .get_measure("oxplow.test_case")
        .await
        .map_err(|e| e.to_string())?
        .ok_or("no `oxplow.test_case` measure")?;
    let stream = first_stream(host).await?;
    let mut capture = oxplow_db::NewMetricCapture::done(stream.value(), producer, "hook");
    // A run's trigger, as the recorder stamps it: what a request's analysis
    // reads its runs by.
    capture.trigger = Some("on-report".into());
    capture.thread_id = Some(thread);
    capture.turn_id = turn;
    capture.branch = Some(branch.to_string());
    capture.captured_at = Some(at);
    capture.detail_json = Some(
        json!({
            "kind": "test-detail",
            "payload": payload
        })
        .to_string(),
    );
    let mut rows: Vec<oxplow_db::NewFact> = cases
        .iter()
        .map(|c| oxplow_db::NewFact {
            subject: Some(oxplow_domain::uri::build::test_case_uri(
                &c.suite,
                &c.classname,
                &c.name,
            )),
            dims_json: Some(json!({ "oxplow.status": c.status }).to_string()),
            ..oxplow_db::NewFact::new(case.id, 1.0)
        })
        .collect();
    for _ in 0..asserted_failed {
        rows.push(oxplow_db::NewFact {
            dims_json: Some(r#"{"oxplow.status":"failed"}"#.to_string()),
            ..oxplow_db::NewFact::new(case.id, 1.0)
        });
    }
    if producer != "tests" {
        rows.clear();
    }
    facts
        .record_facts(capture, rows)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `diagnostics: { path, language?, items?: [{ severity, message, line?,
/// col?, source?, code? }] }`: what a language server reported for one file
/// (`SqliteDiagnosticStore::replace_file`); no items says the file is clean.
pub(super) async fn observe_diagnostics(host: &Host, body: &Value) -> Result<(), String> {
    let path = body
        .get("path")
        .and_then(Value::as_str)
        .ok_or("`diagnostics.path` names the file")?;
    // The file's language by its extension, as the fixture's oxplow
    // declares it, unless the example names one.
    let declared = host
        .svc
        .languages
        .current()
        .declared_for_path(path)
        .map(|l| l.name().to_string())
        .unwrap_or_default();
    let language = body
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or(&declared);
    let mut rows = Vec::new();
    for d in body
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let text = |key: &str| d.get(key).and_then(Value::as_str).map(str::to_string);
        let int = |key: &str, default: i64| d.get(key).and_then(Value::as_i64).unwrap_or(default);
        rows.push(oxplow_db::DiagnosticRow {
            severity: text("severity").ok_or("a diagnostic names its `severity`")?,
            message: text("message").ok_or("a diagnostic names its `message`")?,
            source: text("source"),
            code: text("code"),
            line: int("line", 1),
            col: int("col", 1),
            end_line: int("end_line", int("line", 1)),
            end_col: int("end_col", int("col", 1) + 1),
        });
    }
    let stream = first_stream(host).await?;
    host.svc
        .diagnostic_store
        .replace_file(stream.value(), language.into(), path.into(), rows)
        .await
        .map_err(|e| e.to_string())
}

/// `symbols: { path, language?, items?: [{ name, kind, id?, container?,
/// signature?, line?, col? }] }`: the definitions the symbol index read from
/// a file, at a snapshot of the tree taken with the file in it. The file's
/// content is made up: its hash is the items', so a second observation of
/// the file with other items is a new version (`SqliteSymbolStore::record_versions`).
pub(super) async fn observe_symbols(host: &Host, body: &Value) -> Result<(), String> {
    use oxplow_db::symbol_store::{FileVersion, SymbolCapture, SymbolRow};
    let path = body
        .get("path")
        .and_then(Value::as_str)
        .ok_or("`symbols.path` names the file")?;
    // The file's language by its extension, as the fixture's oxplow
    // declares it, unless the example names one.
    let declared = host
        .svc
        .languages
        .current()
        .declared_for_path(path)
        .map(|l| l.name().to_string())
        .unwrap_or_default();
    let language = body
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or(&declared);
    let mut rows = Vec::new();
    for sym in body
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let text = |key: &str| sym.get(key).and_then(Value::as_str).map(str::to_string);
        let int = |key: &str, default: i64| sym.get(key).and_then(Value::as_i64).unwrap_or(default);
        let name = text("name").ok_or("a symbol names its `name`")?;
        rows.push(SymbolRow {
            id: text("id").unwrap_or_else(|| name.clone()),
            kind: text("kind").unwrap_or_else(|| "fn".into()),
            container: text("container"),
            signature: text("signature"),
            line: int("line", 1),
            col: int("col", 1),
            start_line: int("line", 1),
            start_col: int("col", 1),
            end_line: int("line", 1),
            end_col: int("col", 1) + name.len() as i64,
            name,
        });
    }
    let hash = oxplow_app::blob_store::BlobStore::hash(
        format!("{language}\n{}", body.get("items").unwrap_or(&Value::Null)).as_bytes(),
    );
    let outcome = take_snapshot(
        host,
        &json!({ "trigger": "manual", "files": [{ "path": path, "hash": hash }] }),
    )
    .await?
    .ok_or("no snapshot to read the symbols at")?;
    let stream = first_stream(host).await?;
    let store = &host.svc.symbol_store;
    store
        .record_versions(vec![FileVersion {
            path: path.into(),
            content_hash: hash,
            language: language.into(),
            language_fp: "observed".into(),
            rows,
            relations: Vec::new(),
        }])
        .await
        .map_err(|e| e.to_string())?;
    store
        .record_capture(
            stream.value(),
            outcome.snapshot_id,
            SymbolCapture {
                files_collected: 1,
                files_failed: 0,
            },
        )
        .await
        .map_err(|e| e.to_string())
}

/// Observe a contribution run through its store. Use `days_ago` to set
/// when it began, `live: true` to leave it unfinished and `caused_by:
/// <event type>` to make it the run for the latest logged event of that type.
pub(super) async fn observe_run(host: &Host, body: &Value) -> Result<(), String> {
    use oxplow_domain::contribution::{ContributionId, ContributionKind};
    use oxplow_domain::run::{ContributionRef, Mode, Outcome, RunContext, Usage};

    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct Observations {
        cpu_ms: u64,
        peak_bytes: u64,
        ai_calls: u32,
        scopes: std::collections::BTreeMap<String, u32>,
        decisions: Vec<oxplow_domain::grant::Decided>,
        wall_ms: Option<u64>,
        live: bool,
    }
    let text = |k: &str| body.get(k).and_then(Value::as_str);
    let extension = text("extension").ok_or("`run.extension` names the extension")?;
    let local = text("contribution").ok_or("`run.contribution` names the contribution")?;
    let kind = match text("kind").unwrap_or("collector") {
        "collector" => ContributionKind::Collector,
        "effect" => ContributionKind::Effect,
        "command" => ContributionKind::Command,
        "job" => ContributionKind::Job,
        "advisory" => ContributionKind::Advisory,
        "implementation" => ContributionKind::Implementation,
        other => return Err(format!("`run.kind: {other}` — fix: collector, effect, command, job, advisory or implementation")),
    };
    let outcome = text("outcome")
        .unwrap_or("ok")
        .parse::<Outcome>()
        .map_err(|e| format!("`run.outcome`: {e}"))?;
    let observations: Observations =
        serde_json::from_value(body.clone()).map_err(|e| format!("run observations: {e}"))?;
    let mut run = RunContext::contribution(
        ContributionRef {
            id: ContributionId::new(&host.namespace_of(extension), kind, local),
            extension: extension.to_string(),
            version: text("version").map(str::to_owned),
            generation: None,
            deployment: None,
        },
        Actor::System,
        Mode::External,
    );
    if let Some(days) = body.get("days_ago").and_then(Value::as_f64) {
        let at = oxplow_domain::Timestamp::from_unix_ms(
            oxplow_domain::Timestamp::now().unix_ms() - (days * 86_400_000.0) as i64,
        );
        run = run.began_at(at);
    }
    // Caused by the latest logged event of a type: the run a collector on
    // it makes for that event (`cause_event_id`).
    if let Some(event_type) = text("caused_by") {
        let event_type = event_type.to_string();
        let id: Option<String> = host
            .svc
            .db
            .read(move |c| {
                c.query_row(
                    "SELECT (SELECT id FROM event_log WHERE type = ?1 ORDER BY seq DESC LIMIT 1)",
                    [&event_type],
                    |r| r.get(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .map_err(|e| e.to_string())?;
        let id = id.ok_or_else(|| {
            format!(
                "`run.caused_by: {}`: no such event is logged — fix: log it first",
                text("caused_by").unwrap_or_default()
            )
        })?;
        run = run.caused_by(oxplow_domain::EventId(id));
    }
    let run = run.with_observed_result(
        Usage {
            cpu_ms: observations.cpu_ms,
            peak_bytes: observations.peak_bytes,
            ai_calls: observations.ai_calls,
            scopes: observations.scopes,
            observed_wall_time: observations.wall_ms.map(std::time::Duration::from_millis),
        },
        observations.decisions,
    );
    let local = local.to_string();
    let effect = format!("{}/{}", host.namespace_of(extension), local);
    let live = observations.live;
    let error = text("error").map(str::to_string);
    let input = body.get("input").cloned();
    let outcome = (!live).then_some(outcome);
    if kind == ContributionKind::Job {
        return Box::pin(observe_job_attempt(host, run, outcome)).await;
    }
    host.svc
        .db
        .transaction(move |tx| match kind {
            ContributionKind::Collector => match outcome {
                Some(outcome) => oxplow_db::collector_store::record_run_in(
                    tx,
                    &run,
                    outcome,
                    error.as_deref(),
                    &Default::default(),
                    None,
                ),
                None => oxplow_db::collector_store::begin_run_in(tx, &run),
            },
            ContributionKind::Effect => {
                use oxplow_db::effect_run_store::{self, EffectRunKey, Finished, ReactionOrigin};
                let key = EffectRunKey::first(
                    &effect,
                    oxplow_domain::EventId::generate().to_string(),
                    0,
                    ReactionOrigin::Live,
                );
                match outcome {
                    Some(outcome) => effect_run_store::finish_tx(
                        tx,
                        &key,
                        &Finished {
                            outcome,
                            reason: error.clone(),
                            command_run_id: None,
                            proposal_id: None,
                        },
                        Some(&run),
                        None,
                    ),
                    None => effect_run_store::claim_tx(tx, &key, &run, None),
                }
            }
            ContributionKind::Command => {
                use oxplow_db::command_run_store::{insert_with_outcome_tx, NewCommandRun};
                use oxplow_domain::events::schema::CommandOutcome;
                insert_with_outcome_tx(
                    tx,
                    &run,
                    &NewCommandRun {
                        command: local.clone(),
                        input: input.clone(),
                        outcome: CommandOutcome::Ok,
                        error: error.clone(),
                        result: None,
                        inverse: None,
                        scopes: Default::default(),
                    },
                    outcome,
                )
                .map(|_| ())
            }
            _ => oxplow_db::contribution_run_store::record_unlogged_tx(
                tx,
                &run,
                outcome,
                error.as_deref(),
            ),
        })
        .await
        .map_err(|e| e.to_string())
}

async fn observe_job_attempt(
    host: &Host,
    observed: oxplow_domain::run::RunContext,
    outcome: Option<oxplow_domain::run::Outcome>,
) -> Result<(), String> {
    use oxplow_db::job_run_store::{
        enqueue_with_context_tx, transition_with_run_tx, EnqueueResult, NewJobRun,
    };
    use oxplow_domain::job_run::{
        AttemptFence, Completion, IntentKey, JobEvent, JobId, JobOwner, JobRun, ReplayPolicy,
    };
    use oxplow_domain::job_run_context::{JobExecutionIdentity, JobInvocationContext};
    use oxplow_domain::run::{Mode, Outcome, RunContext};
    use oxplow_domain::DomainError;

    host.svc
        .db
        .transaction(move |tx| {
            let invalid = |e: &dyn std::fmt::Display| DomainError::Invalid(e.to_string());
            let owner = observed
                .contribution_ref()
                .expect("the fixture named a job")
                .clone();
            let queued_by = RunContext::core(Actor::System, Mode::External);
            let provenance = JobInvocationContext::capture(&queued_by).map_err(|e| invalid(&e))?;
            let id = JobId::generate();
            let start = observed.began().unix_ms();
            let intent_key = IntentKey::new(id.as_str().to_string()).map_err(|e| invalid(&e))?;
            let job = JobRun::queued(
                id.clone(),
                JobOwner {
                    contribution: owner.id.clone(),
                    package_version: owner.version.clone(),
                    contract_version: None,
                    deployment: None,
                },
                queued_by.run().clone(),
                intent_key.clone(),
                ReplayPolicy::Never,
                start,
            )
            .map_err(|e| invalid(&e))?;
            let EnqueueResult::Created(queued) = enqueue_with_context_tx(
                tx,
                &NewJobRun {
                    job,
                    operation: "fixture".into(),
                    invoker: "system".into(),
                    request: serde_json::json!({}),
                },
                &provenance,
            )
            .map_err(|e| invalid(&e))?
            else {
                return Err(DomainError::Invariant("fixture job already exists".into()));
            };
            let token = AttemptFence {
                attempt: 1,
                fence: 1,
            };
            let identity = JobExecutionIdentity::new(id.clone(), token).map_err(|e| invalid(&e))?;
            let run = RunContext::job(owner, &identity, &provenance)
                .map_err(|e| invalid(&e))?
                .with_observed_result(observed.usage(), observed.decisions());
            let advance = |revision, event| {
                transition_with_run_tx(tx, &id, revision, &event, None, Some(&run))
                    .map_err(|e| invalid(&e))
            };
            let lease = 30_000;
            let claimed = advance(
                queued.revision,
                JobEvent::Claim {
                    now_ms: start,
                    lease_ms: lease,
                    intent_key,
                },
            )?;
            let now_ms = start + 1;
            let event = match outcome {
                None => return Ok(()),
                Some(Outcome::Ok) => JobEvent::Complete {
                    now_ms,
                    token,
                    outcome: Completion::Succeeded,
                },
                Some(Outcome::Failed) => JobEvent::Complete {
                    now_ms,
                    token,
                    outcome: Completion::Failed,
                },
                Some(Outcome::Interrupted) => JobEvent::RecoverExpired {
                    now_ms: start + lease,
                },
                Some(Outcome::Cancelled) => {
                    let stopping =
                        advance(claimed.revision, JobEvent::RequestCancellation { now_ms })?;
                    return advance(
                        stopping.revision,
                        JobEvent::ConfirmStopped { now_ms, token },
                    )
                    .map(|_| ());
                }
                Some(outcome) => {
                    return Err(DomainError::Invalid(format!(
                        "job attempts cannot end {}",
                        outcome.as_str()
                    )))
                }
            };
            advance(claimed.revision, event).map(|_| ())
        })
        .await
        .map_err(|e| e.to_string())
}

/// `health: { namespace, contribution, kind?, disable }`: the contribution
/// disabled after failures, with `disable` as the reason
/// (`contribution_health_store::disable_tx`).
pub(super) async fn observe_health(host: &Host, body: &Value) -> Result<(), String> {
    let text = |k: &str| body.get(k).and_then(Value::as_str);
    let key = oxplow_db::ContributionKey {
        namespace: text("namespace").ok_or("`health.namespace`")?.to_string(),
        contribution: text("contribution")
            .ok_or("`health.contribution`")?
            .to_string(),
        kind: match text("kind").unwrap_or("collector") {
            "collector" => "collector",
            "effect" => "effect",
            "provider" => "provider",
            other => {
                return Err(format!(
                    "`health.kind: {other}` — fix: collector, effect or provider"
                ))
            }
        },
    };
    let reason = text("disable")
        .ok_or("`health.disable` is the reason it was disabled")?
        .to_string();
    let now = oxplow_domain::Timestamp::now().to_string();
    host.svc
        .db
        .transaction(move |tx| {
            oxplow_db::contribution_health_store::disable_tx(tx, &key, &reason, &now)
        })
        .await
        .map_err(|e| e.to_string())
}

/// The id (`thr3`) or `thr1` of the thread a `thread` key names.
pub(super) fn thread_text(body: &Value) -> String {
    body.get("thread")
        .and_then(Value::as_str)
        .unwrap_or("thr1")
        .to_string()
}

/// `token_usage: { thread?, session?, model?, prompt?, input_tokens?,
/// output_tokens?, cache_creation_input_tokens?, cache_read_input_tokens?,
/// turn? }`: the tokens a turn spent (`SqliteTokenUsageStore::record`).
pub(super) async fn observe_token_usage(host: &Host, body: &Value) -> Result<(), String> {
    let text = |k: &str| body.get(k).and_then(Value::as_str).map(str::to_string);
    let int = |k: &str| body.get(k).and_then(Value::as_i64).unwrap_or(0);
    let stream = first_stream(host).await?;
    host.svc
        .token_usage_store
        .record(oxplow_db::NewAgentTokenUsage {
            stream_id: stream.to_string(),
            thread_id: thread_text(body),
            session_id: text("session").unwrap_or_else(|| "s".into()),
            agent_kind: text("agent").unwrap_or_else(|| "claude".into()),
            model: text("model").or_else(|| Some("m".into())),
            prompt: text("prompt"),
            input_tokens: int("input_tokens"),
            output_tokens: int("output_tokens"),
            cache_creation_input_tokens: int("cache_creation_input_tokens"),
            cache_read_input_tokens: int("cache_read_input_tokens"),
            message_count: body
                .get("message_count")
                .and_then(Value::as_i64)
                .unwrap_or(1),
            turn_id: body.get("turn").and_then(Value::as_i64),
            cause: None,
            written: None,
        })
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `hint: { hint, evaluated?, thread? }`: the hint's query ran `evaluated`
/// times (1) on the thread (`SqliteAgentNudgeStore::evaluated`).
pub(super) async fn observe_hint(host: &Host, body: &Value) -> Result<(), String> {
    let hint = body
        .get("hint")
        .and_then(Value::as_str)
        .ok_or("`hint.hint` names the hint")?;
    let thread = oxplow_domain::ThreadId::try_from_str(&thread_text(body))
        .ok_or("`hint.thread` is a thread, like `thr1`")?;
    for _ in 0..body.get("evaluated").and_then(Value::as_u64).unwrap_or(1) {
        host.svc
            .nudge_store
            .evaluated(thread.value(), vec![hint.to_string()])
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `nudge: { kind, message, thread?, audience?, delivered? }`: a
/// nudge a hint raised (`SqliteAgentNudgeStore::record`), delivered or not.
pub(super) async fn observe_nudge(host: &Host, body: &Value) -> Result<(), String> {
    use oxplow_db::agent_nudge_store::{Audience, NewAgentNudge};
    let text = |k: &str| body.get(k).and_then(Value::as_str).map(str::to_string);
    let id = host
        .svc
        .nudge_store
        .record(NewAgentNudge {
            thread_id: thread_text(body),
            kind: text("kind").ok_or("`nudge.kind`")?,
            message: text("message").unwrap_or_default(),
            trigger: None,
            turn_id: None,
            cause: None,
            audience: match text("audience").as_deref() {
                Some("person") => Audience::Person,
                _ => Audience::Agent,
            },
        })
        .await
        .map_err(|e| e.to_string())?;
    if let (Some(id), true) = (
        id,
        body.get("delivered")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    ) {
        host.svc
            .nudge_store
            .mark_delivered(vec![id])
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `analyze: { kind: working, streamId } | { kind: commit, sha, streamId? } |
/// …`: the change is made and analyzed to the end
/// (`change_analysis::ensure_change`, what `oxplow_ensure_change` calls), so a
/// page reads its files and functions without waiting for the background
/// analysis. `streamId` of `working` defaults to the primary stream's. A
/// working change's file list is refreshed first (`refresh_files`), as the
/// change reactor does on every move in the app: that is what says which
/// files are staged or untracked.
pub(super) async fn observe_analyze(host: &Host, body: &Value) -> Result<(), String> {
    let mut target = body.clone();
    if target.get("kind").and_then(Value::as_str) == Some("working")
        && target.get("streamId").is_none()
    {
        let stream = first_stream(host).await?;
        target["streamId"] = json!(stream.to_string());
    }
    let working = target.get("kind").and_then(Value::as_str) == Some("working");
    let target: oxplow_app::change_analysis::ChangeTarget =
        serde_json::from_value(target).map_err(|e| format!("`analyze`: {e}"))?;
    if working {
        oxplow_app::change_analysis::refresh_files(&host.svc, target.clone())
            .await
            .map_err(|e| e.to_string())?;
    }
    oxplow_app::change_analysis::ensure_change(&host.svc, target)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `refs: { branches?: [{ name, kind?, remote?, head, stream?, default?,
/// upstream?, ahead?, behind?, subject?, committed_at? }], tags?: [{ name, sha }], heads?: [{ stream, sha }] }`:
/// the repository's refs as the git indexer stores them
/// (`SqliteGitStore::replace_branches` / `replace_tags` /
/// `replace_stream_heads`); a part left out keeps what was stored.
pub(super) async fn observe_refs(host: &Host, body: &Value) -> Result<(), String> {
    use oxplow_db::git_store::{GitBranchRow, GitTagRow};
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let list = |k: &str| body.get(k).and_then(Value::as_array).cloned();
    let git = &host.svc.git_store;
    if let Some(branches) = list("branches") {
        let mut rows = Vec::new();
        for b in &branches {
            rows.push(GitBranchRow {
                name: text(b, "name").ok_or("a branch names its `name`")?,
                kind: text(b, "kind").unwrap_or_else(|| "local".into()),
                remote: text(b, "remote"),
                head_sha: text(b, "head"),
                stream_id: b.get("stream").and_then(Value::as_i64),
                is_default: b.get("default").and_then(Value::as_bool).unwrap_or(false),
                upstream: text(b, "upstream"),
                ahead: b.get("ahead").and_then(Value::as_u64).unwrap_or(0) as u32,
                behind: b.get("behind").and_then(Value::as_u64).unwrap_or(0) as u32,
                subject: text(b, "subject"),
                committed_at: text(b, "committed_at"),
            });
        }
        git.replace_branches(rows)
            .await
            .map_err(|e| e.to_string())?;
    }
    if let Some(tags) = list("tags") {
        let mut rows = Vec::new();
        for t in &tags {
            rows.push(GitTagRow {
                name: text(t, "name").ok_or("a tag names its `name`")?,
                sha: text(t, "sha").ok_or("a tag names its `sha`")?,
            });
        }
        git.replace_tags(rows).await.map_err(|e| e.to_string())?;
    }
    if let Some(heads) = list("heads") {
        let mut rows = Vec::new();
        for h in &heads {
            rows.push((
                h.get("stream")
                    .and_then(Value::as_i64)
                    .ok_or("a head names its `stream`")?,
                text(h, "sha").ok_or("a head names its `sha`")?,
            ));
        }
        git.replace_stream_heads(rows)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `visit: { page, kind?, label?, thread?, device?, duration_ms? }`: a page the person
/// opened (`page` its ref, `kind` its page kind, `page` by default), recorded
/// as the shell's `record_page_visit` does (`PageVisitStore::record`).
/// `conversation: { harness, id, title?, first_prompt?, started_at?,
/// updated_at?, size_bytes?, parent? }`: a conversation `harness` saved, as it
/// lists it in `v_agent_conversation`; `{ harness, unavailable: <why> }` is
/// one that can't list. A test's oxplow lists only these
/// (`SavedConversations::stand_in`).
pub(super) async fn observe_conversation(host: &Host, body: &Value) -> Result<(), String> {
    const KEYS: [&str; 9] = [
        "harness",
        "id",
        "title",
        "first_prompt",
        "started_at",
        "updated_at",
        "size_bytes",
        "parent",
        "unavailable",
    ];
    for key in body.as_object().into_iter().flat_map(|m| m.keys()) {
        if !KEYS.contains(&key.as_str()) {
            return Err(format!(
                "`conversation.{key}` — fix: one of {}",
                KEYS.map(|k| format!("`{k}`")).join(", ")
            ));
        }
    }
    let text = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_string);
    let harness = text("harness").ok_or("`conversation.harness` is the harness that saved it")?;
    host.svc
        .harnesses
        .get(&harness)
        .map_err(|e| format!("`conversation.harness`: {e}"))?;
    let saved = &host.svc.saved_conversations;
    if let Some(why) = text("unavailable") {
        saved.unavailable(&harness, &why);
        return Ok(());
    }
    let time = |key: &str| match text(key) {
        Some(t) => oxplow_domain::Timestamp::parse(&t)
            .map(Some)
            .map_err(|e| format!("`conversation.{key}`: {e}")),
        None => Ok(None),
    };
    saved.give(
        &harness,
        oxplow_domain::agent::harness::NativeConversation {
            id: text("id").ok_or("`conversation.id` is its id, what a resume names")?,
            title: text("title"),
            first_prompt: text("first_prompt"),
            started_at: time("started_at")?,
            updated_at: time("updated_at")?,
            size_bytes: body.get("size_bytes").and_then(Value::as_u64),
            parent: text("parent"),
        },
    );
    Ok(())
}

pub(super) async fn observe_visit(host: &Host, body: &Value) -> Result<(), String> {
    use oxplow_db::analytics_stores::PageVisitStore as _;
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let page = text("page").ok_or("`visit.page` is the page's ref")?;
    let store = &host.svc.page_visit_store;
    let device = super::page::device_of(body.get("device"))
        .map_err(|()| "`visit.device` isn't a device id (`dev-<uuid>`)".to_string())?;
    let visit = store
        .record(
            text("kind").unwrap_or("page"),
            page,
            text("label"),
            text("thread"),
            device.as_ref(),
        )
        .await
        .map_err(|e| e.to_string())?;
    // A visit the shell has finished: shown that long.
    if let Some(ms) = body.get("duration_ms").and_then(Value::as_i64) {
        store
            .finish(&visit.id, ms)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `facts: { measure, producer?, snapshot?, items?: [{ value?, path?, line?, rule?,
/// severity?, detail?, subject?, dims? }] }`: findings of `measure` (declared by
/// core or an extension), recorded as one capture
/// (`SqliteFactStore::record_facts`), the way a collector's run records them.
pub(super) async fn observe_facts(host: &Host, body: &Value) -> Result<(), String> {
    let key = body
        .get("measure")
        .and_then(Value::as_str)
        .ok_or("`facts.measure` names the measure")?;
    let producer = body.get("producer").and_then(Value::as_str).unwrap_or(key);
    let facts = &host.svc.fact_store;
    let measure = facts
        .get_measure(key)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no measure `{key}` — fix: declare it in `measures:`"))?;
    let rows: Vec<oxplow_db::NewFact> = body
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|f| {
            let text = |k: &str| f.get(k).and_then(Value::as_str).map(str::to_string);
            oxplow_db::NewFact {
                subject: text("subject"),
                path: text("path"),
                line: f.get("line").and_then(Value::as_i64),
                severity: text("severity"),
                rule: text("rule"),
                detail: text("detail"),
                dims_json: f.get("dims").map(Value::to_string),
                ..oxplow_db::NewFact::new(
                    measure.id,
                    f.get("value").and_then(Value::as_f64).unwrap_or(1.0),
                )
            }
        })
        .collect();
    let stream = first_stream(host).await?;
    let mut capture = oxplow_db::NewMetricCapture::done(stream.value(), producer, "hook");
    // A capture of a snapshot is a scan of it: it restates the paths the
    // snapshot holds, so a path it emits nothing for reads as fixed.
    capture.snapshot_id = body.get("snapshot").and_then(Value::as_i64);
    facts
        .record_facts(capture, rows)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `retention: { days }`: the event log's retention sweep
/// (`event_retention::sweep`) as it runs `days` from now — a payload past
/// its kind's keep expires, its envelope (type, subject, cause) stays.
pub(super) async fn observe_retention(host: &Host, body: &Value) -> Result<(), String> {
    let days = body
        .get("days")
        .and_then(Value::as_i64)
        .ok_or("`retention.days` is how many days ahead the sweep runs")?;
    let later = oxplow_domain::Timestamp::from_unix_ms(
        oxplow_domain::Timestamp::now().unix_ms() + days * oxplow_db::event_retention::DAY_MS,
    );
    oxplow_db::event_retention::sweep(&host.svc.db, later, &Default::default())
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `detail_compaction: { keep }`: the daily compaction of old run detail
/// (`compact_capture_details`), keeping each producer's newest `keep`
/// captures' detail whole.
pub(super) async fn observe_detail_compaction(host: &Host, body: &Value) -> Result<(), String> {
    let keep = body
        .get("keep")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or("`detail_compaction.keep` is how many of each producer's newest captures keep their detail")?;
    host.svc
        .fact_store
        .compact_capture_details(None, Some(keep))
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `snapshot: { trigger?, elapsed_ms?, budget_ms?, revision?, branch?, files?: [{ path, hash, blob? }] }`:
/// one take in the stream's snapshot log (`SqliteSnapshotStore::
/// record_take`): its parent is the take before it, and it is over budget
/// when `elapsed_ms` is more than `budget_ms`. A take whose files hash as
/// its parent's makes no new snapshot. A `turn_end` take is the latest
/// turn's end take (its thread and turn), as a turn's own end take is.
pub(super) async fn observe_snapshot(host: &Host, body: &Value) -> Result<(), String> {
    take_snapshot(host, body).await.map(|_| ())
}

pub(super) async fn take_snapshot(
    host: &Host,
    body: &Value,
) -> Result<Option<oxplow_db::TakeOutcome>, String> {
    use oxplow_db::{FileSnapshot, SnapshotStorage, TakeRecord};
    use oxplow_domain::snapshot::SnapshotTrigger;
    let stream = first_stream(host).await?;
    let trigger = match body.get("trigger").and_then(Value::as_str) {
        Some(t) => SnapshotTrigger::from_db_str(t)
            .ok_or_else(|| format!("`{t}` isn't a snapshot trigger"))?,
        None => SnapshotTrigger::Manual,
    };
    let mut rows = Vec::new();
    // A file's `blob` is the git blob id of its bytes, as a take records
    // it: what a commit's file is matched with.
    let mut git_oids = std::collections::HashMap::new();
    for f in body
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let text = |key: &str| f.get(key).and_then(Value::as_str);
        if let (Some(path), Some(blob)) = (text("path"), text("blob")) {
            git_oids.insert(path.to_string(), blob.to_string());
        }
        // A file with a `body` has its text kept, as a take keeps it: what
        // a script's `files()` / `grep_tree()` reads of the tree.
        let (blob_hash, size_bytes) = match text("body") {
            Some(body) => (
                host.svc
                    .blobs
                    .write(body.as_bytes())
                    .map_err(|e| format!("a snapshot file's `body`: {e}"))?,
                body.len() as i64,
            ),
            None => (text("hash").unwrap_or("h").to_string(), 1),
        };
        rows.push(FileSnapshot {
            id: 0,
            stream_id: stream,
            path: text("path")
                .ok_or("a snapshot file names its `path`")?
                .to_string(),
            blob_hash: Some(blob_hash),
            size_bytes,
            captured_at: oxplow_domain::Timestamp::now(),
            storage: SnapshotStorage::Oxplow,
            snapshot_id: None,
            mtime_ms: Some(1),
            content_hash: None,
        });
    }
    // A turn's end take is the latest turn's: what it left the tree at.
    let (thread_id, turn_id) = if trigger == SnapshotTrigger::TurnEnd {
        let rows = host
            .svc
            .sql
            .query_sql(
                "SELECT thread_id, id FROM v_agent_turn ORDER BY id DESC LIMIT 1",
                vec![],
                None,
            )
            .await
            .map_err(|e| e.to_string())?
            .rows;
        match rows.first().map(Vec::as_slice) {
            Some([oxplow_db::SqlCell::Int(thread), oxplow_db::SqlCell::Int(turn)]) => {
                (Some(oxplow_domain::ThreadId::new(*thread)), Some(*turn))
            }
            _ => (None, None),
        }
    } else {
        (None, None)
    };
    host.svc
        .snapshot_store
        .record_take(TakeRecord {
            stream_id: stream,
            rows,
            trigger,
            thread_id,
            turn_id,
            branch: body
                .get("branch")
                .and_then(Value::as_str)
                .map(str::to_string),
            revision: match body.get("revision").and_then(Value::as_str) {
                Some(r) => Some(r.parse().map_err(|e| format!("`snapshot.revision`: {e}"))?),
                None => None,
            },
            elapsed_ms: body.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(1),
            budget_ms: body.get("budget_ms").and_then(Value::as_u64),
            source: "fixture".into(),
            provider: None,
            contents: false,
            handle: None,
            changed_at: Default::default(),
            git_oids,
        })
        .await
        .map_err(|e| e.to_string())
}

/// `commit: { sha, at?, subject, author?, email?, body?, parents?, files?:
/// [{ path, status?, additions?, deletions?, blob? }] }`: a commit the git
/// indexer read, stored as it stores one (`SqliteGitStore::upsert_commit`);
/// `at` is now when absent. The files that name a `blob` (the git blob id
/// the commit holds) are linked to the requests whose work left the file so
/// on the first stream, as the indexer links a commit it indexed
/// (`commit_request_store::link_commit_tx`).
pub(super) async fn observe_commit(host: &Host, body: &Value) -> Result<(), String> {
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let committed = match text("at") {
        Some(at) => oxplow_domain::Timestamp::parse(at).map_err(|e| format!("`commit.at`: {e}"))?,
        None => oxplow_domain::Timestamp::now(),
    };
    let mut blobs: Vec<(String, String)> = Vec::new();
    let mut files = Vec::new();
    for f in body
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let (Some(path), Some(blob)) = (
            f.get("path").and_then(Value::as_str),
            f.get("blob").and_then(Value::as_str),
        ) {
            blobs.push((path.to_string(), blob.to_string()));
        }
        files.push(oxplow_db::git_store::GitCommitFileRow {
            path: f
                .get("path")
                .and_then(Value::as_str)
                .ok_or("a commit file names its `path`")?
                .to_string(),
            status: f
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("M")
                .to_string(),
            additions: f.get("additions").and_then(Value::as_i64).unwrap_or(0),
            deletions: f.get("deletions").and_then(Value::as_i64).unwrap_or(0),
        });
    }
    host.svc
        .git_store
        .upsert_commit(oxplow_db::git_store::GitCommitRow {
            sha: text("sha").ok_or("`commit.sha` names it")?.to_string(),
            author: text("author").unwrap_or("fixture").to_string(),
            email: text("email").unwrap_or("fixture@example.test").to_string(),
            committed_secs: committed.unix_ms() / 1000,
            subject: text("subject").unwrap_or_default().to_string(),
            body: text("body").unwrap_or_default().to_string(),
            parents: body
                .get("parents")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|p| p.as_str().map(str::to_string))
                .collect(),
            files,
        })
        .await
        .map_err(|e| e.to_string())?;
    if blobs.is_empty() {
        return Ok(());
    }
    let stream = first_stream(host).await?;
    let sha = text("sha").unwrap_or_default().to_string();
    host.svc
        .db
        .transaction(move |tx| {
            let paths: Vec<oxplow_db::commit_request_store::CommitPath<'_>> = blobs
                .iter()
                .map(|(path, blob)| oxplow_db::commit_request_store::CommitPath {
                    path,
                    blob: Some(blob),
                })
                .collect();
            oxplow_db::commit_request_store::link_commit_tx(
                tx,
                stream,
                &sha,
                committed,
                &paths,
                oxplow_domain::Timestamp::now(),
            )
            .map(|_| ())
        })
        .await
        .map_err(|e| e.to_string())
}

pub(super) async fn observe_turn(host: &Host, body: &Value) -> Result<(), String> {
    use oxplow_app::hook_ingest::HookEnvelope;
    use oxplow_domain::hook::HookKind;
    for key in body.as_object().into_iter().flat_map(|m| m.keys()) {
        if ![
            "prompt",
            "during",
            "runs",
            "tools",
            "write",
            "answer",
            "compactions",
            "context",
            "thread",
            "session",
            "subagent",
            "peer",
            "conversation",
            "job",
            "open",
        ]
        .contains(&key.as_str())
        {
            return Err(format!(
                "`turn.{key}` — fix: `prompt`, `during`, `runs`, `tools`, `write`, `answer`, `compactions`, `context`, `thread`, `session`, `subagent`, `peer`, `conversation`, `job` or `open`"
            ));
        }
    }
    let svc = &host.svc;
    let thread = oxplow_domain::ThreadId::try_from_str(&thread_text(body))
        .ok_or("`turn.thread` is a thread, like `thr2`")?;
    let session = match body.get("session").and_then(Value::as_str) {
        Some(s) => Some(
            oxplow_domain::AgentSessionId::try_from_str(s)
                .ok_or("`turn.session` is an agent session, like `ses2`")?,
        ),
        None => None,
    };
    // The conversation the hooks name, which the session is bound to; none
    // with `conversation: null`.
    let conversation = match body.get("conversation") {
        None => Some("fixture".to_string()),
        Some(Value::Null) => None,
        Some(c) => Some(
            c.as_str()
                .ok_or("`turn.conversation` is the harness's id for it, or null")?
                .to_string(),
        ),
    };
    let envelope = |kind: HookKind, payload: Value| HookEnvelope {
        session_title: None,
        turn_run: None,
        reading: Default::default(),
        kind,
        thread_id: Some(thread),
        stream_id: None,
        agent_session_id: session,
        session_id: conversation.clone(),
        payload_json: payload.to_string(),
        prompt: None,
        decision: None,
        tool: None,
        subagent: None,
        harness_turn: None,
    };
    let ingest = |env: HookEnvelope| async move {
        svc.hook_ingest
            .ingest(env)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    // A turn that writes starts from a snapshot of the tree as it is.
    let capture = match body.get("write") {
        Some(_) => {
            let stream = svc
                .streams
                .list_streams()
                .await
                .map_err(|e| e.to_string())?
                .first()
                .map(|s| s.id)
                .ok_or("no stream")?;
            let capture = svc
                .snapshot_captures
                .get(&stream)
                .ok_or("no snapshot capture")?;
            capture
                .request_snapshot(oxplow_domain::snapshot::SnapshotTrigger::Startup)
                .await
                .map_err(|e| e.to_string())?;
            Some(capture)
        }
        None => None,
    };
    let mut prompt = envelope(HookKind::UserPromptSubmit, json!({}));
    // A `peer` is another session's message, a `job` a background job's
    // report (the id of the call that started it), and a `subagent` with
    // no prompt (`prompt: null`) a subagent's hand-back; else a person's
    // words.
    let text = match body.get("prompt") {
        Some(Value::Null) => None,
        Some(p) => Some(p.as_str().unwrap_or_default().to_string()),
        None => Some("Work on it".to_string()),
    };
    let subagent: Option<oxplow_domain::agent::tool::Subagent> = match body.get("subagent") {
        Some(sub) => {
            Some(serde_json::from_value(sub.clone()).map_err(|e| format!("`turn.subagent`: {e}"))?)
        }
        None => None,
    };
    let job = body.get("job").and_then(Value::as_str);
    prompt.prompt = match (body.get("peer").and_then(Value::as_str), subagent, text) {
        (None, _, text) if job.is_some() => {
            Some(oxplow_domain::agent::observe::Prompt::BackgroundJob {
                call: job.map(str::to_string),
                job: None,
                status: None,
                summary: None,
                text: text.unwrap_or_default(),
            })
        }
        (Some(from), _, text) => Some(oxplow_domain::agent::observe::Prompt::PeerMessage {
            from: from.to_string(),
            socket: None,
            message: text.clone(),
            text: text.unwrap_or_default(),
            idle_notice: false,
        }),
        (None, Some(subagent), None) => Some(oxplow_domain::agent::observe::Prompt::Handback {
            subagent,
            text: String::new(),
        }),
        (None, _, text) => text.map(oxplow_domain::agent::observe::Prompt::person),
    };
    ingest(prompt).await?;
    for step in body
        .get("during")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let command = step
            .get("command")
            .and_then(Value::as_str)
            .ok_or("`turn.during` steps are `{ command, input?, as? }`")?;
        // An agent's command in the turn is that turn's agent's: its thread
        // and session, not the fixture's first.
        let actor = match step_actor(step)? {
            oxplow_domain::commands::Actor::Agent { stream_id, .. } => {
                oxplow_domain::commands::Actor::Agent {
                    session_id: session,
                    thread_id: Some(thread),
                    stream_id,
                }
            }
            other => other,
        };
        svc.commands
            .run(
                &actor,
                command,
                step.get("input").cloned().unwrap_or_else(|| json!({})),
                step.get("confirmed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            )
            .await
            .map_err(|e| format!("`turn.during` `{command}` failed: {e}"))?;
    }
    // The test runs the turn made, recorded while it's open: each is the
    // turn's (its capture names the turn), as a run a tool call caused is.
    let runs: Vec<Value> = body
        .get("runs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !runs.is_empty() {
        let open = svc
            .sql
            .query_sql(
                "SELECT id FROM v_agent_turn WHERE thread_id = ?1 AND ended_at IS NULL
                  ORDER BY id DESC LIMIT 1",
                vec![oxplow_db::SqlCell::Int(thread.value())],
                None,
            )
            .await
            .map_err(|e| e.to_string())?
            .rows;
        let turn = match open.first().map(Vec::as_slice) {
            Some([oxplow_db::SqlCell::Int(t)]) => *t,
            _ => return Err("`turn.runs`: the turn isn't open".into()),
        };
        for run in &runs {
            record_test_run(host, run, thread.value(), Some(turn)).await?;
        }
    }
    for tool in body
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        // `pre: true` is the call as it starts (PreToolUse), not as it ends.
        let mut tool = tool.clone();
        let pre = tool
            .as_object_mut()
            .and_then(|m| m.remove("pre"))
            .and_then(|p| p.as_bool())
            .unwrap_or(false);
        if let Some(root) = tool.as_object_mut().and_then(|m| m.remove("root")) {
            let base = super::observers::root_base(host, Some(&root))
                .map_err(|e| format!("a tool's `root`: {e}"))?;
            if let Some(paths) = tool.get_mut("paths").and_then(Value::as_array_mut) {
                for path in paths {
                    if let Some(rel) = path.as_str() {
                        *path = Value::String(base.join(rel).display().to_string());
                    }
                }
            }
        }
        let used: oxplow_domain::agent::tool::ToolUse =
            serde_json::from_value(tool).map_err(|e| format!("a tool: {e}"))?;
        let mut call = envelope(
            if pre {
                HookKind::PreToolUse
            } else {
                HookKind::PostToolUse
            },
            json!({}),
        );
        call.tool = Some(used);
        ingest(call).await?;
    }
    // The calls are in the datasets before the turn ends, as the app's pump
    // has them by then: the end's checkpoint counts them.
    svc.event_pump
        .deliver_projections()
        .await
        .map_err(|e| e.to_string())?;
    if let Some(write) = body.get("write") {
        // One file, or several (a build writing its output).
        let writes = match write {
            Value::Array(items) => items.iter().collect(),
            one => vec![one],
        };
        for write in writes {
            let (Some(path), Some(text)) = (
                write.get("path").and_then(Value::as_str),
                write.get("body").and_then(Value::as_str),
            ) else {
                return Err("`turn.write` is `{ path, body }` or a list of them".into());
            };
            let file = svc.layout.project_dir.join(path);
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&file, text).map_err(|e| e.to_string())?;
        }
        capture
            .ok_or("no snapshot capture")?
            .enqueue_startup_diff()
            .await
            .map_err(|e| e.to_string())?;
    }
    for _ in 0..body.get("compactions").and_then(Value::as_u64).unwrap_or(0) {
        ingest(envelope(HookKind::PostCompact, json!({}))).await?;
    }
    // `open: true` leaves the turn running: no end.
    if body.get("open").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(());
    }
    let mut stop = envelope(HookKind::Stop, json!({}));
    stop.reading.final_message = body
        .get("answer")
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(context) = body.get("context") {
        stop.turn_run = Some(oxplow_domain::hook::TurnRun {
            context_tokens: context.get("tokens").and_then(Value::as_i64),
            context_window: context.get("window").and_then(Value::as_i64),
            ..Default::default()
        });
    }
    ingest(stop).await
}
