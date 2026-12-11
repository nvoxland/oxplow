//! The script runtimes oxplow runs what extensions and projects declare
//! in: jaq and Starlark, sandboxed in-process, and the `exec` escape hatch
//! (an external program). Collectors run in all three; effects and
//! extension command handlers run Starlark ([`scope`]).
//!
//! Collection is cross-language: report parsers defined as scripts
//! (a bundled set, plus a project's own report collectors')
//! instead of hardcoded Rust `match` arms.
//!
//! The design is **two-layer** (see `.context/collection.md`):
//!
//! 1. **Container parse (host-owned).** The host reads report file(s) and
//!    exposes normalizer helpers (`parse_xml`, `parse_json`, …) — added in a
//!    later step. Scripts never touch the filesystem, which keeps an
//!    in-process parse deterministic and trustworthy as `observed`.
//! 2. **Field mapping (collector-owned).** A *collector* maps the parsed value
//!    into a **typed output** for its kind — coverage line-sets or a test
//!    suite/case tree. The typed shapes are reused verbatim from
//!    [`oxplow_coverage`] so a collector's output is exactly what oxplow stores.
//!
//! **There is never a formless observation.** Every collector declares a
//! [`CollectorKind`]; the genericity lives in this uniform definition
//! mechanism over *typed* kinds, not in the data being a blob. A future
//! kind (perf, structure-map, …) is a new [`CollectorKind`] + parsers that
//! target it — not a new subsystem.
//!
//! A report collector (`.oxplow/project.yaml` `collectors:` with
//! `records:`) names its parser: a bundled one ([`Collector::bundled`],
//! `entry: oxplow:<name>`) or its own jaq / Starlark / exec program.

use oxplow_coverage::{AnalysisReport, CoverageReport, TestReport};
use serde::{Deserialize, Serialize};

pub mod ai;
pub mod change_diff;
pub mod exec_io;
pub mod grep;
pub mod helpers;
pub mod process_group;
pub mod runtime;
pub mod scope;
pub mod system_env;
pub mod uri;
pub mod uses;
pub mod worker;
pub mod workers;
pub use ai::{AiHost, AiOracle};
pub use change_diff::{ChangeDiffHost, ChangeDiffSource};
pub use helpers::HelperError;
use oxplow_domain::run::Budget;
pub use runtime::TreeHost;

/// A report format read in process: the report's text to what it holds.
type NativeReader = fn(&str) -> Result<CollectorOutput, CollectError>;

/// The *type* of thing a collector observes. Each kind has a fixed,
/// host-side typed output contract (see [`CollectorOutput`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CollectorKind {
    /// Per-file executed/instrumented line sets → diff coverage.
    Coverage,
    /// A suite/case tree of individual test outcomes.
    Test,
    /// A flat list of linter/analyzer findings.
    Analysis,
}

/// Which engine runs a collector's field-mapping step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CollectorRuntime {
    /// jq via `jaq` — the primary script tier for JSON→JSON reshaping.
    Jaq,
    /// Starlark — the general script tier for imperative/odd formats.
    Starlark,
    /// An external process (JSON stdin→stdout). The escape hatch; lower-trust.
    Exec,
}

/// One durable atomic fact a collector records (P7.B3) — a
/// per-subject measurement bound to a **measure**, the grain a metric spec
/// re-aggregates. `measure` is the (defined) measure key the fact lands on;
/// a fact on an undefined measure is a declare-to-collect violation the host
/// surfaces. `subject` is an optional `"kind:ref"` string;
/// `path`/`line` are the location at capture; `dims` are open author dimensions
/// carried onto the fact as `dims_json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectedFact {
    pub measure: String,
    pub value: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
    /// Reported rule/idiom this fact belongs to — populates the fact's `rule`
    /// column, which the engine reads as the `oxplow.rule` dimension (so a spec
    /// can `dim_eq` on it). The per-language idiom gauges tag each `oxplow.ast_hit`
    /// fact with the idiom slug here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// How bad a lint-like fact is (its `severity` column): what the change
    /// review ranks it by (`error` → high, `warning` → medium, `info` /
    /// `note` → info). None for a fact that isn't a finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<FactSeverity>,
    /// Free text about this one fact, kept in its `detail` column (a
    /// duplicate block's copy, `path:start-end`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Ratio components — when the measure is a ratio base, a fact
    /// may carry its own `num`/`den` so a `ratio` metric re-derives Σnum/Σden
    /// exactly (coverage %, pass rate) instead of averaging pre-divided values.
    /// Both or neither; a bare `value` fact leaves them unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub den: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dims: Option<serde_json::Map<String, serde_json::Value>>,
}

/// A lint-like fact's severity, as a collector gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FactSeverity {
    Error,
    Warning,
    Info,
    Note,
}

impl FactSeverity {
    /// The word stored in the fact's `severity` column.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
            Self::Note => "note",
        }
    }
}

/// What a fact collector's run says of its capture, beside its facts
/// (`"capture": { at?, replaces? }`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectedCapture {
    /// When the facts were true (RFC 3339): the capture is placed there,
    /// in the trend's period of that time, not at when the run ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// What the facts are the figures of (a request's URI, say): the
    /// capture takes the place of the collector's earlier captures of it,
    /// so it counts once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
}

/// A fact collector's output: its facts and what it says of its capture.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collected {
    #[serde(default)]
    pub facts: Vec<CollectedFact>,
    #[serde(default)]
    pub capture: Option<CollectedCapture>,
}

/// A fact collector's output — `{"facts": [...], "capture"?: {at?, replaces?}}`.
pub fn collected_of(value: serde_json::Value) -> Result<Collected, CollectError> {
    serde_json::from_value::<Collected>(value).map_err(|e| {
        CollectError::Shape(format!(
            "a fact collector returns {{\"facts\": [...], \"capture\"?: {{\"at\"?, \"replaces\"?}}}}: {e}"
        ))
    })
}

/// A fact collector's output as its facts alone ([`collected_of`]).
pub fn facts_of(value: serde_json::Value) -> Result<Vec<CollectedFact>, CollectError> {
    collected_of(value).map(|o| o.facts)
}

/// The typed result of running a collector. The variant is determined by the
/// collector's [`CollectorKind`] — a `Coverage` collector always yields
/// [`CollectorOutput::Coverage`], a `Test` collector always
/// [`CollectorOutput::Test`].
#[derive(Debug, Clone, PartialEq)]
pub enum CollectorOutput {
    Coverage(CoverageReport),
    Test(TestReport),
    Analysis(AnalysisReport),
}

impl CollectorOutput {
    /// The output with its file paths repo-relative to `root`, the
    /// checkout the run ran in (coverage files and analysis findings;
    /// see [`oxplow_coverage::repo_relative`]). A test report names no
    /// files.
    /// `report` is the report's own path, repo-relative.
    pub fn relative_to(self, root: &std::path::Path, report: &str) -> Self {
        match self {
            Self::Coverage(r) => Self::Coverage(r.relative_to(root, report)),
            Self::Analysis(r) => Self::Analysis(r.relative_to(root)),
            Self::Test(r) => Self::Test(r),
        }
    }

    /// The kind this output corresponds to.
    pub fn kind(&self) -> CollectorKind {
        match self {
            CollectorOutput::Coverage(_) => CollectorKind::Coverage,
            CollectorOutput::Test(_) => CollectorKind::Test,
            CollectorOutput::Analysis(_) => CollectorKind::Analysis,
        }
    }

    /// Borrow the coverage report, if this is a coverage output.
    pub fn as_coverage(&self) -> Option<&CoverageReport> {
        match self {
            CollectorOutput::Coverage(r) => Some(r),
            _ => None,
        }
    }

    /// Borrow the test report, if this is a test output.
    pub fn as_test(&self) -> Option<&TestReport> {
        match self {
            CollectorOutput::Test(r) => Some(r),
            _ => None,
        }
    }

    /// Borrow the analysis report, if this is an analysis output.
    pub fn as_analysis(&self) -> Option<&AnalysisReport> {
        match self {
            CollectorOutput::Analysis(r) => Some(r),
            _ => None,
        }
    }
}

/// Errors surfaced while resolving or running a collector.
#[derive(Debug, thiserror::Error)]
pub enum CollectError {
    /// No collector is registered for the requested format string.
    #[error("no collector registered for format \"{0}\"")]
    UnknownFormat(String),
    /// A builtin-rust parser failed to parse its input.
    #[error("parse error: {0}")]
    Parse(String),
    /// The host failed to apply a collector's declared container parser to the
    /// raw report before handing it to the transform.
    #[error("container parse error: {0}")]
    Container(String),
    /// A script tier (jaq/starlark) failed to compile or run.
    #[error("runtime error: {0}")]
    Runtime(String),
    /// The transform produced output that doesn't match the kind's schema.
    #[error("output shape error: {0}")]
    Shape(String),
    /// An `exec` collector's program failed to spawn or exited non-zero.
    #[error("exec error: {0}")]
    Exec(String),
    /// A script exceeded its time budget; its worker was stopped.
    #[error("timed out")]
    Timeout,
    /// A script asked for more memory than its cap (bytes); its worker
    /// was stopped.
    #[error("ran out of memory (its cap is {} MB)", .0 / (1024 * 1024))]
    MemoryExceeded(u64),
    /// The run was cancelled; its worker was stopped.
    #[error("cancelled")]
    Cancelled,
    /// The script's worker ended without answering.
    #[error("the script's worker died: {0}")]
    WorkerDied(String),
    /// oxplow couldn't start its script worker: the script never ran.
    #[error("oxplow couldn't run the script: {0}")]
    NoWorker(String),
}

impl CollectError {
    /// The failure is oxplow's own, not the script's: it never ran.
    pub fn is_oxplows(&self) -> bool {
        matches!(self, CollectError::NoWorker(_))
    }
}

impl From<HelperError> for CollectError {
    fn from(e: HelperError) -> Self {
        CollectError::Container(e.to_string())
    }
}

/// How a raw report is pre-parsed (in the script worker, under its cap) into the JSON value a transform
/// receives. Builtin-rust collectors ignore this (they take raw content);
/// external-exec also receives raw content on stdin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CollectorInput {
    /// Raw report text, handed to the transform as a JSON string.
    #[default]
    Text,
    /// Parsed as JSON.
    Json,
    /// Parsed via [`helpers::parse_xml`] into the explicit element tree.
    Xml,
    /// Parsed via [`helpers::lcov_records`] into an array of records.
    Lcov,
    /// Split into an array of line strings.
    Lines,
}

/// Parse a report's text in a collector's `report.format` (`text`,
/// `json`, `xml`, `lcov` or `lines`): what a collector gets as
/// `input.report`.
pub fn parse_report(format: &str, content: &str) -> Result<serde_json::Value, CollectError> {
    CollectorInput::named(format)
        .ok_or_else(|| CollectError::UnknownFormat(format.to_string()))?
        .parse(content)
}

impl CollectorInput {
    /// The container parser a `report.format` names (`text`, `json`, `xml`,
    /// `lcov`, `lines`).
    pub fn named(format: &str) -> Option<Self> {
        Some(match format {
            "text" => CollectorInput::Text,
            "json" => CollectorInput::Json,
            "xml" => CollectorInput::Xml,
            "lcov" => CollectorInput::Lcov,
            "lines" => CollectorInput::Lines,
            _ => return None,
        })
    }

    /// Apply this container parser to raw report `content`.
    pub(crate) fn parse(self, content: &str) -> Result<serde_json::Value, CollectError> {
        Ok(match self {
            CollectorInput::Text => serde_json::Value::String(content.to_string()),
            CollectorInput::Json => helpers::parse_json(content)?,
            CollectorInput::Xml => helpers::parse_xml(content)?,
            CollectorInput::Lcov => helpers::lcov_records(content),
            CollectorInput::Lines => helpers::lines(content),
        })
    }
}

/// How a collector runs.
#[derive(Clone)]
enum Runner {
    /// A jq program (jaq). The worker pre-parses content via `input`, runs the
    /// program, then deserializes the result into the collector's kind.
    Jaq {
        input: CollectorInput,
        program: String,
    },
    /// A Starlark `transform(input)` script. Same pre-parse + deserialize flow.
    Starlark {
        input: CollectorInput,
        script: String,
    },
    /// An external program (`argv`): raw content on stdin, kind JSON on stdout.
    Exec { argv: Vec<String> },
    /// A bundled parser written in Rust, run in this process: pure and
    /// linear, with no script worker to spawn and no JSON to round-trip.
    Native(fn(&str) -> Result<CollectorOutput, CollectError>),
}

/// An executable report parser: its name, kind and a way to run it.
#[derive(Clone)]
pub struct Collector {
    name: String,
    kind: CollectorKind,
    runtime: CollectorRuntime,
    runner: Runner,
    budget: Budget,
    authority: Option<oxplow_domain::run::RunContext>,
    location: Option<runtime::ExecLocation>,
}

impl Collector {
    fn new(
        name: impl Into<String>,
        kind: CollectorKind,
        runtime: CollectorRuntime,
        runner: Runner,
    ) -> Self {
        Collector {
            name: name.into(),
            kind,
            runtime,
            runner,
            budget: Budget::default(),
            authority: None,
            location: None,
        }
    }

    /// A bundled parser by its name (`junit`, `lcov`, …), named
    /// `oxplow.<name>`: what the config's one table
    /// (`oxplow_config::collectors::BUNDLED_PARSERS`) says it is.
    pub fn bundled(name: &str) -> Option<Self> {
        use oxplow_config::collectors::Records;
        let p = oxplow_config::collectors::bundled_parser(name)?;
        let kind = match p.records {
            Records::Tests => CollectorKind::Test,
            Records::Coverage => CollectorKind::Coverage,
            Records::Analysis => CollectorKind::Analysis,
        };
        // The report formats a whole project's size makes large have a
        // native parser, tested against the jq program (which stays the
        // reference): it read a 12 MB lcov in seconds, and held about twenty
        // times the size of an XML report, past a worker's 512 MB.
        let native: Option<NativeReader> = match p.name {
            "lcov" => Some(|c| Ok(CollectorOutput::Coverage(helpers::lcov_coverage(c)))),
            "cobertura" => Some(|c| Ok(CollectorOutput::Coverage(helpers::cobertura_coverage(c)?))),
            "jacoco" => Some(|c| Ok(CollectorOutput::Coverage(helpers::jacoco_coverage(c)?))),
            "junit" => Some(|c| Ok(CollectorOutput::Test(helpers::junit_tests(c)?))),
            _ => None,
        };
        if let Some(parse) = native {
            return Some(Self::new(
                format!("oxplow.{}", p.name),
                kind,
                CollectorRuntime::Jaq,
                Runner::Native(parse),
            ));
        }
        let input = CollectorInput::named(p.format)?;
        Some(Self::jaq(
            format!("oxplow.{}", p.name),
            kind,
            input,
            p.program,
        ))
    }

    /// Construct a jaq (jq) collector: the worker pre-parses content via `input`,
    /// then runs `program` and deserializes the result into `kind`.
    pub fn jaq(
        name: impl Into<String>,
        kind: CollectorKind,
        input: CollectorInput,
        program: impl Into<String>,
    ) -> Self {
        Self::new(
            name,
            kind,
            CollectorRuntime::Jaq,
            Runner::Jaq {
                input,
                program: program.into(),
            },
        )
    }

    /// Construct a Starlark collector (`def transform(input): …`).
    pub fn starlark(
        name: impl Into<String>,
        kind: CollectorKind,
        input: CollectorInput,
        script: impl Into<String>,
    ) -> Self {
        Self::new(
            name,
            kind,
            CollectorRuntime::Starlark,
            Runner::Starlark {
                input,
                script: script.into(),
            },
        )
    }

    /// Construct an external-exec collector. `argv[0]` is the program.
    pub fn exec(
        name: impl Into<String>,
        kind: CollectorKind,
        argv: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self::new(
            name,
            kind,
            CollectorRuntime::Exec,
            Runner::Exec {
                argv: argv.into_iter().map(Into::into).collect(),
            },
        )
    }

    /// Pin the live host authority an external run checks.
    pub fn with_authority(mut self, run: oxplow_domain::run::RunContext) -> Self {
        self.authority = Some(run);
        self
    }

    /// Run from a host-owned approved code copy, with an explicit project path.
    pub fn with_exec_location(mut self, location: runtime::ExecLocation) -> Self {
        self.location = Some(location);
        self
    }

    /// Override the budget for the script tiers.
    pub fn with_budget(mut self, budget: Budget) -> Self {
        self.budget = budget;
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn kind(&self) -> CollectorKind {
        self.kind
    }

    pub fn runtime(&self) -> CollectorRuntime {
        self.runtime
    }

    /// What a script runner sends its worker for `content`; `None` for the
    /// others.
    fn script_run(&self, content: &str) -> Option<crate::workers::ScriptRun<'static>> {
        use crate::workers::ScriptRun;
        match &self.runner {
            Runner::Jaq { input, program } => Some(
                ScriptRun::jaq(program, serde_json::Value::String(content.into()))
                    .parsed_as(*input),
            ),
            Runner::Starlark { input, script } => Some(
                ScriptRun::starlark(script, serde_json::Value::String(content.into()))
                    .parsed_as(*input),
            ),
            _ => None,
        }
    }

    /// Run the collector against raw report `content`, producing typed output.
    /// The script tiers run in a script worker within the budget (stopped
    /// past it); exec is its own child process and is tagged lower-trust by
    /// the caller.
    pub fn run(&self, content: &str) -> Result<CollectorOutput, CollectError> {
        use crate::workers::shared;
        let kind = self.kind;
        match &self.runner {
            Runner::Jaq { .. } | Runner::Starlark { .. } => {
                let run = self.script_run(content).expect("a script runner");
                let raw = shared().run(&self.budget, run, None)?;
                runtime::value_to_output(kind, raw.value)
            }
            Runner::Exec { argv } => {
                let run = self.authority.as_ref().ok_or_else(|| {
                    CollectError::Exec("external parser has no host authority".into())
                })?;
                let raw = runtime::run_exec_authorized_at(
                    &self.budget,
                    argv,
                    content,
                    &|| run.check_authority(),
                    self.location.as_ref(),
                )?;
                runtime::value_to_output(kind, raw)
            }
            Runner::Native(parse) => parse(content),
        }
    }
}

impl std::fmt::Debug for Collector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Collector")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("runtime", &self.runtime)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A script collector's report goes to its worker as text, with the
    /// format to parse it in there, under the worker's memory cap: parsed
    /// here, a large report's tree (many times its text) grew the daemon
    /// past gigabytes.
    #[test]
    fn a_report_is_parsed_in_the_worker() {
        for (input, report) in [(CollectorInput::Xml, "<a/>"), (CollectorInput::Json, "[1]")] {
            let c = Collector::jaq("t", CollectorKind::Analysis, input, ".");
            let run = c.script_run(report).unwrap();
            assert_eq!(run.input, serde_json::Value::String(report.into()));
            assert_eq!(run.parse, Some(input));
        }
    }

    /// A report that doesn't parse fails as a container error, its
    /// message the parser's, from the worker as it was from here.
    #[test]
    fn a_report_that_does_not_parse_fails_as_a_container_error() {
        let c = Collector::jaq("t", CollectorKind::Analysis, CollectorInput::Json, ".");
        let got = c.run("{not json");
        assert!(
            matches!(&got, Err(CollectError::Container(m)) if m.contains("key must be a string")),
            "{got:?}"
        );
    }

    /// Run the bundled parser `name` over `content`.
    fn bundled(name: &str, content: &str) -> Result<CollectorOutput, CollectError> {
        Collector::bundled(name)
            .unwrap_or_else(|| panic!("no bundled parser `{name}`"))
            .run(content)
    }

    /// A tool's parser is its pack's jaq file (`extensions/oxplow-rust`,
    /// `oxplow-typescript`), run as a collector of that pack would: `lines` or
    /// `json` pre-parsed input, analysis findings out.
    fn pack_parser(
        program: &str,
        format: &str,
        content: &str,
    ) -> Result<CollectorOutput, CollectError> {
        Collector::jaq(
            "pack",
            CollectorKind::Analysis,
            CollectorInput::named(format).expect("a format oxplow reads"),
            program,
        )
        .run(content)
    }

    const CLIPPY_JQ: &str =
        include_str!("../../../extensions/oxplow-rust/collectors/rust/clippy.jq");
    const ESLINT_JQ: &str =
        include_str!("../../../extensions/oxplow-typescript/collectors/ts/eslint.jq");

    /// every bundled parser is a jaq program of what it records,
    /// reading a format oxplow pre-parses; an unknown name is none.
    #[test]
    fn the_bundled_parsers_are_named() {
        use oxplow_config::collectors::Records;
        for p in oxplow_config::collectors::BUNDLED_PARSERS {
            let c = Collector::bundled(p.name).unwrap_or_else(|| panic!("{}", p.name));
            let kind = match p.records {
                Records::Tests => CollectorKind::Test,
                Records::Coverage => CollectorKind::Coverage,
                Records::Analysis => CollectorKind::Analysis,
            };
            assert_eq!(c.kind(), kind, "{}", p.name);
            assert_eq!(c.runtime(), CollectorRuntime::Jaq);
            assert_eq!(c.name(), format!("oxplow.{}", p.name));
        }
        assert!(Collector::bundled("clover").is_none());
    }

    const COBERTURA: &str = r#"<?xml version="1.0"?>
<coverage>
  <packages><package><classes>
    <class filename="src/a.rs"><lines>
      <line number="1" hits="1"/>
      <line number="2" hits="0"/>
    </lines></class>
  </classes></package></packages>
</coverage>"#;

    const JUNIT: &str = r#"<testsuites>
  <testsuite name="s"><testcase classname="m" name="t1"/></testsuite>
</testsuites>"#;

    // bun nests file-suite → describe-suite → testcase. The case must be
    // counted ONCE (under its immediate parent), not under both levels.
    const JUNIT_NESTED: &str = r#"<testsuites failures="1">
  <testsuite name="src/format.test.ts" file="src/format.test.ts">
    <testsuite name="describe block">
      <testcase classname="describe block" name="fails"><failure message="x"/></testcase>
    </testsuite>
  </testsuite>
</testsuites>"#;

    #[test]
    fn builtin_collector_runs_and_yields_typed_output() {
        let out = bundled("cobertura", COBERTURA).expect("parses");
        let cov = out.as_coverage().expect("coverage output");
        let f = cov.files.get("src/a.rs").expect("file present");
        assert!(f.instrumented.contains(&1) && f.instrumented.contains(&2));
        assert!(f.covered.contains(&1) && !f.covered.contains(&2));

        let out = bundled("junit", JUNIT).expect("parses");
        let test = out.as_test().expect("test output");
        assert_eq!(test.suites.len(), 1);
        assert_eq!(test.suites[0].cases.len(), 1);
    }

    fn failure_report(cases: &str) -> String {
        format!("<testsuites><testsuite name=\"s\">{cases}</testsuite></testsuites>")
    }

    fn messages(report: &str) -> Vec<(String, Option<String>)> {
        let out = bundled("junit", report).expect("parses");
        out.as_test().expect("tests").suites[0]
            .cases
            .iter()
            .map(|c| (c.name.clone(), c.message.clone()))
            .collect()
    }

    /// A failed case keeps what the report said went wrong — the failure's
    /// `message` and its body (the assertion and where it happened) — and a
    /// case that didn't fail keeps nothing.
    #[test]
    fn a_failed_case_keeps_its_message_and_location() {
        let got = messages(&failure_report(
            r#"<testcase classname="c" name="boom"><failure message="assertion failed: left == right" type="AssertionError">thread panicked at src/a.rs:12:5</failure></testcase>
               <testcase classname="c" name="errored"><error message="boom"/></testcase>
               <testcase classname="c" name="bodyonly"><failure>just a body</failure></testcase>
               <testcase classname="c" name="empty"><failure/></testcase>
               <testcase classname="c" name="ok"/>
               <testcase classname="c" name="skipped"><skipped message="not today"/></testcase>"#,
        ));
        assert_eq!(
            got,
            vec![
                (
                    "boom".to_string(),
                    Some(
                        "assertion failed: left == right\nthread panicked at src/a.rs:12:5"
                            .to_string()
                    )
                ),
                ("errored".to_string(), Some("boom".to_string())),
                ("bodyonly".to_string(), Some("just a body".to_string())),
                ("empty".to_string(), None),
                ("ok".to_string(), None),
                ("skipped".to_string(), None),
            ]
        );
    }

    /// Each message is cut at `MAX_MESSAGE_BYTES`, on a character boundary,
    /// and a run keeps at most `MAX_MESSAGE_BYTES_PER_RUN` of them: a report
    /// with a thousand failures, or one huge one, can't grow the capture
    /// without bound. Later failures keep their status and lose the message.
    #[test]
    fn failure_messages_are_bounded_per_message_and_per_run() {
        use crate::runtime::{MAX_MESSAGE_BYTES, MAX_MESSAGE_BYTES_PER_RUN};
        let big = "é".repeat(MAX_MESSAGE_BYTES); // 2 bytes a character
        let many: String = (0..200)
            .map(|i| {
                format!(
                    r#"<testcase classname="c" name="t{i}"><failure>{big}</failure></testcase>"#
                )
            })
            .collect();
        let got = messages(&failure_report(&many));
        let kept: Vec<&String> = got.iter().filter_map(|(_, m)| m.as_ref()).collect();
        assert!(!kept.is_empty() && kept.len() < got.len());
        assert!(kept
            .iter()
            .all(|m| m.len() <= MAX_MESSAGE_BYTES + '…'.len_utf8()));
        assert!(kept.iter().all(|m| m.ends_with('…')), "cut ones say so");
        let total: usize = kept.iter().map(|m| m.len()).sum();
        assert!(
            total <= MAX_MESSAGE_BYTES_PER_RUN + kept.len() * '…'.len_utf8(),
            "{total}"
        );
        // The earliest failures are the ones kept.
        assert!(got.iter().take(kept.len()).all(|(_, m)| m.is_some()));
        assert!(got.last().unwrap().1.is_none());
    }

    #[test]
    fn nested_junit_counts_each_case_once() {
        // a nested testcase must not be double-counted under both
        // its file-suite and its describe-suite.
        let out = bundled("junit", JUNIT_NESTED).expect("parses");
        let test = out.as_test().expect("test output");
        let total: usize = test.suites.iter().map(|s| s.cases.len()).sum();
        assert_eq!(
            total, 1,
            "nested testcase counted once, not per suite level"
        );
    }

    #[test]
    fn jaq_collector_runs_end_to_end_with_xml_input() {
        // The worker pre-parses XML → tree, jaq maps it to coverage output.
        let program = r#"{ files: { (.attrs.file): { instrumented: [1, 2], covered: [1] } } }"#;
        let c = Collector::jaq(
            "xcov",
            CollectorKind::Coverage,
            CollectorInput::Xml,
            program,
        );
        let out = c.run(r#"<cov file="src/a.rs"/>"#).expect("runs");
        let cov = out.as_coverage().expect("coverage");
        let f = cov.files.get("src/a.rs").expect("file");
        assert_eq!(f.instrumented.len(), 2);
        assert!(f.covered.contains(&1));
    }

    #[test]
    fn jaq_analysis_collector_runs_end_to_end() {
        // A jaq analysis collector over JSON input → typed AnalysisReport.
        let program = r#"{ findings: [ .[] | { path: .file, line: .ln, severity: .lvl, rule: .lint, message: .msg } ] }"#;
        let c = Collector::jaq(
            "lint",
            CollectorKind::Analysis,
            CollectorInput::Json,
            program,
        );
        let out = c
            .run(r#"[{"file":"src/a.rs","ln":3,"lvl":"error","lint":"E1","msg":"boom"}]"#)
            .expect("runs");
        assert_eq!(out.kind(), CollectorKind::Analysis);
        let report = out.as_analysis().expect("analysis");
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].path, "src/a.rs");
        assert_eq!(
            report.findings[0].severity,
            oxplow_coverage::Severity::Error
        );
    }

    /// A fact script's facts over a file map, with the default budget.
    fn facts(script: &str, map: std::collections::HashMap<String, String>) -> Vec<CollectedFact> {
        facts_in(script, map, oxplow_code_metrics::for_tests::shipped())
    }

    /// [`facts`] over `languages` (a set that leaves some paths out).
    fn facts_in(
        script: &str,
        map: std::collections::HashMap<String, String>,
        languages: oxplow_code_metrics::Languages,
    ) -> Vec<CollectedFact> {
        let hosts = runtime::Hosts {
            tree: Some(TreeHost::new(map)),
            languages: std::sync::Arc::new(languages),
            ..runtime::Hosts::default()
        };
        runtime::run_starlark_hosted(script, &serde_json::json!({}), &hosts)
            .and_then(facts_of)
            .expect("runs")
    }

    #[test]
    fn a_jaq_fact_script_reads_its_report() {
        let raw = runtime::run_jaq(
            r#"{ facts: [ { measure: "acme.loc", value: (.report.lines | length), dims: { "oxplow.language": "rust" } } ] }"#,
            &serde_json::json!({ "report": { "lines": [1, 2, 3, 4] } }),
        )
        .expect("runs");
        let facts = facts_of(raw).expect("facts");
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].value, 4.0);
        assert_eq!(
            facts[0].dims.as_ref().unwrap()["oxplow.language"],
            serde_json::json!("rust")
        );
        // Anything but `facts` is refused.
        let err = facts_of(serde_json::json!({ "samples": [] })).unwrap_err();
        assert!(err.to_string().contains("facts"), "{err}");
    }

    /// A lint-like fact says how bad it is: `error`, `warning`, `info` or
    /// `note` (what the review ranks it by). Another word fails the run,
    /// naming the four, rather than being dropped.
    #[test]
    fn a_fact_carries_its_severity_and_a_wrong_one_fails() {
        let facts = facts_of(serde_json::json!({ "facts": [
            { "measure": "oxplow.ast_hit", "value": 1, "rule": "todo", "severity": "error", "path": "a.rs", "line": 3 },
            { "measure": "oxplow.ast_hit", "value": 1, "rule": "unwrap" }
        ] }))
        .expect("facts");
        assert_eq!(facts[0].severity, Some(FactSeverity::Error));
        assert_eq!(facts[0].severity.unwrap().as_str(), "error");
        assert_eq!(facts[1].severity, None);
        let err = facts_of(serde_json::json!({ "facts": [
            { "measure": "oxplow.ast_hit", "value": 1, "severity": "fatal" }
        ] }))
        .unwrap_err();
        assert!(err.to_string().contains("warning"), "{err}");
    }

    /// A fact collector may say what its run's capture is beside its facts:
    /// the time its facts are placed at and what they are the figures of
    /// (the capture takes the place of its earlier ones of it).
    #[test]
    fn a_fact_collectors_output_may_place_and_name_its_capture() {
        let out = collected_of(serde_json::json!({
            "facts": [{ "measure": "acme.cost", "value": 3 }],
            "capture": { "at": "2026-01-05T09:00:00Z", "replaces": "oxplow:oxplow/request?id=req1" },
        }))
        .expect("collected");
        assert_eq!(out.facts.len(), 1);
        assert_eq!(
            out.capture,
            Some(CollectedCapture {
                at: Some("2026-01-05T09:00:00Z".into()),
                replaces: Some("oxplow:oxplow/request?id=req1".into()),
            })
        );
        assert_eq!(
            collected_of(serde_json::json!({ "facts": [] }))
                .unwrap()
                .capture,
            None
        );
        let err = collected_of(serde_json::json!({ "capture": { "when": "x" } })).unwrap_err();
        assert!(err.to_string().contains("capture"), "{err}");
    }

    #[test]
    fn a_fact_script_reads_snapshot_files_and_queries_ast() {
        // The headline capability: a tree script walks the snapshot file map
        // via files() and counts AST nodes via ast_query().
        let script = r#"
def transform(input):
    n = 0
    for f in files("**/*.rs"):
        n += len(ast_query(f["text"], "rust", "(unsafe_block) @u"))
    return {"facts": [{"measure": "acme.unsafe", "value": n, "subject": "tree:."}]}
"#;
        let mut map = std::collections::HashMap::new();
        map.insert(
            "src/a.rs".to_string(),
            "fn a() { unsafe { x(); } }\nfn b() { unsafe { y(); } }".to_string(),
        );
        map.insert("src/b.rs".to_string(), "fn c() { let z = 1; }".to_string());
        // A non-Rust file the glob must skip.
        map.insert("README.md".to_string(), "unsafe { not code }".to_string());
        let out = facts(script, map);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].value, 2.0, "two unsafe blocks across .rs");
        assert_eq!(out[0].subject.as_deref(), Some("tree:."));
    }

    #[test]
    fn code_metrics_names_each_function_by_its_symbol_ref() {
        // A function's id, ref, container and kind come from the same
        // extraction `v_symbol` is built from: overloads are two functions.
        let script = r#"
def transform(input):
    facts = []
    for f in source_files():
        for m in code_metrics(f["text"], f["language"], f["path"]):
            facts.append({"measure": "acme.params", "value": m["parameter_count"], "subject": m["uri"], "dims": {"acme.kind": m["kind"], "acme.container": m["container"] or "-", "acme.id": m["id"]}})
    return {"facts": facts}
"#;
        let mut map = std::collections::HashMap::new();
        map.insert(
            "src/Parser.java".to_string(),
            "class Parser {\n  void parse(String s) {}\n  void parse(int n) {}\n}\n".to_string(),
        );
        let out = facts(script, map);
        let mut subjects: Vec<_> = out.iter().filter_map(|f| f.subject.clone()).collect();
        subjects.sort();
        assert_eq!(
            subjects,
            vec![
                "oxplow:oxplow/symbol?path=src/Parser.java&symbol=Parser::parse(String)"
                    .to_string(),
                "oxplow:oxplow/symbol?path=src/Parser.java&symbol=Parser::parse(int)".to_string(),
            ]
        );
        let dims = out[0].dims.as_ref().unwrap();
        assert_eq!(dims["acme.kind"], serde_json::json!("method"));
        assert_eq!(dims["acme.container"], serde_json::json!("Parser"));
    }

    /// `grep_tree_many(names)` is `grep_tree` for each name in one pass over
    /// the tree: the same hits per name, in path then line order, each name
    /// limited by `max`, a name with none an empty list.
    #[test]
    fn grep_tree_many_searches_each_name_in_one_pass() {
        let map: std::collections::HashMap<String, String> = [
            ("src/a.rs", "fn foo() {}\nlet food = 1;\nfoo(); bar();\n"),
            ("src/b.rs", "  call(foo)  \n"),
        ]
        .into_iter()
        .map(|(p, t)| (p.to_string(), t.to_string()))
        .collect();
        let hosts = runtime::Hosts {
            tree: Some(TreeHost::new(map)),
            ..runtime::Hosts::default()
        };
        let run = |script: &str| {
            runtime::run_starlark_hosted(script, &serde_json::json!({}), &hosts).unwrap()
        };
        let each = "def transform(x):\n    got = grep_tree_many([\"foo\", \"bar\", \"none\"])\n    return {n: [\"%s:%d\" % (h[\"path\"], h[\"line\"]) for h in got[n]] for n in got}\n";
        assert_eq!(
            run(each),
            serde_json::json!({
                "foo": ["src/a.rs:1", "src/a.rs:3", "src/b.rs:1"],
                "bar": ["src/a.rs:3"],
                "none": []
            })
        );
        let one_by_one =
            "def transform(x):\n    return [len(grep_tree(n)) for n in [\"foo\", \"bar\"]]\n";
        assert_eq!(run(one_by_one), serde_json::json!([3, 1]));
        let limited =
            "def transform(x):\n    return len(grep_tree_many([\"foo\"], max = 2)[\"foo\"])\n";
        assert_eq!(run(limited), serde_json::json!(2));
    }

    /// `grep_tree` finds whole words (or a regex) in the run's tree, in
    /// path then line order, limited by `paths` and `max`, and needs the tree.
    #[test]
    fn grep_tree_searches_the_run_tree() {
        let map: std::collections::HashMap<String, String> = [
            ("src/a.rs", "fn foo() {}\nlet food = 1;\nfoo();\n"),
            ("src/b.rs", "  call(foo)  \n"),
            ("docs/x.md", "foo\n"),
        ]
        .into_iter()
        .map(|(p, t)| (p.to_string(), t.to_string()))
        .collect();
        let hosts = runtime::Hosts {
            tree: Some(TreeHost::new(map)),
            ..runtime::Hosts::default()
        };
        let run = |script: &str| {
            runtime::run_starlark_hosted(script, &serde_json::json!({}), &hosts).unwrap()
        };
        let summary = "def transform(x):\n    return [\"%s:%d\" % (h[\"path\"], h[\"line\"]) for h in grep_tree(\"foo\")]\n";
        assert_eq!(
            run(summary),
            serde_json::json!(["docs/x.md:1", "src/a.rs:1", "src/a.rs:3", "src/b.rs:1"]),
            "whole words only, in order"
        );
        let narrowed = "def transform(x):\n    return [h[\"text\"] for h in grep_tree(\"foo\", paths = [\"src/b.rs\"])]\n";
        assert_eq!(
            run(narrowed),
            serde_json::json!(["call(foo)"]),
            "trimmed text"
        );
        let limited = "def transform(x):\n    return len(grep_tree(\"foo\", max = 2))\n";
        assert_eq!(run(limited), serde_json::json!(2));
        let regex = "def transform(x):\n    return len(grep_tree(\"fo+d\", regex = True))\n";
        assert_eq!(run(regex), serde_json::json!(1));
        let bad = runtime::run_starlark_hosted(
            "def transform(x):\n    return grep_tree(\"(\", regex = True)\n",
            &serde_json::json!({}),
            &hosts,
        )
        .unwrap_err()
        .to_string();
        assert!(bad.contains("bad pattern"), "{bad}");
        let err = runtime::run_starlark(
            "def transform(x):\n    return grep_tree(\"foo\")\n",
            &serde_json::json!({}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("`grep_tree()` needs `tree.read`"), "{err}");
    }

    #[test]
    fn source_files_and_markers_builtins_are_language_agnostic() {
        // A single script sweeps source_files() (each tagged with language) and
        // counts TODO/FIXME markers per file via the markers() capability — no
        // language named in the script.
        let script = r#"
def transform(input):
    by_lang = {}
    for f in source_files():
        lang = f["language"]
        c = len(markers(f["text"], lang))
        if c > 0:
            by_lang[lang] = by_lang.get(lang, 0) + c
    return {"facts": [{"measure": "acme.todo", "value": by_lang[lang], "dims": {"oxplow.language": lang}} for lang in sorted(by_lang)]}
"#;
        let mut map = std::collections::HashMap::new();
        map.insert(
            "src/a.rs".to_string(),
            "// TODO one\nfn a() {}\n".to_string(),
        );
        map.insert(
            "src/b.ts".to_string(),
            "// FIXME two\n// TODO three\nexport const x = 1;\n".to_string(),
        );
        map.insert(
            "core.clj".to_string(),
            "; TODO four\n(defn f [])\n".to_string(),
        );
        // Non-source file (skipped by source_files) — its "TODO" must not count.
        map.insert("README.md".to_string(), "TODO not code\n".to_string());
        let by_lang: Vec<(String, f64)> = facts(script, map)
            .into_iter()
            .map(|f| {
                (
                    f.dims.unwrap()["oxplow.language"]
                        .as_str()
                        .unwrap()
                        .to_string(),
                    f.value,
                )
            })
            .collect();
        assert_eq!(
            by_lang,
            vec![
                ("clojure".to_string(), 1.0),
                ("rust".to_string(), 1.0),
                ("typescript".to_string(), 2.0)
            ],
            "4 markers across rust/ts/clojure, README skipped"
        );
    }

    #[test]
    fn source_files_skips_generated_artifacts() {
        // codegen output (a path of the `generated` file kind, which the set
        // carries, or a do-not-edit header) must not enter the code-shape
        // corpus — a 3k-line bindings file read as one giant "function"
        // dominates every tail metric.
        let script = r#"
def transform(input):
    return {"facts": [{"measure": "acme.files", "value": len(source_files())}]}
"#;
        let mut map = std::collections::HashMap::new();
        map.insert("src/a.rs".to_string(), "fn a() {}\n".to_string());
        map.insert(
            "src/generated/bindings.ts".to_string(),
            "export const x = 1;\n".to_string(),
        );
        map.insert(
            "src/api.ts".to_string(),
            "// This file has been generated by Tauri Specta. Do not edit this file manually.\nexport const y = 1;\n".to_string(),
        );
        let languages = oxplow_code_metrics::for_tests::shipped()
            .with_excluded(vec!["**/generated/**".into(), "vendor/**".into()]);
        map.insert("vendor/lib.rs".to_string(), "fn v() {}\n".to_string());
        assert_eq!(
            facts_in(script, map.clone(), languages)[0].value,
            1.0,
            "only the hand-written file survives"
        );
        assert_eq!(
            facts(script, map)[0].value,
            3.0,
            "with no file kinds given, only the header marks a file generated"
        );
    }

    /// A run not given the tree is told so, never handed an empty one
    /// that would read as "no files".
    #[test]
    fn files_without_the_tree_is_refused_not_empty() {
        let err = runtime::run_starlark(
            "def transform(input):\n    return {\"facts\": [{\"measure\": \"acme.n\", \"value\": len(files(\"**/*\"))}]}\n",
            &serde_json::json!({}),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("`files()` needs `tree.read` in this script's `needs`"),
            "{err}"
        );
    }

    #[test]
    fn starlark_collector_runs_end_to_end_with_xml_input() {
        let script = "def transform(input):\n    return {\"suites\": [{\"name\": input[\"tag\"], \"cases\": []}]}\n";
        let c = Collector::starlark("xtest", CollectorKind::Test, CollectorInput::Xml, script);
        let out = c.run("<suite/>").expect("runs");
        assert_eq!(out.as_test().expect("test").suites[0].name, "suite");
    }

    #[cfg(unix)]
    #[test]
    fn exec_collector_round_trips_stdin_to_stdout() {
        // `cat` echoes the (already kind-shaped) JSON from stdin to stdout.
        let c = Collector::exec("e", CollectorKind::Test, ["cat"]).with_authority(
            oxplow_domain::run::RunContext::core(
                oxplow_domain::Actor::System,
                oxplow_domain::run::Mode::External,
            ),
        );
        let out = c
            .run(r#"{"suites":[{"name":"s","cases":[]}]}"#)
            .expect("runs");
        assert_eq!(out.as_test().expect("test").suites[0].name, "s");
    }

    // ---- golden: bundled jaq parsers reproduce the Rust parsers exactly ----

    const GOLD_COBERTURA: &str = r#"<?xml version="1.0"?>
<coverage>
  <packages>
    <package name="p">
      <classes>
        <class name="Foo" filename="src/foo.rs">
          <methods>
            <method name="a" signature="()V" line-rate="1.0" branch-rate="1.0">
              <lines><line number="1" hits="3"/></lines>
            </method>
            <method name="b" signature="()V" line-rate="0.0" branch-rate="0.0">
              <lines><line number="2" hits="0"/></lines>
            </method>
          </methods>
          <lines>
            <line number="1" hits="3" branch="true" condition-coverage="100% (2/2)"/>
            <line number="2" hits="0" branch="true" condition-coverage="0% (0/2)"/>
            <line number="5" hits="1"/>
          </lines>
        </class>
        <class name="Bar" filename="src/bar.rs">
          <lines>
            <line number="10" hits="0"/>
          </lines>
        </class>
      </classes>
    </package>
  </packages>
</coverage>"#;

    const GOLD_LCOV: &str = "TN:\nSF:src/foo.rs\nFNF:2\nFNH:2\nDA:1,3\nDA:2,0\nDA:5,1\nBRF:4\nBRH:3\nend_of_record\nSF:src/bar.rs\nDA:10,0\nend_of_record\n";

    const GOLD_JACOCO: &str = r#"<?xml version="1.0"?>
<report name="r">
  <package name="com/example">
    <sourcefile name="Foo.java">
      <line nr="1" mi="0" ci="4"/>
      <line nr="2" mi="3" ci="0"/>
      <counter type="BRANCH" missed="1" covered="3"/>
      <counter type="METHOD" missed="0" covered="2"/>
      <counter type="LINE" missed="1" covered="1"/>
    </sourcefile>
  </package>
  <package name="">
    <sourcefile name="Root.java">
      <line nr="7" mi="0" ci="1"/>
    </sourcefile>
  </package>
</report>"#;

    const GOLD_JUNIT_NEXTEST: &str = r#"<?xml version="1.0"?>
<testsuites>
  <testsuite name="oxplow-app" tests="3" failures="1" skipped="1" time="0.42">
    <testcase classname="oxplow_app::collection" name="detect_test_run" time="0.001"/>
    <testcase classname="oxplow_app::collection" name="ingest_coverage" time="0.05">
      <failure message="assert failed">left != right</failure>
    </testcase>
    <testcase classname="oxplow_app::collection" name="flaky">
      <skipped/>
    </testcase>
  </testsuite>
</testsuites>"#;

    const GOLD_JUNIT_PYTEST: &str = r#"<testsuite name="pytest" tests="1">
  <testcase classname="tests.test_foo.TestBar" name="test_baz" time="0.01"/>
</testsuite>"#;

    // Committed expected values (the bundled jaq parsers are the only parser;
    // these golden fixtures pin their output — no live Rust-parser oracle).
    fn cov(files: &[(&str, &[u32], &[u32])]) -> CoverageReport {
        let mut report = CoverageReport::default();
        for (path, instrumented, covered) in files {
            report.files.insert(
                (*path).to_string(),
                oxplow_coverage::FileCoverage {
                    instrumented: instrumented.iter().copied().collect(),
                    covered: covered.iter().copied().collect(),
                    // Line-only helper; branch/function set per-file in the tests
                    // that exercise them.
                    ..Default::default()
                },
            );
        }
        report
    }

    fn case(
        classname: &str,
        name: &str,
        status: oxplow_coverage::TestStatus,
        time_ms: Option<u64>,
    ) -> oxplow_coverage::TestCase {
        oxplow_coverage::TestCase {
            classname: classname.into(),
            name: name.into(),
            status,
            time_ms,
            message: None,
        }
    }

    /// Set a file's branch/function counts on an expected report (line-only
    /// `cov` leaves them 0). `(bf, bh, ff, fh)`.
    fn set_bf(report: &mut CoverageReport, path: &str, bf: u32, bh: u32, ff: u32, fh: u32) {
        let f = report.files.get_mut(path).expect("file present");
        f.branches_found = bf;
        f.branches_hit = bh;
        f.functions_found = ff;
        f.functions_hit = fh;
    }

    #[test]
    fn builtin_cobertura_parser_produces_expected_coverage() {
        let out = bundled("cobertura", GOLD_COBERTURA).expect("parser runs");
        let mut expected = cov(&[
            ("src/foo.rs", &[1, 2, 5], &[1, 5]),
            ("src/bar.rs", &[10], &[]),
        ]);
        // Branch: (2/2)+(0/2) → 4 found / 2 hit. Methods: 2, one with line-rate>0.
        set_bf(&mut expected, "src/foo.rs", 4, 2, 2, 1);
        assert_eq!(out.as_coverage().unwrap(), &expected);
    }

    #[test]
    fn builtin_lcov_parser_produces_expected_coverage() {
        let out = bundled("lcov", GOLD_LCOV).expect("parser runs");
        let mut expected = cov(&[
            ("src/foo.rs", &[1, 2, 5], &[1, 5]),
            ("src/bar.rs", &[10], &[]),
        ]);
        // BRF:4 BRH:3 FNF:2 FNH:2 on the foo record; bar has none → 0.
        set_bf(&mut expected, "src/foo.rs", 4, 3, 2, 2);
        assert_eq!(out.as_coverage().unwrap(), &expected);
    }

    /// Per-file DA counts mirroring this repo's real whole-workspace `cargo cov`
    /// report: 196 SF records / ~64k DA lines, **heavily skewed** — the five
    /// biggest carry 4783 / 3866 / 2981 / 2165 / 2064 entries.
    ///
    /// The skew is the whole point. The cost being fixed was quadratic **per
    /// file**, so a uniform many-small-files report parses fine and hides the
    /// bug; one 4.8k-line file is what detonates it.
    fn workspace_lcov_sizes() -> Vec<usize> {
        let mut sizes = vec![4783, 3866, 2981, 2165, 2064];
        sizes.extend(std::iter::repeat_n(250, 191));
        sizes
    }

    fn lcov_with_sizes(sizes: &[usize]) -> String {
        let mut s = String::new();
        for (f, &lines) in sizes.iter().enumerate() {
            s.push_str(&format!("SF:src/generated/mod_{f}.rs\n"));
            for l in 1..=lines {
                s.push_str(&format!("DA:{l},{}\n", l % 3));
            }
            s.push_str("end_of_record\n");
        }
        s
    }

    #[test]
    fn lcov_parser_parses_a_whole_workspace_report_without_timing_out() {
        // the real report here is 5.1MB / 196 files / 64k DA lines, and the
        // lcov parse landed right at the 5s Budget — so it timed out
        // intermittently under load and coverage was silently NEVER ingested for
        // this project. Every overrun also detached a jq worker that kept burning
        // a core (Rust can't kill a thread), and the ride-along's retry spawned a
        // second: the budget bounded the wait, not the work.
        //
        // Deliberately asserts *completion under the real default budget* rather
        // than a wall-clock number — the failure mode was a timeout, and a
        // wall-clock assertion on a shared CI box is a flake generator.
        let sizes = workspace_lcov_sizes();
        let out = bundled("lcov", &lcov_with_sizes(&sizes))
            .expect("a whole-workspace report parses under the default budget");

        let parsed = out.as_coverage().unwrap();
        assert_eq!(parsed.files.len(), sizes.len(), "every record parsed");
        let biggest = parsed
            .files
            .get("src/generated/mod_0.rs")
            .expect("the 4783-line file present");
        assert_eq!(biggest.instrumented.len(), 4783);
        // Covered = hits > 0, i.e. every line except the multiples of 3.
        assert_eq!(biggest.covered.len(), 4783 - 4783 / 3);
    }

    /// The first measured ratio under `limit`, or every ratio seen if
    /// `attempts` all exceeded it.
    ///
    /// Retrying is sound *because* scheduler noise only ever ADDS time: a
    /// descheduled sample inflates one attempt, while a genuine quadratic
    /// regression sits near 16x on every attempt. Passing on any clean
    /// attempt therefore leaves the guard exactly as strict as a
    /// single-shot check while dropping its false-positive rate to ~0.
    fn first_ratio_under(
        limit: f64,
        attempts: usize,
        mut measure: impl FnMut() -> f64,
    ) -> Result<f64, Vec<f64>> {
        let mut seen = Vec::with_capacity(attempts);
        for _ in 0..attempts {
            let ratio = measure();
            if ratio < limit {
                return Ok(ratio);
            }
            seen.push(ratio);
        }
        Err(seen)
    }

    #[test]
    fn ratio_retry_passes_when_a_spike_is_followed_by_a_clean_sample() {
        let mut samples = [12.0, 4.1].into_iter();
        assert_eq!(
            first_ratio_under(8.0, 3, || samples.next().unwrap()),
            Ok(4.1)
        );
    }

    #[test]
    fn ratio_retry_fails_when_every_attempt_exceeds_the_limit() {
        let mut samples = [16.0, 15.8, 16.2].into_iter();
        assert_eq!(
            first_ratio_under(8.0, 3, || samples.next().unwrap()),
            Err(vec![16.0, 15.8, 16.2]),
        );
    }

    #[test]
    fn lcov_parser_cost_stays_linear_in_lines_per_file() {
        // The original built each file's line lists with `.instrumented += [$n]`
        // inside a reduce — quadratic PER FILE. Doubling the lines in ONE file
        // quadrupled the work, so a single big generated file could blow any
        // budget on its own. Ratio-based rather than absolute: it's the SHAPE of
        // the curve that regressed, and a ratio survives a slow machine.
        // Min-of-3 per size: a parallel nextest run on a loaded box deschedules
        // a sample for whole scheduler quanta, and one spiked sample corrupts a
        // single-shot ratio (seen twice in real runs). Noise only ever ADDS
        // time, so the minimum estimates the true cost; the hypothesis gap
        // below (linear ~4x vs quadratic ~16x) is untouched.
        //
        // min-of-3 was not enough. Under `cargo llvm-cov nextest` every
        // core is saturated by sibling test processes AND the binary is
        // instrumented, so all three samples of a size can be descheduled
        // together — which is how this test failed once in a full run and then
        // refused to reproduce in isolation. So retry the whole comparison via
        // `first_ratio_under`: a spike ruins one attempt, a real regression
        // ruins every one.
        let time_one_file = |lines: usize| {
            let content = lcov_with_sizes(&[lines]);
            (0..3)
                .map(|_| {
                    let started = std::time::Instant::now();
                    bundled("lcov", &content).expect("parses");
                    started.elapsed()
                })
                .min()
                .expect("three samples")
        };
        // Warm the compile path so it isn't charged to the first sample.
        let _ = time_one_file(1_000);

        // 4x the lines rather than 2x, to keep the two hypotheses far apart:
        // linear lands near 4x, quadratic near 16x, so the 8x line has ~2x
        // margin either side. (At 2x the measured gap was 2.0 vs 3.2 against a
        // 3.0 threshold — real, but too tight to trust on a loaded box.)
        let measure = || {
            let base = time_one_file(5_000).max(std::time::Duration::from_millis(1));
            let quadrupled = time_one_file(20_000);
            quadrupled.as_secs_f64() / base.as_secs_f64()
        };
        if let Err(ratios) = first_ratio_under(8.0, 3, measure) {
            panic!(
                "4x-ing one file's lines took {ratios:.1?}x across {} attempts; \
                 linear is ~4x and quadratic is ~16x — an accumulator copy is back",
                ratios.len(),
            );
        }
    }

    #[test]
    fn builtin_jacoco_parser_produces_expected_coverage() {
        let mut expected = cov(&[
            ("com/example/Foo.java", &[1, 2], &[1]),
            ("Root.java", &[7], &[7]),
        ]);
        // Foo.java counters: BRANCH 3/4, METHOD 2/2. Root.java has none → 0.
        set_bf(&mut expected, "com/example/Foo.java", 4, 3, 2, 2);
        let out = bundled("jacoco", GOLD_JACOCO).expect("parser runs");
        assert_eq!(out.as_coverage().unwrap(), &expected);
    }

    #[test]
    fn builtin_junit_parser_produces_expected_tree() {
        use oxplow_coverage::{TestStatus, TestSuite};

        let nextest = bundled("junit", GOLD_JUNIT_NEXTEST).expect("parser runs");
        let expected_nextest = TestReport {
            suites: vec![TestSuite {
                name: "oxplow-app".into(),
                cases: vec![
                    case(
                        "oxplow_app::collection",
                        "detect_test_run",
                        TestStatus::Passed,
                        Some(1),
                    ),
                    oxplow_coverage::TestCase {
                        message: Some("assert failed\nleft != right".into()),
                        ..case(
                            "oxplow_app::collection",
                            "ingest_coverage",
                            TestStatus::Failed,
                            Some(50),
                        )
                    },
                    case("oxplow_app::collection", "flaky", TestStatus::Skipped, None),
                ],
            }],
        };
        assert_eq!(nextest.as_test().unwrap(), &expected_nextest);

        let pytest = bundled("junit", GOLD_JUNIT_PYTEST).expect("parser runs");
        let expected_pytest = TestReport {
            suites: vec![TestSuite {
                name: "pytest".into(),
                cases: vec![case(
                    "tests.test_foo.TestBar",
                    "test_baz",
                    TestStatus::Passed,
                    Some(10),
                )],
            }],
        };
        assert_eq!(pytest.as_test().unwrap(), &expected_pytest);
    }

    #[test]
    fn builtin_parsers_skip_bad_fields_without_failing_the_report() {
        // A non-numeric line number is skipped; the valid lines still land
        // (the old Rust parsers were field-tolerant — keep that).
        let cobertura = r#"<coverage><packages><package><classes>
          <class filename="src/a.rs"><lines>
            <line number="1" hits="1"/>
            <line number="oops" hits="1"/>
            <line number="2" hits="0"/>
          </lines></class>
        </classes></package></packages></coverage>"#;
        let out = bundled("cobertura", cobertura).expect("parser still runs");
        let f = out.as_coverage().unwrap().files.get("src/a.rs").unwrap();
        assert_eq!(
            f.instrumented.iter().copied().collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(f.covered.iter().copied().collect::<Vec<_>>(), vec![1]);

        // lcov: a garbage DA line is skipped, the rest survive.
        let lcov = "SF:src/a.rs\nDA:1,3\nDA:junk\nDA:2,0\nend_of_record\n";
        let out = bundled("lcov", lcov).expect("parser still runs");
        let f = out.as_coverage().unwrap().files.get("src/a.rs").unwrap();
        assert_eq!(
            f.instrumented.iter().copied().collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(f.covered.iter().copied().collect::<Vec<_>>(), vec![1]);
    }

    #[test]
    fn builtin_parsers_surface_malformed_input_as_error() {
        assert!(bundled("cobertura", "<coverage><class").is_err());
        assert!(bundled("junit", "<testsuites><testcase").is_err());
    }

    // ---- golden: bundled clippy / eslint analysis parsers ----

    use oxplow_coverage::{AnalysisFinding, AnalysisReport, Severity};

    fn finding(
        path: &str,
        line: Option<u32>,
        column: Option<u32>,
        severity: Severity,
        rule: Option<&str>,
        message: &str,
    ) -> AnalysisFinding {
        AnalysisFinding {
            path: path.into(),
            line,
            column,
            severity,
            rule: rule.map(Into::into),
            message: message.into(),
        }
    }

    // A realistic `cargo clippy --message-format=json` line stream: a
    // compiler-artifact line (skipped), a warning + an error with primary
    // spans, a message whose primary span is the second one, a span-less
    // summary ("N warnings emitted", skipped), and a plain non-JSON line.
    const GOLD_CLIPPY: &str = r#"{"reason":"compiler-artifact","target":{"name":"oxplow"}}
{"reason":"compiler-message","message":{"message":"unused variable: `y`","code":{"code":"unused_variables"},"level":"warning","spans":[{"file_name":"src/foo.rs","line_start":3,"column_start":9,"is_primary":true}]}}
{"reason":"compiler-message","message":{"message":"mismatched types","code":{"code":"E0308"},"level":"error","spans":[{"file_name":"src/bar.rs","line_start":10,"column_start":5,"is_primary":true}]}}
{"reason":"compiler-message","message":{"message":"needless return","code":{"code":"clippy::needless_return"},"level":"note","spans":[{"file_name":"a.rs","line_start":1,"column_start":1,"is_primary":false},{"file_name":"b.rs","line_start":2,"column_start":2,"is_primary":true}]}}
{"reason":"compiler-message","message":{"message":"1 warning emitted","code":null,"level":"warning","spans":[]}}
some plain text rustc emitted to the stream"#;

    #[test]
    fn builtin_clippy_parser_produces_expected_findings() {
        let out = pack_parser(CLIPPY_JQ, "lines", GOLD_CLIPPY).expect("parser runs");
        let expected = AnalysisReport {
            findings: vec![
                finding(
                    "src/foo.rs",
                    Some(3),
                    Some(9),
                    Severity::Warning,
                    Some("unused_variables"),
                    "unused variable: `y`",
                ),
                finding(
                    "src/bar.rs",
                    Some(10),
                    Some(5),
                    Severity::Error,
                    Some("E0308"),
                    "mismatched types",
                ),
                // Primary span (b.rs) is selected over the first (a.rs);
                // level "note" maps to Severity::Note.
                finding(
                    "b.rs",
                    Some(2),
                    Some(2),
                    Severity::Note,
                    Some("clippy::needless_return"),
                    "needless return",
                ),
            ],
        };
        assert_eq!(out.as_analysis().unwrap(), &expected);
    }

    const GOLD_ESLINT: &str = r#"[
      { "filePath": "src/a.js", "messages": [
        { "ruleId": "no-unused-vars", "severity": 2, "line": 1, "column": 7, "message": "x is unused" },
        { "ruleId": "eqeqeq", "severity": 1, "line": 5, "column": 3, "message": "use ===" }
      ] },
      { "filePath": "src/b.js", "messages": [
        { "ruleId": null, "severity": 2, "line": 2, "column": 1, "message": "Parsing error" }
      ] },
      { "filePath": "src/clean.js", "messages": [] }
    ]"#;

    #[test]
    fn builtin_eslint_parser_produces_expected_findings() {
        let out = pack_parser(ESLINT_JQ, "json", GOLD_ESLINT).expect("parser runs");
        let expected = AnalysisReport {
            findings: vec![
                finding(
                    "src/a.js",
                    Some(1),
                    Some(7),
                    Severity::Error,
                    Some("no-unused-vars"),
                    "x is unused",
                ),
                finding(
                    "src/a.js",
                    Some(5),
                    Some(3),
                    Severity::Warning,
                    Some("eqeqeq"),
                    "use ===",
                ),
                // ruleId null → a finding with no rule.
                finding(
                    "src/b.js",
                    Some(2),
                    Some(1),
                    Severity::Error,
                    None,
                    "Parsing error",
                ),
            ],
        };
        assert_eq!(out.as_analysis().unwrap(), &expected);
    }
}
