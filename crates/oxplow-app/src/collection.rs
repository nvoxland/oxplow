//! Collection engine — turn-scoped observations (which tests ran +
//! diff coverage on changed lines). See `.context/collection.md`.
//!
//! Two ways in:
//! - **A tool call**: the collection reactor runs `on_post_tool_use` for
//!   each `agent.tool.finished` (`RunOrigin::Event`). It detects a test or
//!   analysis run, runs the report collectors whose `on_run` matches, and
//!   records what they parsed (`observed`).
//! - **A command**: `oxplow.collector.sync` runs one report collector by hand
//!   (`sync_report_collector`), and `oxplow.test.record_run` records a run an
//!   agent asserts (`record_test_run`) — `RunOrigin::Command`.
//!
//! Coverage numbers come **only** from oxplow parsing the report
//! (`oxplow-coverage`), never from the agent — so `diff-coverage` is
//! always `observed`.

/// The window a request covers on a stream, which [`CollectionService::metric_deltas`]
/// and [`CollectionService::observations`] read.
pub use crate::request_analysis::window as request_window;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use serde_json::json;
use similar::{ChangeTag, TextDiff};

use oxplow_config::collectors::{CollectorSpec, Records, RunKind, Trigger};
use oxplow_config::OxplowConfig;
use oxplow_db::agent_nudge_store::{NewAgentNudge, SqliteAgentNudgeStore};
use oxplow_db::{NewFact, NewMetricCapture, SqliteFactStore};
use oxplow_db::{SqliteSnapshotStore, SqliteThreadStore};
use oxplow_domain::run::{Mode, RunContext};
use oxplow_domain::stores::ThreadStore;
use oxplow_domain::{DomainError, ThreadId};
use oxplow_script::{Collector, CollectorInput, CollectorKind, CollectorOutput, CollectorRuntime};

use crate::file_ref_version;
use crate::metric_engine::threshold_state;

/// Does `command` run tests? Case-insensitive match of its sub-commands
/// ([`matched_segments`]) against `patterns`: what the enabled extensions declare
/// (`run_patterns:`) and the project's own ([`CollectionService::test_patterns`]).
pub fn detect_test_run(command: &str, patterns: &[String]) -> bool {
    test_run_segment(command, patterns).is_some()
}

/// The sub-command of `command` that runs the tests, trimmed — what a test
/// run shows as its command, not the agent's whole Bash call. A
/// `--no-run` invocation builds the tests without running any, so it isn't
/// one.
pub fn test_run_segment(command: &str, patterns: &[String]) -> Option<String> {
    matched_segments(command, &[], patterns)
        .into_iter()
        .find(|sub| !sub.split_whitespace().any(|t| t == "--no-run"))
}

/// Does `command` look like a static-analysis run? Same substring matching as
/// [`detect_test_run`], against the analysis patterns.
pub fn detect_analysis_run(command: &str, patterns: &[String]) -> bool {
    matches_any(command, &[], patterns)
}

/// Executables that only READ. A sub-command leading with one of these can
/// MENTION a test/analysis pattern (a grep needle, an `echo`d reminder, a path)
/// without being an actual run — so the substring detector must skip it. Keeps
/// `grep test:collect …` / `cat … | … nextest …` from registering phantom runs
/// (and firing the report-less nudge).
const READ_ONLY_EXECUTABLES: &[&str] = &[
    "grep", "egrep", "fgrep", "rg", "ag", "ack", "echo", "printf", "cat", "bat", "less", "more",
    "head", "tail", "sed", "awk", "cut", "tr", "sort", "uniq", "comm", "diff", "wc", "ls", "find",
    "fd", "stat", "jq", "yq", "column",
];

/// Executables that act on files, processes or a repository by name, and
/// run nothing they name.
const NAMING_EXECUTABLES: &[&str] = &[
    "git", "gh", "which", "whereis", "type", "man", "pkill", "killall", "pgrep", "rm", "mv", "cp",
    "ln", "mkdir", "touch", "chmod", "du", "tree",
];

/// Package managers, and what one does with a package it is told of without
/// running it. (`npm run …`, `uv run …`, `npx …` do run.)
const PACKAGE_MANAGERS: &[&str] = &[
    "pip", "pip3", "pipx", "uv", "poetry", "conda", "npm", "pnpm", "yarn", "bun", "brew", "apt",
    "apt-get", "dnf", "cargo", "gem", "bundle", "go", "composer",
];
const PACKAGE_VERBS: &[&str] = &[
    "install",
    "i",
    "add",
    "remove",
    "rm",
    "uninstall",
    "un",
    "update",
    "upgrade",
    "info",
    "show",
    "view",
    "search",
    "why",
    "outdated",
];

/// Whether a sub-command only names what it is given: it installs, stages,
/// finds or kills a tool.
fn only_names(sub: &str) -> bool {
    let assigns = |w: &&str| w.split_once('=').is_some_and(|(k, _)| !k.contains('/'));
    let mut words = sub
        .split_whitespace()
        .skip_while(|w| assigns(w) || matches!(*w, "sudo" | "env" | "time"))
        .peekable();
    let Some(first) = words.next() else {
        return false;
    };
    let mut exec = first.rsplit(['/', '\\']).next().unwrap_or(first);
    match exec {
        // `git bisect run <command>` and `git submodule foreach <command>`
        // run it.
        "git" => {
            while let Some(word) = words.next_if(|w| w.starts_with('-')) {
                if matches!(word, "-C" | "-c") {
                    words.next();
                }
            }
            return !matches!(words.next(), Some("bisect" | "submodule"));
        }
        "command" => return matches!(words.next(), Some("-v" | "-V")),
        _ if exec.starts_with("python") && words.next_if(|w| *w == "-m").is_some() => {
            exec = words.next().unwrap_or_default();
        }
        // `uv pip install` is pip's.
        "uv" if words.peek() == Some(&"pip") => {
            words.next();
        }
        _ => {}
    }
    let verb = || words.find(|w| !w.starts_with('-'));
    NAMING_EXECUTABLES.contains(&exec)
        || (PACKAGE_MANAGERS.contains(&exec) && { verb }()
            .is_some_and(|verb| PACKAGE_VERBS.contains(&verb)))
}

/// The leading executable of one (operator-split) sub-command: lowercased,
/// basename only, skipping leading `VAR=val` env assignments (so a
/// `RUST_LOG=debug` prefix doesn't mask the real command).
/// `None` for an empty sub-command.
fn subcommand_exec(sub: &str) -> Option<String> {
    for tok in sub.split_whitespace() {
        if let Some((key, _)) = tok.split_once('=') {
            // UPPER_SNAKE=value → an env assignment prefix; keep scanning.
            if !key.is_empty() && key.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
                continue;
            }
        }
        let base = tok.rsplit(['/', '\\']).next().unwrap_or(tok);
        return Some(base.to_ascii_lowercase());
    }
    None
}

/// True when a sub-command's executable only reads (so a pattern match inside it
/// is incidental, not a run).
fn subcommand_is_read_only(sub: &str) -> bool {
    subcommand_exec(sub).is_some_and(|e| READ_ONLY_EXECUTABLES.contains(&e.as_str()))
}

/// Case-insensitive: does `command` actually INVOKE any built-in or extra
/// pattern? The command is split into sub-commands on shell operators
/// (`&&` / `||` / `;` / `|` / newline); a sub-command whose leading executable
/// only reads (grep/echo/cat/…) is ignored. So a command that merely *mentions*
/// a pattern (e.g. `grep test:collect .oxplow/project.yaml`) no longer counts as a run,
/// while a real `cd app && RUST_LOG=debug bun run test:collect` still does.
fn matches_any(command: &str, builtins: &[&str], extras: &[String]) -> bool {
    matched_segment(command, builtins, extras).is_some()
}

/// The first sub-command of `command` that [`matches_any`] matched.
fn matched_segment(command: &str, builtins: &[&str], extras: &[String]) -> Option<String> {
    matched_segments(command, builtins, extras)
        .into_iter()
        .next()
}

/// Every sub-command of `command` that invokes a pattern, in order:
/// operator-split, heredoc bodies and quoted text left out (they are data
/// — a script fed to an interpreter, a file written with `cat`, a commit's
/// message — not commands), and read-only executables skipped. What a shell
/// is given to run (`bash -c "…"`, `eval "…"`) is read as a command itself.
fn matched_segments(command: &str, builtins: &[&str], extras: &[String]) -> Vec<String> {
    let pats: Vec<String> = builtins
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .chain(extras.iter().map(|s| s.to_ascii_lowercase()))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let mut found = Vec::new();
    push_matched_segments(command, &pats, &mut found);
    found
}

fn push_matched_segments(command: &str, pats: &[String], found: &mut Vec<String>) {
    for sub in split_shell_commands(&without_heredoc_bodies(command)) {
        let words = shell_words(&sub);
        // What a shell is given to run is read by itself, below.
        let scripts = scripts_of(&words);
        let own = words.iter().enumerate();
        let bare = own.filter(|(at, _)| !scripts.contains(at));
        let bare = bare.map(|(_, w)| w.bare.as_str()).collect::<Vec<_>>();
        let bare = bare.join(" ");
        if subcommand_is_read_only(&bare) || only_names(&bare) {
            continue;
        }
        let (bare, raw) = (bare.to_ascii_lowercase(), sub.to_ascii_lowercase());
        // A pattern with a quote in it is looked for as written.
        let runs =
            |p: &String| contains_command(if p.contains(['"', '\'']) { &raw } else { &bare }, p);
        if pats.iter().any(runs) {
            found.push(sub.trim().to_string());
            continue;
        }
        for at in scripts {
            push_matched_segments(&words[at].text, pats, found);
        }
    }
}

/// One word of a sub-command.
#[derive(Default)]
struct ShellWord {
    /// With its quotes resolved.
    text: String,
    /// The same without its quoted phrases: a quoted text with a blank in
    /// it is an argument's content, never a command's words. One with a
    /// command substitution (`"$(…)"`) runs what it holds, and stays.
    bare: String,
}

/// `sub` split into words at the blanks outside its quotes.
fn shell_words(sub: &str) -> Vec<ShellWord> {
    let mut words = Vec::new();
    let mut word: Option<ShellWord> = None;
    let mut chars = sub.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => words.extend(word.take()),
            '\'' | '"' => {
                let mut quoted = String::new();
                // Whether it runs a command: an escaped `$(` or backtick is text.
                let mut runs = false;
                while let Some(q) = chars.next() {
                    match q {
                        _ if q == c => break,
                        '\\' if c == '"' => quoted.extend(chars.next()),
                        _ => {
                            runs |= c == '"'
                                && (q == '`' || (q == '$' && chars.as_str().starts_with('(')));
                            quoted.push(q);
                        }
                    }
                }
                let word = word.get_or_insert_default();
                if runs || !quoted.contains(char::is_whitespace) {
                    word.bare.push_str(&quoted);
                }
                word.text.push_str(&quoted);
            }
            c => {
                let c = if c == '\\' { chars.next() } else { Some(c) };
                let word = word.get_or_insert_default();
                word.text.extend(c);
                word.bare.extend(c);
            }
        }
    }
    words.extend(word);
    words
}

/// What runs a command it is given as one quoted argument, without being a
/// shell: `ssh host '…'`, `nix-shell --run "…"`, `su -c "…"`, `watch '…'`.
const COMMAND_RUNNERS: &[&str] = &["ssh", "su", "script", "watch", "nix-shell", "nix", "flock"];

/// The words of a sub-command that another program is given to run as a
/// command, by their place: what follows the `-c` of `bash -lc '…'` (after a wrapper too: `timeout 60 sh
/// -c '…'`) or `eval`, and a `COMMAND_RUNNERS`' quoted arguments.
fn scripts_of(words: &[ShellWord]) -> Vec<usize> {
    let name = |w: &ShellWord| w.text.rsplit('/').next().unwrap_or_default().to_string();
    let Some(at) = words.iter().position(|w| {
        let name = name(w);
        COMMAND_RUNNERS.contains(&name.as_str())
            || matches!(
                name.as_str(),
                "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "eval"
            )
    }) else {
        return Vec::new();
    };
    let runner = name(&words[at]);
    let mut args = words.iter().enumerate().skip(at + 1);
    if COMMAND_RUNNERS.contains(&runner.as_str()) {
        let quoted = args.filter(|(_, w)| w.text.contains(char::is_whitespace));
        return quoted.map(|(at, _)| at).collect();
    }
    let mut args = args.by_ref().map(|(at, w)| (at, w.text.as_str()));
    if runner == "eval" {
        // Unquoted, its words are the command's own.
        let first = args.next().filter(|(_, w)| w.contains(char::is_whitespace));
        return first.into_iter().map(|(at, _)| at).collect();
    }
    while let Some((_, flag)) = args.next() {
        match flag.strip_prefix('-') {
            Some(letters) if !letters.starts_with('-') && letters.contains('c') => {
                return args.next().into_iter().map(|(at, _)| at).collect();
            }
            // `-o pipefail`: the option's name is its own word.
            Some(letters) if !letters.starts_with('-') && letters.ends_with('o') => {
                args.next();
            }
            Some(_) => {}
            // A script file: what comes after are its arguments.
            None => return Vec::new(),
        }
    }
    Vec::new()
}

/// `command` split at the shell operators `&&`, `||`, `;`, `|` and newlines,
/// but only where they are outside single and double quotes; a backslash
/// escapes the next character (outside single quotes). A comment (`#` at a
/// word's start) is left out: a quote in it quotes nothing.
fn split_shell_commands(command: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let (mut single, mut double) = (false, false);
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if !single => {
                cur.push(c);
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            '\'' if !double => {
                single = !single;
                cur.push(c);
            }
            '"' if !single => {
                double = !double;
                cur.push(c);
            }
            '#' if !single && !double && !cur.ends_with(|c: char| !c.is_whitespace()) => {
                while chars.next_if(|c| *c != '\n').is_some() {}
            }
            '&' if !single && !double && chars.peek() == Some(&'&') => {
                chars.next();
                parts.push(std::mem::take(&mut cur));
            }
            // `||` gives an empty piece between its two bars, which the
            // caller's pattern filter drops.
            ';' | '|' | '\n' if !single && !double => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    parts.push(cur);
    parts
}

/// A report path as two collectors compare it: `./x.json` is `x.json`, a
/// doubled or trailing `/` is dropped, `a/./b` is `a/b`, and `\` is `/`.
/// (`..` is left alone: resolving it needs the filesystem.)
fn normalized_report_path(path: &str) -> String {
    path.replace('\\', "/")
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// The extensions a program's own file has.
const PROGRAM_EXTENSIONS: &[&str] = &[
    "exe", "cmd", "bat", "ps1", "sh", "js", "cjs", "mjs", "py", "phar",
];

/// Whether `pattern` occurs in `command` as a command and not inside a
/// longer word: `go vet` is in `go vet ./...` and `sudo go vet`, not in
/// `cargo vet`, and `go test` is not in `go testing`. A boundary is the start
/// or end of the text, or a character that can't continue a name
/// (a letter, digit, `_` or `-`): a path separator or a `:` does not continue
/// one (`./gradlew test`, `npm run test:unit`). A `.` and an extension makes
/// a program's name a file's (`jest.config.js`), unless that is the program's
/// own (`jest.js`, `pytest.exe`); a script's goes on (`npm run test.unit`).
fn contains_command(command: &str, pattern: &str) -> bool {
    let name = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    command.match_indices(pattern).any(|(at, found)| {
        let before = command[..at].chars().next_back();
        let rest = &command[at + found.len()..];
        let file = rest.strip_prefix('.').is_some_and(|ext| {
            let ext = ext.split(|c: char| !name(c) && c != '.').next();
            let ext = ext.unwrap_or_default();
            !ext.trim_matches('.').is_empty() && !PROGRAM_EXTENSIONS.contains(&ext)
        });
        let file = file && !pattern.contains(' ');
        !before.is_some_and(name) && !rest.starts_with(name) && !file
    })
}

/// `command` with each heredoc's body removed, the line that opens it kept.
fn without_heredoc_bodies(command: &str) -> String {
    let mut out = Vec::new();
    let mut open: Option<(String, bool)> = None;
    for line in command.lines() {
        if let Some((delimiter, tabs)) = &open {
            let line = if *tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if line.trim_end() == delimiter {
                open = None;
            }
            continue;
        }
        out.push(line);
        open = heredoc_delimiter(line);
    }
    out.join("\n")
}

/// The delimiter of a heredoc `line` opens (`<<EOF`, `<<'EOF'`, `<<-"EOF"`)
/// and whether its body may indent with tabs (`<<-`); `None` for no heredoc
/// or a here-string (`<<<`).
fn heredoc_delimiter(line: &str) -> Option<(String, bool)> {
    let rest = &line[line.find("<<")? + 2..];
    if rest.starts_with('<') {
        return None;
    }
    let (tabs, rest) = match rest.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let word: String = rest
        .trim_start()
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, ';' | '|' | '&' | '>' | '<' | ')'))
        .collect();
    let word = word.trim_matches(|c| c == '\'' || c == '"');
    (!word.is_empty()).then(|| (word.to_string(), tabs))
}

/// The `metric_capture.trigger` every agent-work run (tests, coverage,
/// analysis) is recorded with: what a request's runs are read by.
const RUN_TRIGGER: &str = "on-report";

/// A shell command an agent ran, and its exit code when the harness said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellRun<'a> {
    pub command: &'a str,
    pub exit_code: Option<i64>,
    /// How long the call took, as the harness timed it: a test run's
    /// `duration_ms`. A command moved to the background reports only
    /// the time until it moved.
    pub duration_ms: Option<i64>,
}

/// What recording a coverage report came to, so a caller can say why
/// nothing landed.
#[derive(Debug, Clone, PartialEq)]
pub enum CoverageIngest {
    /// The thread has no stream to record in.
    NoStream,
    /// Nothing in the report was instrumented (or the coverage metric is
    /// off).
    NoChangedCoverage,
    Stored {
        /// The run's capture.
        run: i64,
        summary_pct: f64,
        changed_lines: usize,
        covered_lines: usize,
    },
}

/// What a by-hand run of a report collector recorded
/// ([`CollectionService::sync_report_collector`]).
#[derive(Debug, Clone, PartialEq)]
pub enum ReportSync {
    /// A test run: its capture (the `oxplow:oxplow/run?id=<id>` agents claim), or none when
    /// the report held no cases.
    Tests {
        run: Option<i64>,
    },
    Coverage(CoverageIngest),
    Analysis(AnalysisIngest),
}

impl ReportSync {
    /// As `oxplow.collector.sync` answers: `status` (`stored`, or why nothing
    /// landed) with what was recorded.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            ReportSync::Tests { run: Some(run) } => {
                json!({ "status": "stored", "records": "tests", "run": *run })
            }
            ReportSync::Tests { run: None } => {
                json!({ "status": "no_cases", "records": "tests" })
            }
            ReportSync::Coverage(CoverageIngest::NoStream)
            | ReportSync::Analysis(AnalysisIngest::NoStream) => {
                json!({ "status": "no_stream" })
            }
            ReportSync::Analysis(AnalysisIngest::Off) => {
                json!({ "status": "metric_off", "records": "analysis" })
            }
            ReportSync::Coverage(CoverageIngest::NoChangedCoverage) => {
                json!({ "status": "no_coverage", "records": "coverage" })
            }
            ReportSync::Coverage(CoverageIngest::Stored {
                run,
                summary_pct,
                changed_lines,
                covered_lines,
            }) => json!({
                "status": "stored",
                "records": "coverage",
                "run": *run,
                "summaryPct": summary_pct,
                "instrumentedLines": changed_lines,
                "coveredLines": covered_lines,
            }),
            ReportSync::Analysis(AnalysisIngest::Stored {
                run,
                error_count,
                warning_count,
                info_count,
                note_count,
                findings,
            }) => json!({
                "status": "stored",
                "records": "analysis",
                "run": *run,
                "errorCount": error_count,
                "warningCount": warning_count,
                "infoCount": info_count,
                "noteCount": note_count,
                "findings": findings,
            }),
        }
    }
}

/// What recording an analysis report came to. Mirrors [`CoverageIngest`].
#[derive(Debug, Clone, PartialEq)]
pub enum AnalysisIngest {
    /// The thread has no stream to record in.
    NoStream,
    /// No enabled metric reads static analysis (the stop-collecting gate):
    /// nothing was recorded.
    Off,
    Stored {
        /// The run's capture.
        run: i64,
        error_count: u64,
        warning_count: u64,
        info_count: u64,
        note_count: u64,
        findings: usize,
    },
}

/// What a `sum` spec's delta folded so far, over a window's captures of
/// the spec's producers: how many (and the newest id) it covered, so a
/// later read can tell its history is untouched and add only what is new.
#[derive(Debug, Clone)]
struct SumFold {
    /// The spec and window it was folded for; any change starts over.
    base: String,
    count: i64,
    max_id: i64,
    total: f64,
    samples: i64,
    /// The newest point by `(captured_at, capture id)`.
    latest: Option<(oxplow_domain::Timestamp, i64)>,
}

impl SumFold {
    fn empty(base: String) -> Self {
        Self {
            base,
            count: 0,
            max_id: 0,
            total: 0.0,
            samples: 0,
            latest: None,
        }
    }
}

/// What a spec's delta is computed from: the key a memo compares, and the
/// producers whose captures it reads.
struct DeltaInputs {
    key: String,
    producers: Vec<String>,
}

/// `(window, spec key)` → (what the delta was computed from, the delta).
type DeltaMemo =
    std::collections::HashMap<(String, String), (String, Option<oxplow_db::MetricDelta>)>;

/// What a stored analysis covers: a span of one stream's work (a request
/// on one stream), the files it changed and the captures that
/// are its own. Every delta and observation is computed over one.
#[derive(Debug, Clone)]
pub struct Window {
    /// Its identity in the memo and fold caches: what it covers, by URI (a
    /// request's, with its stream).
    pub key: String,
    pub stream: Option<i64>,
    pub started_at: oxplow_domain::Timestamp,
    /// `None` while it's live.
    pub ended_at: Option<oxplow_domain::Timestamp>,
    /// The take at its start: what diff coverage measures changes from.
    pub start_snapshot_id: Option<i64>,
    pub end_snapshot_id: Option<i64>,
    /// The files it changed: what a file gauge's delta sums over.
    pub files: Vec<String>,
    /// Its own captures: what the run and window families read.
    pub members: oxplow_db::Members,
}

#[derive(Clone)]
pub struct CollectionService {
    /// Durable fact layer: coverage/test/analysis producers
    /// write their atomic facts here; the aggregation engine reads them.
    facts: Arc<SqliteFactStore>,
    nudges: Arc<SqliteAgentNudgeStore>,
    threads: Arc<SqliteThreadStore>,
    snapshots: Arc<SqliteSnapshotStore>,
    /// Each stream's snapshot taker: a run's coverage is pinned to a take
    /// of the code it measured.
    captures: crate::snapshot_capture_registry::SnapshotCaptureRegistry,
    /// The snapshot implementations: a run's measured take is the active
    /// one's mark.
    marks: Option<Arc<oxplow_domain::snapshot::SnapshotRegistry>>,
    /// Each stream's checkout: a thread's reports, report parsers and
    /// commits are its own worktree's.
    worktrees: Arc<crate::worktrees::WorktreeRouter>,
    content: crate::snapshot_content::SnapshotContent,
    vcs: Arc<dyn oxplow_domain::vcs::Vcs>,
    config: Arc<RwLock<OxplowConfig>>,
    /// The project's extensions: its own declare its report collectors.
    extensions: Arc<crate::extension::extension_catalog::ExtensionCatalog>,
    /// Where a report collector's run is recorded (`collector_run`,
    /// `collector.synced`) and its health kept. Without one (unit
    /// harnesses) a report is still read, its run unrecorded.
    run_log: Option<crate::collector_runner::RunLog>,
    /// The person's settings folder: a report path an extension's setting
    /// names is read through it (`None`: the project's and defaults only).
    global_dir: Option<PathBuf>,
    /// The metric-ancestry resolver for this service's own
    /// `tree_state_series` call — built in `new` from the stores it already
    /// holds, so the wiring can't be forgotten at a call site. Same rule,
    /// same answers as the engine's resolver (both are pure over the same DB).
    /// The app's one metric engine: its fold memo and its visibility
    /// resolver (with the ancestry cache) are shared with every other
    /// metric read, never rebuilt per call.
    metric_engine: crate::metric_engine::MetricEngine,
    /// Per (window, spec): what its delta was computed from, and the delta.
    /// A recompute whose inputs haven't moved — the usual case, since a
    /// token count lands every few seconds and moves only its own specs —
    /// reuses it.
    delta_memo: Arc<std::sync::Mutex<DeltaMemo>>,
    /// Per (window, `sum` spec): the running total of the reports folded so
    /// far, so a new report adds to it instead of the window's whole
    /// history being read again.
    sum_folds: Arc<std::sync::Mutex<std::collections::HashMap<(String, String), SumFold>>>,
    /// Per (measure, value-bounded filter): the producers with a fact in
    /// bounds, as of the measure's newest capture (`producers_of_slice`).
    slice_producers: Arc<std::sync::Mutex<SliceProducers>>,
    /// Captures and facts read to compute deltas (tests).
    #[cfg(test)]
    reads: Arc<(
        std::sync::atomic::AtomicUsize,
        std::sync::atomic::AtomicUsize,
    )>,
    /// The specs whose deltas were computed, in order (tests).
    #[cfg(test)]
    computed: Arc<std::sync::Mutex<Vec<String>>>,
    /// Validates the `test.*` events a capture logs with it.
    vocabulary: oxplow_domain::vocabulary::VocabularyHandle,
}

/// The `agent.tool.finished` event a collection reacts to (P3.6): its id
/// keys every capture and nudge the reaction writes, so a redelivered
/// event records nothing twice, and its anchors (the turn the command ran
/// in) carry into what it records.
#[derive(Debug, Clone)]
pub struct RunCause {
    pub event_id: String,
    /// The event's place in the log: a report collector's run records it
    /// (`last_event_id`) and dedupes on it.
    pub seq: i64,
    pub anchors: oxplow_domain::Anchors,
    /// When the run finished (the event's time): what report freshness is
    /// judged against, however late the event is delivered.
    pub at: oxplow_domain::Timestamp,
    /// When it started (its `agent.tool.requested`, the finished event's
    /// cause), when known: a report written before is an earlier run's.
    pub started: Option<oxplow_domain::Timestamp>,
}

/// A nudge to record: its kind, its text, what caused it, who it's for.
#[derive(Debug, Clone, Copy)]
pub struct Raised<'a> {
    pub kind: &'a str,
    pub message: &'a str,
    pub trigger: &'a str,
    pub audience: oxplow_db::Audience,
}

impl<'a> Raised<'a> {
    /// A nudge for the agent.
    pub fn agent(kind: &'a str, message: &'a str, trigger: &'a str) -> Self {
        Self {
            kind,
            message,
            trigger,
            audience: oxplow_db::Audience::Agent,
        }
    }
}

/// Where a run's report came from: an event a reactor saw, or a command.
/// What it records is stamped with what that origin knows, never
/// a guess.
#[derive(Debug, Clone, Copy)]
pub enum RunOrigin<'a> {
    /// An event a reactor saw: the `agent.tool.finished` the collection
    /// reactor detects a run in, or a `test.run.recorded` whose coverage
    /// the run-reports reactor reads.
    Event(&'a RunCause),
    /// A command (`oxplow.collector.sync`, `test.run.record`): `turn` is its
    /// actor's open turn when that actor is the thread's own agent, and
    /// none for anyone else — a person's sync during an agent's turn isn't
    /// the agent's.
    Command { turn: Option<i64> },
}

impl<'a> RunOrigin<'a> {
    /// The tool event, for a run the reactor saw.
    pub fn cause(self) -> Option<&'a RunCause> {
        match self {
            RunOrigin::Event(cause) => Some(cause),
            RunOrigin::Command { .. } => None,
        }
    }

    /// The agent turn the run was made in: its tool event's —
    /// however late that event is delivered, and none when the event had
    /// none — or its command's.
    pub fn turn(self) -> Option<i64> {
        match self {
            RunOrigin::Event(cause) => cause.anchors.turn_id,
            RunOrigin::Command { turn } => turn,
        }
    }
}

impl CollectionService {
    /// The turn a command `actor` ran in on `thread`: its open
    /// turn when it is that thread's own agent; none for anyone else — a
    /// person's sync while the agent is mid-turn isn't the agent's.
    pub async fn command_turn(
        &self,
        actor: &oxplow_domain::Actor,
        thread: ThreadId,
    ) -> Option<i64> {
        match actor {
            oxplow_domain::Actor::Agent {
                thread_id: Some(t), ..
            } if *t == thread => self
                .facts
                .database()
                .read(move |tx| oxplow_db::agent_stores::open_turn_ids_tx(tx, thread))
                .await
                .ok()
                .and_then(|open| open.first().map(|t| t.value())),
            _ => None,
        }
    }

    /// The branch the checkout at `root` has checked out (`None` when
    /// detached or unreadable).
    async fn current_branch(&self, root: &std::path::Path) -> Option<String> {
        self.vcs.head(root).await.ok().and_then(|h| h.branch)
    }

    /// The checkout `thread` works in: its stream's worktree.
    async fn worktree(&self, thread: &ThreadId) -> PathBuf {
        let stream = self.stream_id_for(thread).await.ok().flatten();
        self.worktrees
            .resolve(stream.as_deref())
            .await
            .into_local_path()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        facts: Arc<SqliteFactStore>,
        nudges: Arc<SqliteAgentNudgeStore>,
        threads: Arc<SqliteThreadStore>,
        snapshots: Arc<SqliteSnapshotStore>,
        captures: crate::snapshot_capture_registry::SnapshotCaptureRegistry,
        worktrees: Arc<crate::worktrees::WorktreeRouter>,
        content: crate::snapshot_content::SnapshotContent,
        vcs: Arc<dyn oxplow_domain::vcs::Vcs>,
        config: Arc<RwLock<OxplowConfig>>,
        metric_engine: crate::metric_engine::MetricEngine,
    ) -> Self {
        Self {
            facts,
            nudges,
            threads,
            snapshots,
            captures,
            marks: None,
            worktrees,
            content,
            vcs,
            config,
            extensions: Arc::new(crate::extension::extension_catalog::ExtensionCatalog::new()),
            run_log: None,
            global_dir: None,
            metric_engine,
            delta_memo: Default::default(),
            sum_folds: Default::default(),
            slice_producers: Default::default(),
            #[cfg(test)]
            reads: Default::default(),
            #[cfg(test)]
            computed: Default::default(),
            vocabulary: oxplow_domain::vocabulary::VocabularyHandle::core(),
        }
    }

    /// The snapshot implementations a run's measured take marks through.
    pub fn with_marks(mut self, marks: Arc<oxplow_domain::snapshot::SnapshotRegistry>) -> Self {
        self.marks = Some(marks);
        self
    }

    /// The registry the `test.*` events are validated against.
    pub fn with_vocabulary(
        mut self,
        vocabulary: oxplow_domain::vocabulary::VocabularyHandle,
    ) -> Self {
        self.vocabulary = vocabulary;
        self
    }

    /// The extension catalog report collectors are read from.
    pub fn with_extensions(
        mut self,
        extensions: Arc<crate::extension::extension_catalog::ExtensionCatalog>,
    ) -> Self {
        self.extensions = extensions;
        self
    }

    /// The person's settings folder, which a report path read from an
    /// extension's setting resolves through.
    pub fn with_global_dir(mut self, dir: PathBuf) -> Self {
        self.global_dir = Some(dir);
        self
    }

    /// Where report collectors' runs are recorded.
    pub fn with_run_log(mut self, log: crate::collector_runner::RunLog) -> Self {
        self.run_log = Some(log);
        self
    }

    /// Resolve the stream id that owns `thread` (the observation's hard
    /// scope + CASCADE anchor).
    async fn stream_id_for(&self, thread: &ThreadId) -> Result<Option<String>, DomainError> {
        Ok(self
            .threads
            .get(thread)
            .await?
            .map(|t| t.stream_id.to_string()))
    }

    /// What the enabled extensions say marks a `kind` run (`run_patterns:`).
    async fn declared_patterns(&self, kind: oxplow_config::collectors::RunKind) -> Vec<String> {
        let root = self.worktrees.resolve(None).await.into_local_path();
        self.extensions
            .unpinned(&root, "run patterns are read from declarations")
            .iter()
            .filter(|e| e.enabled)
            .flat_map(|e| e.run_patterns.iter().filter(|r| r.kind == kind))
            .flat_map(|r| r.patterns.iter().cloned())
            .collect()
    }

    /// What counts as a test run: the enabled extensions' patterns, the
    /// project's `runPatterns`, and its own configured commands — running
    /// the way you declared to run tests is a test run, so `fastCommand`
    /// detects without a pattern in its script name.
    async fn test_patterns(&self) -> Vec<String> {
        let cfg = self.testing_cfg();
        let mut patterns = self
            .declared_patterns(oxplow_config::collectors::RunKind::Test)
            .await;
        patterns.extend(cfg.run_patterns.clone());
        patterns.extend(cfg.command.clone());
        patterns.extend(cfg.fast_command.clone());
        patterns
    }

    /// The project's `testing:` block, as it is now (hot-reloaded).
    fn testing_cfg(&self) -> oxplow_config::TestingConfig {
        self.config
            .read()
            .map(|c| c.testing.clone())
            .unwrap_or_default()
    }

    /// The report collectors (`collectors:` with `records:`) the enabled
    /// extensions declare, as they are now: the project's own and any
    /// other's that reads with a bundled parser or a sandboxed script.
    fn report_collectors(&self, root: &std::path::Path) -> Vec<ReportCollector> {
        self.extensions
            .unpinned(root, "report collectors are read from declarations")
            .iter()
            .filter(|e| e.enabled)
            .flat_map(|e| {
                e.collectors
                    .iter()
                    .filter(|s| s.records.is_some())
                    .map(|s| ReportCollector {
                        owner: e.name.clone(),
                        namespace: e.namespace.clone(),
                        contribution: crate::run_context::unpinned_contribution(
                            e,
                            oxplow_domain::contribution::ContributionKind::Collector,
                            &s.id,
                        ),
                        own: e.is_own(),
                        configuration: e.configuration.clone(),
                        dir: e.path.clone(),
                        spec: s.clone(),
                    })
            })
            .collect()
    }

    /// The path `collector` reads its report at: its `report.path`, or, when
    /// that names a setting of the extension's own `configuration:`, the
    /// setting's effective value (defaults < project < personal) when it
    /// has one. Still checked to be inside the checkout where it is read.
    fn report_path(&self, collector: &ReportCollector, root: &std::path::Path) -> String {
        let Some(report) = collector.spec.report.as_ref() else {
            return String::new();
        };
        let (Some(pointer), Some(declaration)) =
            (report.setting.as_deref(), collector.configuration.as_ref())
        else {
            return report.path.clone();
        };
        let project = self.extensions.project_of(root);
        let global = self
            .global_dir
            .clone()
            .unwrap_or_else(|| project.global_fallback());
        crate::extension::extension_configuration::effective_values(
            &project,
            &global,
            &collector.namespace,
            declaration,
        )
        .ok()
        .and_then(|values| {
            values
                .pointer(pointer)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| report.path.clone())
    }

    /// Whether `owner/id` is a report collector of the project's.
    pub async fn is_report_collector(&self, owner: &str, id: &str) -> bool {
        let root = self.worktrees.resolve(None).await.into_local_path();
        self.report_collectors(&root)
            .iter()
            .any(|r| r.matches(owner, id))
    }

    /// `rel` under `root` (the checkout, or an extension's folder), after
    /// every symlink: `None` when it isn't there, an error when it resolves
    /// outside `root` — a repo can't point a collector at a file of the
    /// person's. The config check is lexical (no `..`, not absolute); this
    /// is the one that follows links.
    /// `what` names `root` in the refusal ("the checkout").
    fn inside(root: &std::path::Path, what: &str, rel: &str) -> Result<Option<PathBuf>, String> {
        let base = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        match root.join(rel).canonicalize() {
            Ok(abs) if abs.starts_with(&base) => Ok(Some(abs)),
            Ok(_) => Err(format!(
                "`{rel}` resolves outside {what} (a symlink?); refused"
            )),
            Err(_) => Ok(None),
        }
    }

    /// The parser a report collector names: a bundled one, or its own jaq /
    /// Starlark script or program — a program only once a person approved
    /// it on this machine, as it is now.
    fn report_parser(
        &self,
        collector: &ReportCollector,
        root: &std::path::Path,
    ) -> Result<Collector, ParserProblem> {
        let spec = &collector.spec;
        let records = spec
            .records
            .ok_or_else(|| ParserProblem::Broken(format!("`{}` records nothing", spec.id)))?;
        if let Some(name) = spec.bundled_parser() {
            return Collector::bundled(name).ok_or_else(|| {
                ParserProblem::Broken(format!("no bundled parser `{name}` in this oxplow"))
            });
        }
        let kind = match records {
            Records::Tests => CollectorKind::Test,
            Records::Coverage => CollectorKind::Coverage,
            Records::Analysis => CollectorKind::Analysis,
        };
        let entry = spec.entry.as_deref().unwrap_or_default();
        // The extension's files are the project's (one set for every stream),
        // not the stream's worktree that holds the report: a worktree has no
        // copy. Its entry is its own file, so it must stay inside the
        // extension's folder (its deployment, wherever that is) after links.
        let project = self.extensions.project_of(root);
        let ext_dir = project.checkout().join(&collector.dir);
        let abs = Self::inside(&ext_dir, "its extension", entry)
            .map_err(|e| ParserProblem::Broken(format!("entry {e}")))?
            .unwrap_or_else(|| ext_dir.join(entry));
        if spec.runtime == oxplow_config::collectors::CollectorRuntime::Exec {
            // A program, run from its extension's deployment (which declares
            // `process`: it doesn't load otherwise).
            let location = oxplow_script::runtime::ExecLocation {
                directory: ext_dir.clone(),
                project: root.to_path_buf(),
            };
            return Ok(Collector::exec(
                spec.id.clone(),
                kind,
                [ext_dir
                    .join(spec.entry.as_deref().unwrap_or_default())
                    .to_string_lossy()
                    .into_owned()],
            )
            .with_exec_location(location)
            .with_authority(oxplow_domain::run::RunContext::core(
                oxplow_domain::Actor::System,
                oxplow_domain::run::Mode::External,
            )));
        }
        // The host reads the script; the script never touches the files.
        let script = std::fs::read_to_string(&abs)
            .map_err(|e| ParserProblem::Broken(format!("entry `{entry}`: {e}")))?;
        let format = spec.report.as_ref().map_or("text", |r| r.format.as_str());
        let input = CollectorInput::named(format).ok_or_else(|| {
            ParserProblem::Broken(format!("report format `{format}` isn't one oxplow reads"))
        })?;
        Ok(match spec.runtime {
            oxplow_config::collectors::CollectorRuntime::Starlark => {
                Collector::starlark(spec.id.clone(), kind, input, script)
            }
            _ => Collector::jaq(spec.id.clone(), kind, input, script),
        })
    }

    /// `read` with the files it names by less than their path found in the
    /// checkout ([`oxplow_coverage::CoverageReport::placed`]): the ones the
    /// head has and the ones changed since.
    async fn placed_coverage(
        &self,
        read: oxplow_coverage::CoverageReport,
        root: &std::path::Path,
        report: &str,
    ) -> oxplow_coverage::CoverageReport {
        if !read.misses_files(root) {
            return read;
        }
        let head = self.vcs.files_at(root, "HEAD").await.unwrap_or_default();
        let mut files: BTreeSet<String> = head.into_keys().collect();
        if let Ok(status) = self.vcs.status(root).await {
            files.extend(status.entries.into_iter().map(|entry| entry.path));
        }
        let files: Vec<String> = files.into_iter().collect();
        read.placed(root, report, &files)
    }

    /// Read one report collector's report: when `window` is given,
    /// only a report written inside it (the run's own). A disabled
    /// collector, an unapproved program or a report that isn't there runs
    /// nothing; anything that ran is recorded as the collector's run
    /// (`collector_run`, `collector.synced`) and counts toward its health —
    /// the third failure in a row disables it (P7.C2).
    /// Report paths, parser entries and the paths a report names are
    /// `root`'s: the checkout the run ran in.
    async fn read_report(
        &self,
        collector: &ReportCollector,
        window: Option<FreshWindow>,
        how: &ReportRun<'_>,
        root: &std::path::Path,
    ) -> ReportRead {
        let spec = &collector.spec;
        if spec.report.is_none() {
            return ReportRead::Missing(String::new());
        }
        let path = self.report_path(collector, root);
        let abs = match Self::inside(root, "the checkout", &path) {
            Ok(Some(abs)) => abs,
            Ok(None) => return ReportRead::Missing(path),
            Err(e) => return ReportRead::Failed(format!("{path} ({}): report {e}", spec.id)),
        };
        if window.is_some_and(|w| !w.holds(&abs)) {
            return ReportRead::NotFresh;
        }
        // The version read, kept for a run with no known start: one it
        // already read is an earlier run's.
        let version = mtime_ms(&abs).zip(abs.to_str().map(str::to_string));
        if window.is_some_and(|w| w.unstarted) {
            if let Some((mtime, at)) = &version {
                if self.facts.report_read(at).await.ok().flatten() == Some(*mtime) {
                    return ReportRead::NotFresh;
                }
            }
        }
        let bytes = match std::fs::read(&abs) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ReportRead::Missing(path),
            Err(e) => {
                return ReportRead::Failed(format!("{path} ({}): couldn't read it: {e}", spec.id))
            }
        };
        let Some(content) = decode_report(&bytes) else {
            return ReportRead::Failed(format!(
                "{path} ({}): the report isn't UTF-8 or UTF-16 text",
                spec.id
            ));
        };
        let key = crate::collector_runner::contribution_key(&collector.namespace, &spec.id);
        if let Some(log) = &self.run_log {
            match log.health().disabled_reason(&key).await {
                Ok(Some(reason)) => {
                    return ReportRead::Disabled(format!(
                        "collector `{}` is disabled: {reason}. A person can enable it again \
                         (`oxplow.contribution.enable`, Settings → Extensions).",
                        spec.id
                    ))
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(collector = %spec.id, error = %e, "reading its health failed")
                }
            }
        }
        let run = how
            .parent
            .child(Some(collector.contribution.clone()), Mode::External);
        how.parent.track_child(&run);
        let started = std::time::Instant::now();
        let parsed = match self.report_parser(collector, root) {
            Err(ParserProblem::Broken(e)) => Err(e),
            Ok(parser) => {
                // A whole-workspace report is seconds of script work: off the
                // async workers.
                let exec =
                    (parser.runtime() == CollectorRuntime::Exec).then(|| parser.name().to_string());
                let label = parser
                    .name()
                    .strip_prefix("oxplow.")
                    .unwrap_or(parser.name())
                    .to_string();
                // Paths as the checkout the report came from names them.
                let (at, report) = (root.to_path_buf(), path.clone());
                let parsed = tokio::task::spawn_blocking(move || {
                    let output = parser.run(&content);
                    output.map(|output| output.relative_to(&at, &report))
                })
                .await;
                let parsed = match parsed {
                    Ok(Ok(CollectorOutput::Coverage(read))) => {
                        let placed = self.placed_coverage(read, root, &path).await;
                        Ok(Ok(CollectorOutput::Coverage(placed)))
                    }
                    other => other,
                };
                parsed
                    .map_err(|e| format!("parser task failed: {e}"))
                    .and_then(|r| {
                        r.map_err(|e| {
                            // A worker that couldn't start is oxplow's failure,
                            // not the parser's: its health doesn't count it.
                            if e.is_oxplows() {
                                run.failed_in_oxplow(e.to_string());
                            }
                            e.to_string()
                        })
                    })
                    .map(|output| (output, exec, label))
            }
        };
        let elapsed = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
        let error = parsed.as_ref().err().cloned();
        self.record_report_run(&run, how, &key, elapsed, error)
            .await;
        if parsed.is_ok() {
            if let Some((mtime, at)) = &version {
                if let Err(e) = self.facts.record_report_read(at, *mtime).await {
                    tracing::warn!(report = %at, error = %e, "recording its read failed");
                }
            }
        }
        match parsed {
            Ok((output, exec, label)) => ReportRead::Parsed {
                output,
                exec,
                label,
            },
            Err(e) => ReportRead::Failed(format!("{path} ({}): {e}", spec.id)),
        }
    }

    /// A report collector's run, recorded once per cause: its
    /// `collector_run` row and `collector.synced`, then its health. A
    /// redelivered run's record is already there, and its health already
    /// counted.
    async fn record_report_run(
        &self,
        run: &RunContext,
        how: &ReportRun<'_>,
        key: &oxplow_db::ContributionKey,
        elapsed_ms: i64,
        error: Option<String>,
    ) {
        let Some(log) = &self.run_log else {
            return;
        };
        let recorded = log
            .record_with(
                crate::collector_runner::RunRecord {
                    owner: &key.namespace,
                    id: &key.contribution,
                    trigger: how.trigger,
                    source: &run.actor().source(),
                    cause: how
                        .cause
                        .map(|c| (oxplow_domain::EventId(c.event_id.clone()), c.seq)),
                    status: if error.is_some() { "error" } else { "ok" },
                    entities: Default::default(),
                    facts: 0,
                    elapsed_ms,
                    error,
                    run,
                    unmeasured_cost: true,
                },
                None,
            )
            .await;
        if let Err(e) = recorded {
            tracing::warn!(collector = %key.contribution, error = %e, "recording its run failed");
        }
    }

    /// What a detected run's report collectors read: each
    /// collector whose `on_run` is `run` and whose report this run wrote
    /// (inside `window`), merged by what it records. A collector reads only
    /// after its own kind of run.
    async fn read_run_reports(
        &self,
        run: RunKind,
        window: FreshWindow,
        origin: RunOrigin<'_>,
        root: &std::path::Path,
    ) -> RunReports {
        self.read_run_reports_of(run, None, window, origin, root)
            .await
    }

    /// The report collectors that read after a `run`, of `records` when given,
    /// with one reader per path: when several resolve to the same path, the
    /// project's own extension (`oxplow-custom`) wins, then the checkout's other
    /// extensions, then the rest, the first by extension name (then
    /// collector id) within each; the others are skipped and logged, not errors.
    /// A disabled collector is kept (its read says it is disabled) but claims
    /// no path, so the next one reads it.
    async fn winning_collectors(
        &self,
        run: RunKind,
        records: Option<Records>,
        root: &std::path::Path,
    ) -> Vec<ReportCollector> {
        let mut all: Vec<ReportCollector> = self
            .report_collectors(root)
            .into_iter()
            .filter(|c| {
                c.spec.trigger == (Trigger::OnRun { run })
                    && records.is_none_or(|r| c.spec.records == Some(r))
            })
            .collect();
        // The project's own extension first, then the other extensions of
        // the checkout, then the rest; by name within each.
        let rank = |c: &ReportCollector| match (
            c.owner == oxplow_config::collectors::PROJECT_EXTENSION,
            c.own,
        ) {
            (true, _) => 0,
            (false, true) => 1,
            (false, false) => 2,
        };
        all.sort_by(|a, b| {
            rank(a)
                .cmp(&rank(b))
                .then_with(|| a.owner.cmp(&b.owner))
                .then_with(|| a.spec.id.cmp(&b.spec.id))
        });
        let mut taken: std::collections::HashMap<String, (String, String)> = Default::default();
        let mut winners = Vec::new();
        for collector in all {
            let path = normalized_report_path(&self.report_path(&collector, root));
            if self.is_disabled(&collector).await {
                winners.push(collector);
                continue;
            }
            match taken.get(&path) {
                Some((owner, id)) => tracing::info!(
                    collector = %format!("{}/{}", collector.owner, collector.spec.id),
                    winner = %format!("{owner}/{id}"),
                    path = %path,
                    "a report collector reads the same report as another and is skipped: the project's own extension wins, then the first by name"
                ),
                None => {
                    taken.insert(path, (collector.owner.clone(), collector.spec.id.clone()));
                    winners.push(collector);
                }
            }
        }
        winners
    }

    /// Whether `collector` is disabled (its health). Unknown is not disabled.
    async fn is_disabled(&self, collector: &ReportCollector) -> bool {
        let Some(log) = &self.run_log else {
            return false;
        };
        let key =
            crate::collector_runner::contribution_key(&collector.namespace, &collector.spec.id);
        matches!(log.health().disabled_reason(&key).await, Ok(Some(_)))
    }

    /// [`Self::read_run_reports`] of the collectors that record `records`
    /// only, when given.
    async fn read_run_reports_of(
        &self,
        run: RunKind,
        records: Option<Records>,
        window: FreshWindow,
        origin: RunOrigin<'_>,
        root: &std::path::Path,
    ) -> RunReports {
        let cause = origin.cause();
        let mut parent = RunContext::core(oxplow_domain::Actor::System, Mode::External);
        if let Some(cause) = cause {
            parent = parent
                .caused_by(oxplow_domain::EventId(cause.event_id.clone()))
                .anchored(cause.anchors.clone());
        }
        let how = ReportRun {
            trigger: "on",
            parent: &parent,
            cause,
        };
        let mut out = RunReports::default();
        for collector in self.winning_collectors(run, records, root).await {
            let spec = &collector.spec;
            match self.read_report(&collector, Some(window), &how, root).await {
                ReportRead::Parsed {
                    output,
                    exec,
                    label,
                } => out.add(output, exec, label),
                // Why it didn't count, kept for the run's nudge; a
                // coverage collector's is the lost coverage's failed capture.
                // A collector that is off is shown as such on its own (the
                // health surface): not a read that failed.
                ReportRead::Disabled(e) => tracing::debug!(collector = %spec.id, "{e}"),
                ReportRead::Failed(e) => {
                    tracing::warn!(collector = %spec.id, "{e}");
                    let why = if e.contains(&spec.id) {
                        e
                    } else {
                        format!("collector `{}`: {e}", spec.id)
                    };
                    if spec.records == Some(Records::Coverage) {
                        out.coverage_errors.push(why.clone());
                    }
                    out.unread.push(why);
                }
                ReportRead::NotFresh | ReportRead::Missing(_) => {}
            }
        }
        out
    }

    /// A run's coverage, read from its `test.run.recorded`: the
    /// coverage collectors whose report the run wrote — around the time it
    /// was recorded — recorded as the collection reactor records a detected
    /// run's, in the run's turn (the event's anchors). One routine
    /// for every way a run is reported: a run logged with a cause is one
    /// the collection reactor detected in a tool call, whose reports it
    /// read inline (its same-call advisories and nudge depend on them), so
    /// its event reads nothing more; every other run — `oxplow.test.record_run`,
    /// a by-hand sync of a test-report collector — has its coverage read
    /// here. A run's own test report isn't read here: it *is* the run.
    pub async fn on_test_run_recorded(
        &self,
        event: &oxplow_domain::StoredEvent,
    ) -> Result<(), DomainError> {
        if event.envelope.cause.is_some() {
            return Ok(());
        }
        let Some(thread) = event.envelope.anchors.thread_id else {
            return Ok(());
        };
        let cause = RunCause {
            event_id: event.envelope.id.as_str().to_string(),
            seq: event.seq,
            anchors: event.envelope.anchors.clone(),
            at: event.envelope.at,
            started: None,
        };
        let origin = RunOrigin::Event(&cause);
        let root = self.worktree(&thread).await;
        let window = FreshWindow::around(event.envelope.at);
        let reads = self
            .read_run_reports_of(
                RunKind::Test,
                Some(Records::Coverage),
                window,
                origin,
                &root,
            )
            .await;
        if let Some((merged, source)) = &reads.coverage() {
            self.coverage_ride_along_with_retry(&thread, merged, source, origin)
                .await;
        } else if !reads.coverage_errors.is_empty() {
            self.record_coverage_failure(&thread, &reads.coverage_errors.join("; "), origin)
                .await;
        }
        Ok(())
    }

    /// Record a `test-run` observation on the thread, in `turn`. Returns
    /// the capture's id, `Ok(None)` when the thread has no stream.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_test_run(
        &self,
        thread: &ThreadId,
        command: &str,
        exit_code: Option<i64>,
        duration_ms: Option<i64>,
        passed: Option<i64>,
        failed: Option<i64>,
        total: Option<i64>,
        provenance: &str,
        source: &str,
        report: Option<&oxplow_coverage::TestReport>,
        turn: Option<i64>,
    ) -> Result<Option<i64>, DomainError> {
        self.record_test_run_caused(
            thread,
            command,
            exit_code,
            (duration_ms, passed, failed, total),
            provenance,
            source,
            report,
            RunOrigin::Command { turn },
        )
        .await
    }

    /// [`Self::record_test_run`] for a run the collection reactor saw
    /// (`cause`): the capture is keyed by the event, so a redelivery records
    /// nothing new, and the turn the command ran in holds it. Every run
    /// logs `test.run.recorded` in the capture's transaction.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_test_run_caused(
        &self,
        thread: &ThreadId,
        command: &str,
        exit_code: Option<i64>,
        (duration_ms, passed, failed, total): (Option<i64>, Option<i64>, Option<i64>, Option<i64>),
        provenance: &str,
        source: &str,
        report: Option<&oxplow_coverage::TestReport>,
        origin: RunOrigin<'_>,
    ) -> Result<Option<i64>, DomainError> {
        let cause = origin.cause();
        // OBSERVE: record the run always; attribution is separate.
        // We only need the stream to record into the substrate.
        let Some(stream_id) = self.stream_id_for(thread).await? else {
            return Ok(None);
        };
        let mut payload = serde_json::Map::new();
        // The sub-command that ran the tests; the whole call beside it
        // when it was more.
        let shown = test_run_segment(command, &self.test_patterns().await)
            .unwrap_or_else(|| command.trim().to_string());
        if shown != command.trim() {
            payload.insert("shellCommand".into(), json!(command));
        }
        payload.insert("command".into(), json!(shown));
        if let Some(c) = exit_code {
            payload.insert("exitCode".into(), json!(c));
        }
        if let Some(d) = duration_ms {
            payload.insert("durationMs".into(), json!(d));
        }
        // When oxplow parsed a JUnit report, embed the suite/case tree and
        // derive the counts from it (overriding any caller-supplied ones).
        let (passed, failed, total, skipped) = match report {
            Some(r) => {
                use oxplow_coverage::TestStatus::*;
                let (mut p, mut f, mut s) = (0i64, 0i64, 0i64);
                for suite in &r.suites {
                    for case in &suite.cases {
                        match case.status {
                            Passed => p += 1,
                            Failed => f += 1,
                            Skipped => s += 1,
                        }
                    }
                }
                payload.insert(
                    "suites".into(),
                    serde_json::to_value(&r.suites).unwrap_or(serde_json::Value::Null),
                );
                (Some(p), Some(f), Some(p + f + s), Some(s))
            }
            None => (passed, failed, total, None),
        };
        if let Some(p) = passed {
            payload.insert("passed".into(), json!(p));
        }
        if let Some(f) = failed {
            payload.insert("failed".into(), json!(f));
        }
        if let Some(t) = total {
            payload.insert("total".into(), json!(t));
        }
        if let Some(s) = skipped {
            payload.insert("skipped".into(), json!(s));
        }
        // Write the run CAPTURE into the durable fact layer: one
        // fact on `oxplow.test_case` per case, the pass/fail/skip status carried
        // as the `oxplow.status` dimension (and the suite as `oxplow.test_suite`)
        // so Count() sliced by status reconstructs the passed/failed/total
        // headline. The capture IS the run (T-E1): it carries the verbatim
        // payload in `detail_json` and its id is what the ledger claims. Recorded
        // even report-less (observe-always) — but a run that MEASURED nothing
        // (no report, no asserted counts) records under the `test-run` producer,
        // not `tests`: an empty `tests` capture reads as "suite ran, found 0
        // tests" to the zero-fill/currency logic and would collapse the
        // semi-additive oxplow.tests.* timeline to 0. Asserted counts (the MCP
        // sub-agent path) synthesize status-sliced facts — no case identity, but
        // the counts are real case-grain measurements the specs must read.
        let counted = passed.is_some() || failed.is_some() || total.is_some();
        let mut capture_id: Option<i64> = None;
        if let Some(stream_val) =
            oxplow_domain::StreamId::try_from_str(&stream_id).map(|s| s.value())
        {
            let dual = async {
                // A run with per-case results records them change-only
                // against each test's summary (`record_test_run`);
                // asserted counts have no case identity and record plainly.
                let mut facts = Vec::new();
                let mut cases: Option<(i64, Option<i64>, Vec<oxplow_db::TestCaseResult>)> = None;
                // Stop-collecting gate: only emit `oxplow.test_case` facts
                // when an enabled metric consumes that measure. When every
                // `oxplow.tests.*` metric is disabled the facts are skipped and the
                // run falls through to the record-only `test-run` producer below —
                // so the run record + detail survive, but no metric
                // facts are written and the pruned metric stays empty.
                let tests_active = self
                    .facts
                    .measure_has_active_spec("oxplow.test_case")
                    .await
                    .unwrap_or(true);
                if tests_active {
                    if let Some(r) = report {
                        let Some(measure) = self.facts.get_measure("oxplow.test_case").await?
                        else {
                            return Ok::<Option<i64>, DomainError>(None);
                        };
                        // Per-test DURATION, on the same subject as the
                        // status, when its metric is on.
                        let duration = if self
                            .facts
                            .measure_has_active_spec("oxplow.test_duration")
                            .await
                            .unwrap_or(false)
                        {
                            self.facts.get_measure("oxplow.test_duration").await?
                        } else {
                            None
                        };
                        use oxplow_coverage::TestStatus::*;
                        let mut results = Vec::new();
                        for suite in &r.suites {
                            for case in &suite.cases {
                                let status = match case.status {
                                    Passed => "passed",
                                    Failed => "failed",
                                    Skipped => "skipped",
                                };
                                results.push(oxplow_db::TestCaseResult {
                                    subject: oxplow_domain::uri::build::test_case_uri(
                                        &suite.name,
                                        &case.classname,
                                        &case.name,
                                    ),
                                    status: status.into(),
                                    time_ms: duration
                                        .as_ref()
                                        .and(case.time_ms.map(|ms| ms as f64)),
                                    dims_json: serde_json::to_string(&json!({
                                        "oxplow.status": status,
                                        "oxplow.test_suite": suite.name,
                                    }))
                                    .ok(),
                                });
                            }
                        }
                        cases = Some((measure.id, duration.map(|d| d.id), results));
                    } else if counted {
                        let Some(measure) = self.facts.get_measure("oxplow.test_case").await?
                        else {
                            return Ok::<Option<i64>, DomainError>(None);
                        };
                        let p = passed.unwrap_or(0).max(0);
                        let f = failed.unwrap_or(0).max(0);
                        let s = total.map(|t| (t - p - f).max(0)).unwrap_or(0);
                        for (status, n) in [("passed", p), ("failed", f), ("skipped", s)] {
                            for _ in 0..n {
                                facts.push(NewFact {
                                    dims_json: serde_json::to_string(&json!({
                                        "oxplow.status": status,
                                    }))
                                    .ok(),
                                    ..NewFact::new(measure.id, 1.0)
                                });
                            }
                        }
                    }
                }
                let root = self.worktree(thread).await;
                let branch = self.current_branch(&root).await;
                let snapshot_id = self
                    .snapshots
                    .latest_snapshot_id_for_stream(oxplow_domain::StreamId::new(stream_val))
                    .await
                    .ok()
                    .flatten();
                // `tests` = a measurement (report or asserted counts — a zero
                // here is a real "found 0"); `test-run` = a run record only,
                // invisible to the tests metric timeline. A measured run whose
                // tests metrics are all disabled records as a run record too
                //  — the run is remembered, but nothing feeds a pruned
                // metric.
                let producer = if (report.is_some() || counted) && tests_active {
                    "tests"
                } else {
                    "test-run"
                };
                // A test result is about a CODE STATE, not a branch name,
                // so record the commit HEAD was at when the run tested it,
                // which joins the capture to git's history (and can't be
                // backfilled after the fact). A snapshot taken while git's
                // files were exactly that commit reads exact; otherwise this
                // falls back to HEAD with `vcs_rev_exact = false`, the normal
                // case: the agent edits, then runs tests, so the tree is
                // dirty and the commit is only the nearest one. Either way the
                // snapshot can hold files git doesn't.
                let version = crate::file_ref_version::resolve(
                    &self.snapshots,
                    &*self.vcs,
                    &root,
                    snapshot_id.unwrap_or(0),
                )
                .await
                .ok();
                let mut capture = NewMetricCapture::done(stream_val, producer, source.to_string());
                capture.provenance = provenance.to_string();
                capture.thread_id = Some(thread.value());
                capture.trigger = Some(RUN_TRIGGER.into());
                capture.branch = branch;
                capture.snapshot_id = snapshot_id;
                capture.closest_vcs_rev = version.as_ref().and_then(|v| v.closest_vcs_rev.clone());
                capture.vcs_rev_exact = version.as_ref().map(|v| v.vcs_rev_exact).unwrap_or(false);
                let turn = origin.turn();
                capture.turn_id = turn;
                capture.detail_json = Self::capture_detail(
                    "test-detail",
                    &serde_json::Value::Object(payload.clone()),
                );
                capture.idempotency_key = cause.map(|c| format!("test-run:{}", c.event_id));
                let log = self.test_run_event(
                    thread,
                    stream_val,
                    turn,
                    origin,
                    oxplow_domain::events::schema::TestRunRecordedV3 {
                        run: 0, // filled with the capture id
                        command: command.to_string(),
                        exit_code,
                        passed: passed.map(|v| v.max(0) as u64),
                        failed: failed.map(|v| v.max(0) as u64),
                        skipped: skipped.map(|v| v.max(0) as u64),
                        report_parsed: report.is_some(),
                        source: source.to_string(),
                    },
                );
                let id = match cases {
                    Some((measure, duration, results)) => {
                        self.facts
                            .record_test_run(capture, results, measure, duration, Some(log))
                            .await?
                    }
                    None => {
                        self.facts
                            .record_facts_logged(capture, facts, Some(log))
                            .await?
                    }
                };
                Ok(Some(id))
            }
            .await;
            match dual {
                Ok(id) => capture_id = id,
                Err(e) => {
                    tracing::warn!(error = %e, "failed to write the test-run capture")
                }
            }
        }
        let _ = (stream_id, payload);
        Ok(capture_id)
    }

    /// The `test.run.recorded` a run capture logs with it: anchored as the
    /// cause was when the reactor saw the command, else to the thread, its
    /// stream and the turn.
    fn test_run_event(
        &self,
        thread: &ThreadId,
        stream_val: i64,
        turn: Option<i64>,
        origin: RunOrigin<'_>,
        payload: oxplow_domain::events::schema::TestRunRecordedV3,
    ) -> oxplow_db::fact_store::CaptureEvent {
        let cause = origin.cause();
        use oxplow_domain::events::schema::TestRunRecorded;
        let anchors = match cause {
            Some(c) => c.anchors.clone(),
            None => oxplow_domain::Anchors {
                stream_id: Some(oxplow_domain::StreamId::new(stream_val)),
                thread_id: Some(*thread),
                turn_id: turn,
                ..oxplow_domain::Anchors::default()
            },
        };
        let (cause_id, dedupe) = match cause {
            Some(c) => (
                Some(oxplow_domain::EventId(c.event_id.clone())),
                Some(format!("test-run:{}", c.event_id)),
            ),
            None => (None, None),
        };
        oxplow_db::fact_store::CaptureEvent {
            vocabulary: self.vocabulary.clone(),
            build: Box::new(move |capture_id| {
                let run = oxplow_domain::uri::build::run_uri(capture_id);
                let env = oxplow_domain::Envelope::typed::<TestRunRecorded>(
                    oxplow_domain::uri::build::system_source("collection"),
                    &oxplow_domain::events::schema::TestRunRecordedV3 {
                        run: capture_id,
                        ..payload.clone()
                    },
                )
                .with_anchors(anchors.clone())
                .with_subject([run])
                .with_dedupe_key_opt(dedupe.clone());
                match &cause_id {
                    Some(c) => env.with_cause(c.clone()),
                    None => env,
                }
            }),
        }
    }

    /// Run report collector `id` by hand (`oxplow.collector.sync`): read
    /// its report now, whenever it was written, and record what it parsed
    /// in `thread` — a test run, a coverage capture or a static-analysis
    /// capture — like a detected run's, with `oxplow.collector.sync oxplow_custom/<id>`
    /// as the run's command. The run is recorded as the collector's.
    pub async fn sync_report_collector(
        &self,
        thread: &ThreadId,
        owner: &str,
        id: &str,
        parent: &RunContext,
        turn: Option<i64>,
    ) -> Result<ReportSync, crate::collector_runner::RunCollectorError> {
        use crate::collector_runner::RunCollectorError;
        let root = self.worktree(thread).await;
        let collector = self
            .report_collectors(&root)
            .into_iter()
            .filter(|r| r.matches(owner, id))
            .min_by_key(|r| r.namespace != owner)
            .ok_or(RunCollectorError::NotFound)?;
        let how = ReportRun {
            trigger: "manual",
            parent,
            cause: None,
        };
        let mut reads = RunReports::default();
        match self.read_report(&collector, None, &how, &root).await {
            ReportRead::Parsed {
                output,
                exec,
                label,
            } => reads.add(output, exec, label),
            ReportRead::Failed(e) => return Err(RunCollectorError::Failed(e)),
            ReportRead::Disabled(m) => return Err(RunCollectorError::Disabled(m)),
            ReportRead::Missing(path) => {
                return Err(RunCollectorError::Failed(format!(
                    "collector `{id}`: report `{path}` isn't there; run what writes it first"
                )))
            }
            ReportRead::NotFresh => unreachable!("a by-hand run reads the report as it is"),
        }
        let command = format!("oxplow.collector.sync {owner}/{id}");
        let storage = RunCollectorError::Storage;
        Ok(match collector.spec.records {
            Some(Records::Tests) => {
                let Some((report, source)) = reads.tests() else {
                    return Ok(ReportSync::Tests { run: None });
                };
                let run = self
                    .record_test_run(
                        thread,
                        &command,
                        None,
                        None,
                        None,
                        None,
                        None,
                        "observed",
                        &source,
                        Some(report),
                        None,
                    )
                    .await
                    .map_err(storage)?;
                ReportSync::Tests { run }
            }
            Some(Records::Coverage) => {
                let Some(stream_id) = self.stream_id_for(thread).await.map_err(storage)? else {
                    return Ok(ReportSync::Coverage(CoverageIngest::NoStream));
                };
                let Some((report, source)) = reads.coverage() else {
                    return Ok(ReportSync::Coverage(CoverageIngest::NoChangedCoverage));
                };
                ReportSync::Coverage(
                    self.observe_coverage(
                        thread,
                        &stream_id,
                        report,
                        &source,
                        RunOrigin::Command { turn },
                    )
                    .await
                    .map_err(storage)?,
                )
            }
            Some(Records::Analysis) | None => {
                if self.stream_id_for(thread).await.map_err(storage)?.is_none() {
                    return Ok(ReportSync::Analysis(AnalysisIngest::NoStream));
                }
                let Some((report, source)) = reads.analysis() else {
                    return Ok(ReportSync::Analysis(AnalysisIngest::Off));
                };
                let (mut error_count, mut warning_count, mut info_count, mut note_count) =
                    (0u64, 0, 0, 0);
                for f in &report.findings {
                    use oxplow_coverage::Severity::*;
                    match f.severity {
                        Error => error_count += 1,
                        Warning => warning_count += 1,
                        Info => info_count += 1,
                        Note => note_count += 1,
                    }
                }
                // No baseline gate: findings are ABSOLUTE (current-file),
                // not diff-relative like coverage.
                ReportSync::Analysis(
                    match self
                        .record_static_analysis(
                            thread,
                            &command,
                            Some(report),
                            &reads.analyzers,
                            &source,
                            turn,
                        )
                        .await
                        .map_err(storage)?
                    {
                        Some(run) => AnalysisIngest::Stored {
                            run,
                            error_count,
                            warning_count,
                            info_count,
                            note_count,
                            findings: report.findings.len(),
                        },
                        None => AnalysisIngest::Off,
                    },
                )
            }
        })
    }

    /// The capture-spine detail envelope (T-E1): the verbatim per-run
    /// payload wrapped as `{"kind": <detail kind>, "payload": {…}}`, stored in
    /// `metric_capture.detail_json`. The kind discriminates the three run
    /// producers (test-detail / coverage-detail / analysis-detail) for the
    /// observations panel + the read-time diff-coverage derivation.
    fn capture_detail(kind: &str, payload: &serde_json::Value) -> Option<String> {
        serde_json::to_string(&json!({ "kind": kind, "payload": payload })).ok()
    }

    /// Content identity for an idempotent report ingest: a hash over the
    /// producer, the basis it was measured against (git version + snapshot), and
    /// the verbatim payload envelope, so a REPLAYED report (a hook that fired
    /// twice, `ingest_coverage`/`ingest_analysis` called again) dedupes to the
    /// same capture instead of double-counting additive facts. `None` when
    /// there's no payload to identify by — such a capture always inserts fresh.
    ///
    /// A run an event caused is that event's: told of again it is the same
    /// one, and a later run that found the same is another.
    fn ingest_idempotency_key(
        producer: &str,
        cause: Option<&RunCause>,
        vcs_rev: Option<&str>,
        snapshot_id: Option<i64>,
        detail_json: Option<&str>,
    ) -> Option<String> {
        let detail = detail_json?;
        let of = match cause {
            Some(cause) => cause.event_id.clone(),
            None => format!(
                "{}|{}",
                vcs_rev.unwrap_or(""),
                snapshot_id.map(|s| s.to_string()).unwrap_or_default(),
            ),
        };
        let identity = format!("{producer}|{of}|{detail}");
        Some(crate::blob_store::BlobStore::hash(identity.as_bytes()))
    }

    /// Mirror a static-analysis result into the metric substrate (best-effort):
    /// an analyzer run + `oxplow.analysis.{errors,warnings}` gauge samples + one
    /// `metric_finding` per lint finding (located detail).
    #[allow(clippy::too_many_arguments)]
    async fn mirror_analysis_metrics(
        &self,
        thread: &ThreadId,
        stream_id: &str,
        source: &str,
        analyzers: &[String],
        report: &oxplow_coverage::AnalysisReport,
        snapshot_id: Option<i64>,
        vcs_rev: Option<String>,
        vcs_rev_exact: bool,
        detail: Option<serde_json::Value>,
        origin: RunOrigin<'_>,
    ) -> Result<Option<i64>, DomainError> {
        let turn = origin.turn();
        let Some(stream_val) = oxplow_domain::StreamId::try_from_str(stream_id).map(|s| s.value())
        else {
            return Ok(None);
        };
        let branch = self
            .current_branch(
                &self
                    .worktrees
                    .resolve(Some(stream_id))
                    .await
                    .into_local_path(),
            )
            .await;
        let analyzer = analyzers
            .first()
            .cloned()
            .unwrap_or_else(|| "analysis".to_string());
        // The capture-spine copy of the verbatim payload (T-E1).
        let capture_detail_json = detail
            .as_ref()
            .and_then(|d| Self::capture_detail("analysis-detail", d));
        let dual = async {
            // Stop-collecting gate: skip the analysis capture entirely when
            // no enabled metric consumes `oxplow.lint_hit` (both `oxplow.analysis.*`
            // disabled). The code-quality findings store is written elsewhere and
            // is unaffected.
            if !self
                .facts
                .measure_has_active_spec("oxplow.lint_hit")
                .await
                .unwrap_or(true)
            {
                return Ok::<Option<i64>, DomainError>(None);
            }
            let Some(measure) = self.facts.get_measure("oxplow.lint_hit").await? else {
                return Ok::<Option<i64>, DomainError>(None);
            };
            // A CLEAN report still writes its (empty) capture — "this
            // analysis ran and found nothing" is what lets the errors/
            // warnings series drop back to zero.
            use oxplow_coverage::Severity::*;
            let mut facts = Vec::with_capacity(report.findings.len());
            for f in &report.findings {
                let severity = match f.severity {
                    Error => "error",
                    Warning => "warning",
                    Info => "info",
                    Note => "note",
                };
                facts.push(NewFact {
                    subject: Some(oxplow_domain::uri::build::file_uri(&f.path)),
                    path: Some(f.path.clone()),
                    line: f.line.map(|l| l as i64),
                    severity: Some(severity.into()),
                    rule: f.rule.clone(),
                    detail: Some(f.message.clone()),
                    ..NewFact::new(measure.id, 1.0)
                });
            }
            let mut capture =
                NewMetricCapture::done(stream_val, analyzer.clone(), source.to_string());
            capture.thread_id = Some(thread.value());
            capture.trigger = Some(RUN_TRIGGER.into());
            capture.snapshot_id = snapshot_id;
            capture.closest_vcs_rev = vcs_rev.clone();
            capture.vcs_rev_exact = vcs_rev_exact;
            capture.branch = branch.clone();
            capture.turn_id = turn;
            capture.detail_json = capture_detail_json;
            capture.idempotency_key = Self::ingest_idempotency_key(
                &analyzer,
                origin.cause(),
                vcs_rev.as_deref(),
                snapshot_id,
                capture.detail_json.as_deref(),
            );
            let id = self.facts.record_facts(capture, facts).await?;
            Ok(Some(id))
        }
        .await;
        // A failed write is the caller's to report.
        dual
    }

    /// The id of a coverage sub-measure (`oxplow.coverage.branch`/`.function`,) IFF an enabled spec consumes it — else `None` (the per-measure
    /// stop-collecting gate). Lookup errors read as "not active" so a
    /// branch/function hiccup never sinks the line-coverage capture.
    async fn active_coverage_measure(&self, key: &str) -> Option<i64> {
        if !self
            .facts
            .measure_has_active_spec(key)
            .await
            .unwrap_or(false)
        {
            return None;
        }
        self.facts
            .get_measure(key)
            .await
            .ok()
            .flatten()
            .map(|m| m.id)
    }

    /// OBSERVE-ALWAYS coverage: record the **absolute** whole-report
    /// coverage — per-file instrumented/covered line-sets, verbatim, in the
    /// capture's `coverage-detail` envelope + an `oxplow.coverage.abs_pct`
    /// headline — pinned to a take of the code the report measured,
    /// with NO baseline. A request's diff-coverage is derived from
    /// these line-sets with its analysis ([`Self::diff_coverage`]). The
    /// capture is the turn's the run was made in.
    async fn observe_coverage(
        &self,
        thread: &ThreadId,
        stream_id: &str,
        report: &oxplow_coverage::CoverageReport,
        source: &str,
        origin: RunOrigin<'_>,
    ) -> Result<CoverageIngest, DomainError> {
        // Stop-collecting gate: with the coverage metric disabled, no
        // enabled spec consumes `oxplow.coverage` — record nothing (no capture, no
        // diff-coverage). Reads see it turned off.
        if !self
            .facts
            .measure_has_active_spec("oxplow.coverage")
            .await
            .unwrap_or(true)
        {
            return Ok(CoverageIngest::NoChangedCoverage);
        }
        let Some((abs_pct, total_cov, total_instr, payload)) = coverage_abs_payload(report) else {
            return Ok(CoverageIngest::NoChangedCoverage);
        };

        // The capture IS the run (T-E1), in the turn it was made in.
        let turn = origin.turn();
        // Pin to a take of the code the report measured,
        // observe-always.
        let pin = self
            .measured_snapshot(thread, stream_id, turn, origin)
            .await;
        let root = self
            .worktrees
            .resolve(Some(stream_id))
            .await
            .into_local_path();
        let version = match pin {
            Some(p) => file_ref_version::resolve(&self.snapshots, &*self.vcs, &root, p).await?,
            None => file_ref_version::ResolvedFileVersion {
                local_snapshot_id: 0,
                closest_vcs_rev: None,
                vcs_rev_exact: false,
            },
        };

        // The run CAPTURE: one fact on `oxplow.coverage` per file,
        // value = its line-%, numerator/denominator = covered/instrumented
        // counts so the engine re-derives the headline as Σcovered/Σinstrumented
        // (non-additive ratio) instead of averaging pre-rolled percentages; the
        // verbatim per-file line-sets ride in `detail_json` (the read-time
        // diff-coverage derivation + observations panel read them, T-E1).
        let mut capture_id: Option<i64> = None;
        if let Some(stream_val) =
            oxplow_domain::StreamId::try_from_str(stream_id).map(|s| s.value())
        {
            let dual = async {
                let Some(measure) = self.facts.get_measure("oxplow.coverage").await? else {
                    return Ok::<Option<i64>, DomainError>(None);
                };
                // Branch/function coverage ride the SAME capture as extra
                // per-file facts on their own measures — but only when an enabled
                // spec consumes them (the stop-collecting gate, per measure), and
                // only for files whose report actually carried the counts
                // (`*_found > 0` — a line-only report leaves them 0, which must not
                // read as "0% branch coverage").
                let branch_measure = self.active_coverage_measure("oxplow.coverage.branch").await;
                let function_measure = self
                    .active_coverage_measure("oxplow.coverage.function")
                    .await;
                let mut facts = Vec::new();
                for (path, fc) in &report.files {
                    let ratio_fact = |measure_id: i64, hit: u32, found: u32| NewFact {
                        numerator: Some(hit as f64),
                        denominator: Some(found as f64),
                        subject: Some(oxplow_domain::uri::build::file_uri(path)),
                        path: Some(path.clone()),
                        ..NewFact::new(measure_id, hit as f64 / found as f64 * 100.0)
                    };
                    if let Some(bm) = branch_measure {
                        if fc.branches_found > 0 {
                            facts.push(ratio_fact(bm, fc.branches_hit, fc.branches_found));
                        }
                    }
                    if let Some(fm) = function_measure {
                        if fc.functions_found > 0 {
                            facts.push(ratio_fact(fm, fc.functions_hit, fc.functions_found));
                        }
                    }
                    let instr = fc.instrumented.len();
                    if instr == 0 {
                        continue;
                    }
                    let covered = fc.covered.len();
                    let pct = covered as f64 / instr as f64 * 100.0;
                    facts.push(NewFact {
                        numerator: Some(covered as f64),
                        denominator: Some(instr as f64),
                        subject: Some(oxplow_domain::uri::build::file_uri(path)),
                        path: Some(path.clone()),
                        ..NewFact::new(measure.id, pct)
                    });
                }
                let branch = self.current_branch(&root).await;
                let snapshot_id =
                    (version.local_snapshot_id != 0).then_some(version.local_snapshot_id);
                let mut capture = NewMetricCapture::done(stream_val, "coverage", source);
                capture.thread_id = Some(thread.value());
                capture.trigger = Some(RUN_TRIGGER.into());
                capture.snapshot_id = snapshot_id;
                capture.closest_vcs_rev = version.closest_vcs_rev.clone();
                capture.vcs_rev_exact = version.vcs_rev_exact;
                capture.basis_ref = version.closest_vcs_rev.clone();
                capture.branch = branch;
                capture.turn_id = turn;
                capture.detail_json = Self::capture_detail("coverage-detail", &payload);
                capture.idempotency_key = Self::ingest_idempotency_key(
                    "coverage",
                    origin.cause(),
                    version.closest_vcs_rev.as_deref(),
                    snapshot_id,
                    capture.detail_json.as_deref(),
                );
                let log = self.coverage_event(thread, stream_val, turn, origin, abs_pct, source);
                let id = self
                    .facts
                    .record_facts_logged(capture, facts, Some(log))
                    .await?;
                Ok(Some(id))
            }
            .await;
            // A failed write is the caller's to retry or record.
            capture_id = dual?;
        }
        // No coverage measure: nothing records it.
        let Some(run) = capture_id else {
            return Ok(CoverageIngest::NoChangedCoverage);
        };

        Ok(CoverageIngest::Stored {
            run,
            summary_pct: abs_pct,
            changed_lines: total_instr,
            covered_lines: total_cov,
        })
    }

    /// The snapshot a run's report measured (coverage
    /// analysis): a take of the
    /// stream's worktree now, as the run's report is recorded. The take is
    /// the code the run measured only while nothing changed after the run
    /// ended, so a run delivered late (a file in the take written after
    /// the run's `cause.at`) gets no pin — no diff rather than a wrong one.
    /// An explicit ingest (no cause) is of the code as it stands.
    async fn measured_snapshot(
        &self,
        thread: &ThreadId,
        stream_id: &str,
        turn: Option<i64>,
        origin: RunOrigin<'_>,
    ) -> Option<i64> {
        let cause = origin.cause();
        let stream = oxplow_domain::StreamId::try_from_str(stream_id)?;
        let capture = self.captures.get(&stream)?;
        capture.await_initial_ready().await;
        let active = self.marks.as_ref()?.active()?;
        let taken = active
            .mark(&oxplow_domain::snapshot::MarkRequest {
                thread: Some(*thread),
                turn,
                ..oxplow_domain::snapshot::MarkRequest::new(
                    stream,
                    oxplow_domain::snapshot::SnapshotTrigger::RunMeasured,
                )
            })
            .await;
        let id = match taken {
            Ok(marked) => marked?.snapshot,
            Err(e) => {
                tracing::warn!(error = %e, "coverage: the measured snapshot failed");
                return None;
            }
        };
        if let Some(cause) = cause {
            let ended = cause.at.unix_ms();
            let tree = self.snapshots.tree_at(id).await.ok()?;
            if tree
                .values()
                .any(|entry| entry.mtime_ms.is_some_and(|m| m > ended))
            {
                return None;
            }
        }
        Some(id)
    }

    /// Derive a window's **diff-coverage** from a run's stored ABSOLUTE
    /// per-file line-sets: the lines that changed between the window's
    /// start snapshot and `measured`, the snapshot the run's capture is pinned
    /// to — the code the run measured, never a working tree, so it
    /// holds for a worktree stream and doesn't drift after the run. Computed
    /// when the analysis is (`request_analysis`), so a run read after the
    /// request finished still produces a diff. Returns `(summary_pct,
    /// diff_payload)`, or `None` when either snapshot is unknown, a side's
    /// bytes are gone, or no changed instrumented lines overlap.
    /// `diff_payload` is the shape the panel renders; it names the revisions
    /// its line numbers are of (`base` the window's start snapshot,
    /// `measured` the run's, as `snap:<id>` revisions) and the `capture`
    /// that is the run, since a request's review diff can end at a later
    /// snapshot than the one measured.
    async fn diff_coverage(
        &self,
        window: &Window,
        measured: Option<i64>,
        capture: i64,
        abs_payload: &serde_json::Value,
    ) -> Result<Option<(f64, serde_json::Value)>, DomainError> {
        let (Some(start), Some(measured)) = (window.start_snapshot_id, measured) else {
            return Ok(None);
        };
        // The changed lines come from both sides' bytes.
        if let Some(reason) = self.captures.no_contents_reason() {
            tracing::info!(window = %window.key, "diff coverage skipped: {reason}");
            return Ok(None);
        }
        let start_tree = self.snapshots.tree_at(start).await?;
        let measured_tree = self.snapshots.tree_at(measured).await?;
        let to_set = |v: Option<&serde_json::Value>| -> BTreeSet<u32> {
            v.and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_u64().map(|n| n as u32))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut total_changed = 0usize;
        let mut total_covered = 0usize;
        let mut files_payload = Vec::new();
        for f in abs_payload
            .get("files")
            .and_then(|v| v.as_array())
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let Some(path) = f.get("path").and_then(|p| p.as_str()) else {
                continue;
            };
            let Some(changed) = self.changed_lines_between(path, &start_tree, &measured_tree)
            else {
                return Ok(None);
            };
            if changed.is_empty() {
                continue;
            }
            let instrumented = to_set(f.get("instrumented"));
            let covered = to_set(f.get("covered"));
            let changed_instr: BTreeSet<u32> =
                instrumented.intersection(&changed).copied().collect();
            if changed_instr.is_empty() {
                continue;
            }
            let changed_cov: BTreeSet<u32> =
                covered.intersection(&changed_instr).copied().collect();
            let uncovered: Vec<u32> = changed_instr.difference(&changed_cov).copied().collect();
            total_changed += changed_instr.len();
            total_covered += changed_cov.len();
            files_payload.push(json!({ "path": path, "uncoveredChangedLines": uncovered }));
        }
        if total_changed == 0 {
            return Ok(None);
        }
        let summary_pct = (total_covered as f64 / total_changed as f64) * 100.0;
        Ok(Some((
            summary_pct,
            json!({
                "summaryPct": summary_pct,
                "changedLines": total_changed,
                "coveredLines": total_covered,
                "base": format!("snap:{start}"),
                "measured": format!("snap:{measured}"),
                "capture": capture,
                "files": files_payload,
            }),
        )))
    }

    /// One coverage ride-along attempt: resolve the thread's stream and record
    /// the absolute report. `Ok` when the thread has no stream — nothing to do.
    async fn try_observe_coverage(
        &self,
        thread: &ThreadId,
        report: &oxplow_coverage::CoverageReport,
        source: &str,
        origin: RunOrigin<'_>,
    ) -> Result<(), DomainError> {
        if let Some(stream_id) = self.stream_id_for(thread).await? {
            self.observe_coverage(thread, &stream_id, report, source, origin)
                .await?;
        }
        Ok(())
    }

    /// The `test.coverage.recorded` a coverage capture logs with it.
    fn coverage_event(
        &self,
        thread: &ThreadId,
        stream_val: i64,
        turn: Option<i64>,
        origin: RunOrigin<'_>,
        lines_pct: f64,
        source: &str,
    ) -> oxplow_db::fact_store::CaptureEvent {
        let cause = origin.cause();
        use oxplow_domain::events::schema::{TestCoverageRecorded, TestCoverageRecordedV1};
        let anchors = match cause {
            Some(c) => c.anchors.clone(),
            None => oxplow_domain::Anchors {
                stream_id: Some(oxplow_domain::StreamId::new(stream_val)),
                thread_id: Some(*thread),
                turn_id: turn,
                ..oxplow_domain::Anchors::default()
            },
        };
        let cause_id = cause.map(|c| oxplow_domain::EventId(c.event_id.clone()));
        let dedupe = cause.map(|c| format!("coverage:{}", c.event_id));
        let source = source.to_string();
        oxplow_db::fact_store::CaptureEvent {
            vocabulary: self.vocabulary.clone(),
            build: Box::new(move |capture_id| {
                let env = oxplow_domain::Envelope::typed::<TestCoverageRecorded>(
                    oxplow_domain::uri::build::system_source("collection"),
                    &TestCoverageRecordedV1 {
                        capture: capture_id,
                        lines_pct: Some(lines_pct),
                        branches_pct: None,
                        source: source.clone(),
                    },
                )
                .with_anchors(anchors.clone())
                .with_subject([oxplow_domain::uri::build::run_uri(capture_id)])
                .with_dedupe_key_opt(dedupe.clone());
                match &cause_id {
                    Some(c) => env.with_cause(c.clone()),
                    None => env,
                }
            }),
        }
    }

    /// The coverage leg with one retry. The detached collection task
    /// runs right after a test command — DB contention or a snapshot-lookup
    /// hiccup is transient, and without a retry one swallowed error means the
    /// run's coverage simply never exists (fatal when it was a request's
    /// last run). When both attempts lose, the miss is made durable
    /// via [`Self::record_coverage_failure`].
    async fn coverage_ride_along_with_retry(
        &self,
        thread: &ThreadId,
        report: &oxplow_coverage::CoverageReport,
        source: &str,
        origin: RunOrigin<'_>,
    ) {
        let first = match self
            .try_observe_coverage(thread, report, source, origin)
            .await
        {
            Ok(()) => return,
            Err(e) => e,
        };
        tracing::warn!(error = %first, "coverage ride-along failed; retrying once");
        tokio::time::sleep(COVERAGE_RETRY_DELAY).await;
        if let Err(e) = self
            .try_observe_coverage(thread, report, source, origin)
            .await
        {
            tracing::warn!(error = %e, "coverage ride-along failed after retry");
            self.record_coverage_failure(thread, &format!("{first}; retry: {e}"), origin)
                .await;
        }
    }

    /// Durable visibility for a dropped coverage leg: a facts-empty
    /// `status = failed` coverage capture carrying the error — the same
    /// convention as gauge failures — so the miss is queryable in the
    /// substrate instead of living only in a tty warn. Best-effort.
    async fn record_coverage_failure(&self, thread: &ThreadId, error: &str, origin: RunOrigin<'_>) {
        let cause = origin.cause();
        let stream_val = match self.stream_id_for(thread).await {
            Ok(Some(sid)) => match oxplow_domain::StreamId::try_from_str(&sid) {
                Some(s) => s.value(),
                None => return,
            },
            // Can't resolve even the stream — the warn above is all we have.
            _ => return,
        };
        let mut capture = NewMetricCapture::done(stream_val, "coverage", "coverage-report");
        capture.status = "failed".into();
        capture.error = Some(error.to_string());
        capture.thread_id = Some(thread.value());
        capture.trigger = Some(RUN_TRIGGER.into());
        capture.turn_id = origin.turn();
        capture.idempotency_key = cause.map(|c| format!("coverage-failure:{}", c.event_id));
        if let Err(e) = self.facts.record_facts(capture, Vec::new()).await {
            tracing::warn!(error = %e, "coverage failure record write failed");
        }
    }

    /// A finished shell call's entry point: detect a test and/or
    /// static-analysis run, record it, and ride along to coverage /
    /// findings. The collection reactor runs it (P3.6) with `cause`, the
    /// `agent.tool.finished` event of a `shell` call — every capture and nudge
    /// is keyed by it and anchored to its turn, the turn the command ran in,
    /// which holds what it records. The nudge is persisted (the hook
    /// response picks it up); the returned text is for callers that want it.
    pub async fn on_shell_run(
        &self,
        thread: &ThreadId,
        bash: ShellRun<'_>,
        origin: RunOrigin<'_>,
    ) -> Result<Option<String>, DomainError> {
        let cause = origin.cause();
        if bash.command.trim().is_empty() {
            return Ok(None);
        }
        let cfg = self.testing_cfg();
        let test_patterns = self.test_patterns().await;
        let mut analysis_patterns = self
            .declared_patterns(oxplow_config::collectors::RunKind::Analysis)
            .await;
        analysis_patterns.extend(cfg.analysis_patterns.clone());
        let is_test = detect_test_run(bash.command, &test_patterns);
        let is_analysis = detect_analysis_run(bash.command, &analysis_patterns);
        if !is_test && !is_analysis {
            return Ok(None);
        }
        // OBSERVE-ALWAYS: tests + analysis are always recorded;
        // attribution is the turn's, never a precondition for recording.

        // Reports this run could have written: judged at the run's own
        // time, so a redelivery (a crash before the checkpoint, a retried
        // dead letter, a pump backlog) sees what the first delivery saw.
        let window = cause.map_or_else(FreshWindow::ending_now, |c| {
            FreshWindow::of_run(c.started, c.at)
        });
        // The run's reports are its own checkout's.
        let root = self.worktree(thread).await;

        // Static-analysis ride-along (OBSERVE-ALWAYS): when an analyzer ran,
        // record a static-analysis observation — command-only (the ran-record)
        // when none of its report collectors read a report it wrote, or
        // carrying their merged findings.
        if is_analysis {
            let reads = self
                .read_run_reports(RunKind::Analysis, window, origin, &root)
                .await;
            let (report, source) = match reads.analysis() {
                Some((r, source)) => (Some(r.clone()), source),
                None => (None, "analysis-report".to_string()),
            };
            let analyzers = reads.analyzers.clone();
            // Leg isolation: one leg's transient error must not kill
            // the legs after it — the test-run + coverage recording below is
            // independent of whether this analysis write landed.
            if let Err(e) = self
                .record_static_analysis_caused(
                    thread,
                    bash.command,
                    report.as_ref(),
                    &analyzers,
                    &source,
                    origin,
                )
                .await
            {
                tracing::warn!(error = %e, "analysis ride-along failed");
            }
        }

        // A pure analysis run (no test patterns matched) is done — the
        // test-run / coverage / nudge path below is test-specific.
        if !is_test {
            return Ok(None);
        }
        // The test run's report collectors, each reading the report it wrote
        // (each test stack writes its own; the freshness window leaves out
        // stale ones from prior runs or other stacks), merged by kind.
        let reads = self
            .read_run_reports(RunKind::Test, window, origin, &root)
            .await;
        // Trust tier rides in `source`: "post-tool-bash" for the plain hook /
        // in-process parsers, "exec:<ids>" when a lower-trust program
        // parser produced the suites (mirrors the coverage path).
        let (report, source) = match reads.tests() {
            Some((r, source)) => (Some(r.clone()), source),
            None => (None, "post-tool-bash".to_string()),
        };
        // Leg isolation: a failed test-run write still lets the
        // coverage below record — the report on disk is real either way.
        if let Err(e) = self
            .record_test_run_caused(
                thread,
                bash.command,
                bash.exit_code,
                (bash.duration_ms, None, None, None),
                "observed",
                &source,
                report.as_ref(),
                origin,
            )
            .await
        {
            tracing::warn!(error = %e, "test-run ride-along failed");
        }
        // Coverage ride-along (OBSERVE-ALWAYS): record the ABSOLUTE
        // report always; a request's diff is derived with its analysis (it
        // lands in v_request_observation).
        // A transient error here used to silently drop the run's coverage
        //  — now it retries once and, when both attempts (or the parse
        // of a fresh report) lose, records a durable `failed` capture.
        let coverage = reads.coverage();
        if let Some((merged, source)) = &coverage {
            // The label says whether a lower-trust program parser produced it.
            self.coverage_ride_along_with_retry(thread, merged, source, origin)
                .await;
        }
        // A report that failed is lost whether or not another parsed.
        if !reads.coverage_errors.is_empty() {
            self.record_coverage_failure(thread, &reads.coverage_errors.join("; "), origin)
                .await;
        }
        // A run delivered after its freshness window can't be judged: the
        // agent has moved on, and its reports may since have been rewritten.
        // Record it (above), advise nothing.
        if cause.is_some_and(|c| {
            oxplow_domain::Timestamp::now().unix_ms() - c.at.unix_ms() > REPORT_FRESH_WINDOW_MS
        }) {
            return Ok(None);
        }
        // Make missing report details visible to the person without putting
        // instructions in the agent's next tool response.
        let produced_report = report.is_some() || coverage.is_some();
        let ran_the_runner = reads.unread.is_empty()
            && test_run_segment(bash.command, &test_patterns)
                .is_some_and(|run| names_configured_runner(&cfg, &run));
        // A report that couldn't be read is said even when another parsed.
        if reads.unread.is_empty() && (produced_report || ran_the_runner) {
            return Ok(None);
        }
        let message = if reads.unread.is_empty() {
            let wired = self.report_collectors(&root).iter().any(|c| {
                matches!(
                    c.spec.records,
                    Some(
                        oxplow_config::collectors::Records::Tests
                            | oxplow_config::collectors::Records::Coverage
                    )
                )
            });
            report_nudge_message(&cfg, wired)
        } else {
            Some(unread_reports_message(&reads.unread))
        };
        if let Some(message) = message {
            let request = self.request_of_turn(origin.turn()).await;
            if self.mark_nudged(thread, request).await {
                self.persist_nudge(
                    thread,
                    Raised {
                        kind: "report-less-run",
                        message: &message,
                        trigger: bash.command,
                        audience: oxplow_db::Audience::Person,
                    },
                    origin,
                )
                .await;
                return Ok(Some(message));
            }
        }
        Ok(None)
    }

    /// Persist a fired nudge (best-effort; the renderer re-reads
    /// `v_agent_nudge` when it lands). Called only AFTER the
    /// one-shot dedup gates pass, so a deduped/non-fired nudge is never
    /// stored. Never fails the hook: a persistence error is logged and
    /// swallowed.
    pub(crate) async fn persist_nudge(
        &self,
        thread: &ThreadId,
        nudge: Raised<'_>,
        origin: RunOrigin<'_>,
    ) {
        let cause = origin.cause();
        let kind = nudge.kind;
        let new = NewAgentNudge {
            audience: nudge.audience,
            thread_id: thread.to_string(),
            kind: kind.to_string(),
            message: nudge.message.to_string(),
            trigger: Some(nudge.trigger.to_string()),
            turn_id: origin.turn(),
            cause: cause.map(|c| c.event_id.clone()),
        };
        match self.nudges.record(new).await {
            // Already fired for this cause (a redelivered event).
            Ok(None) => {}
            Ok(Some(_)) => {
                // Project the fired nudge into the metric substrate:
                // `agent.nudges.fired` is an agent-activity signal — the agent
                // drifted off-task often enough to be corrected.
                self.project_nudge_metric(thread, kind, origin).await;
            }
            Err(err) => tracing::warn!(?err, "persisting agent nudge failed"),
        }
    }

    /// Project one `agent.nudges.fired` event sample into the unified
    /// substrate. The nudge `kind` is the subject (so the explorer can break
    /// down which guardrail fired). Event kind → run-less. Best-effort: a
    /// metric write error is logged and never fails the hook. Lower is
    /// better — fewer nudges means the agent stayed on task.
    async fn project_nudge_metric(&self, thread: &ThreadId, kind: &str, origin: RunOrigin<'_>) {
        let stream_val = match self.threads.get(thread).await {
            Ok(Some(t)) => t.stream_id.value(),
            _ => return,
        };
        let branch = self.current_branch(&self.worktree(thread).await).await;
        let result = async {
            // Stop-collecting gate: skip when the `agent.nudges.fired`
            // metric is disabled (nothing consumes `oxplow.nudge`). The nudge
            // itself still fires + persists — only the analytics fact is skipped.
            if !self
                .facts
                .measure_has_active_spec("oxplow.nudge")
                .await
                .unwrap_or(true)
            {
                return Ok::<(), DomainError>(());
            }
            // One fact on the `oxplow.nudge` event measure (value 1), the nudge
            // kind as subject so Sum reconstructs the fired count.
            if let Some(measure) = self.facts.get_measure("oxplow.nudge").await? {
                let fact = NewFact {
                    subject: Some(oxplow_domain::uri::build::keyed(
                        oxplow_domain::uri::resources::NUDGE,
                        kind,
                    )),
                    ..NewFact::new(measure.id, 1.0)
                };
                let mut capture = NewMetricCapture::done(stream_val, "nudges", "nudges");
                capture.thread_id = Some(thread.value());
                capture.trigger = Some("continuous".into());
                capture.branch = branch;
                capture.turn_id = origin.turn();
                self.facts.record_facts(capture, vec![fact]).await?;
            }
            Ok::<(), DomainError>(())
        }
        .await;
        if let Err(e) = result {
            tracing::warn!(error = %e, "failed to project nudge into metric substrate")
        }
    }

    /// The request of turn `turn` (none: no turn, or one recorded before
    /// requests were).
    async fn request_of_turn(&self, turn: Option<i64>) -> Option<i64> {
        let turn = turn?;
        self.nudges
            .database()
            .read(move |c| {
                use rusqlite::OptionalExtension as _;
                c.query_row(
                    "SELECT request_id FROM agent_turn WHERE id = ?1",
                    [turn],
                    |r| r.get::<_, Option<i64>>(0),
                )
                .optional()
                .map(Option::flatten)
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .ok()
            .flatten()
    }

    /// Record that the request (else the thread) has been nudged about
    /// a report-less run. `true` the first time (caller should nudge),
    /// `false` afterwards — durably (`once_mark`), so a restart doesn't
    /// repeat it; the next request is fresh. A failed write reads as
    /// "already nudged": don't nag on an error.
    async fn mark_nudged(&self, thread: &ThreadId, request: Option<i64>) -> bool {
        let scope = match request {
            Some(r) => oxplow_db::OnceScope::request(thread.value(), r),
            None => oxplow_db::OnceScope::thread(thread.value()),
        };
        self.nudges
            .claim_once(scope, "report-less-run")
            .await
            .unwrap_or(false)
    }

    /// Record a `static-analysis` observation. OBSERVE-ALWAYS: analysis
    /// findings are absolute (current-file, not window-relative), so the run is
    /// always recorded, in the turn it was made in. This single kind is both the ran-record (when
    /// `report` is `None` — analyzer ran but regenerated no parseable report) and
    /// the findings (when a report parsed). The headline metric is the
    /// error+warning count (lower = better). Returns the run's capture, or
    /// `Ok(None)` when there's no stream, no report, or no enabled metric
    /// reads static analysis.
    pub async fn record_static_analysis(
        &self,
        thread: &ThreadId,
        command: &str,
        report: Option<&oxplow_coverage::AnalysisReport>,
        analyzers: &[String],
        source: &str,
        turn: Option<i64>,
    ) -> Result<Option<i64>, DomainError> {
        self.record_static_analysis_caused(
            thread,
            command,
            report,
            analyzers,
            source,
            RunOrigin::Command { turn },
        )
        .await
    }

    /// [`Self::record_static_analysis`] for a run the reactor saw: the turn
    /// the command ran in holds it. (A redelivery is already safe: only a
    /// parsed report writes a capture, keyed by its content.)
    async fn record_static_analysis_caused(
        &self,
        thread: &ThreadId,
        command: &str,
        report: Option<&oxplow_coverage::AnalysisReport>,
        analyzers: &[String],
        source: &str,
        origin: RunOrigin<'_>,
    ) -> Result<Option<i64>, DomainError> {
        let Some(stream_id) = self.stream_id_for(thread).await? else {
            return Ok(None);
        };
        let mut payload = serde_json::Map::new();
        payload.insert("command".into(), json!(command));
        if !analyzers.is_empty() {
            payload.insert("analyzer".into(), json!(analyzers.join(", ")));
        }
        let metric_value = report.map(|r| {
            use oxplow_coverage::Severity::*;
            let (mut errors, mut warnings, mut info, mut note) = (0u64, 0u64, 0u64, 0u64);
            for f in &r.findings {
                match f.severity {
                    Error => errors += 1,
                    Warning => warnings += 1,
                    Info => info += 1,
                    Note => note += 1,
                }
            }
            payload.insert("errorCount".into(), json!(errors));
            payload.insert("warningCount".into(), json!(warnings));
            payload.insert("infoCount".into(), json!(info));
            payload.insert("noteCount".into(), json!(note));
            payload.insert(
                "findings".into(),
                serde_json::to_value(&r.findings).unwrap_or(serde_json::Value::Null),
            );
            (errors + warnings) as f64
        });

        // Pin a parsed report's capture to a take of the code the analyzer
        // ran on (as coverage does); a report-less run
        // records no capture, so takes nothing.
        let pin = match report {
            Some(_) => {
                let turn = origin.turn();
                self.measured_snapshot(thread, &stream_id, turn, origin)
                    .await
            }
            None => None,
        };
        let (local_snapshot_id, closest_vcs_rev, vcs_rev_exact) = match pin {
            Some(p) => {
                let root = self
                    .worktrees
                    .resolve(Some(&stream_id))
                    .await
                    .into_local_path();
                let v = file_ref_version::resolve(&self.snapshots, &*self.vcs, &root, p).await?;
                (
                    Some(v.local_snapshot_id),
                    v.closest_vcs_rev,
                    v.vcs_rev_exact,
                )
            }
            None => (None, None, false),
        };

        // Dual-write into the unified metric substrate (best-effort), when a
        // report was parsed (command-only analyzer runs have no counts → no run).
        let run_id = if let Some(r) = report {
            self.mirror_analysis_metrics(
                thread,
                &stream_id,
                source,
                analyzers,
                r,
                local_snapshot_id,
                closest_vcs_rev.clone(),
                vcs_rev_exact,
                Some(serde_json::Value::Object(payload.clone())),
                origin,
            )
            .await?
        } else {
            None
        };
        let _ = (
            stream_id,
            metric_value,
            payload,
            local_snapshot_id,
            closest_vcs_rev,
            vcs_rev_exact,
        );
        Ok(run_id)
    }

    /// The observations of `window` (`v_request_observation`, from the
    /// metric substrate): one row per run of its own — its
    /// coverage, test and analysis captures with their verbatim `*-detail`
    /// payloads — oldest first: stored in this order, the highest `seq` is
    /// the latest. `kind` optionally filters.
    pub async fn observations(
        &self,
        window: &Window,
        kind: Option<&str>,
    ) -> Vec<oxplow_db::Observation> {
        // Every run kind is the window's own capture.
        let mut caps = self.run_captures(&window.members).await;
        // Oldest first: the order they ran in.
        caps.sort_by(|a, b| a.captured_at.cmp(&b.captured_at).then(a.id.cmp(&b.id)));
        let mut out = Vec::new();
        for c in caps {
            let Some(envelope) = c
                .detail_json
                .as_deref()
                .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            else {
                continue;
            };
            let obs_kind = match envelope["kind"].as_str() {
                Some("coverage-detail") => "diff-coverage",
                Some("test-detail") => "test-run",
                Some("analysis-detail") => "static-analysis",
                _ => continue,
            };
            if kind.is_some_and(|k| k != obs_kind) {
                continue;
            }
            let payload = envelope
                .get("payload")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            // Headline numeric + payload per the panel's per-kind convention:
            // coverage → derive THIS window's diff from the run's ABSOLUTE
            // detail (skip when no overlap/baseline); static-analysis →
            // error+warning count; test-run → none (panel reads the payload;
            // report-less runs — no `total` — stay off the panel, as before).
            let (payload_json, metric_value) = match obs_kind {
                "diff-coverage" => {
                    let derived = self
                        .diff_coverage(window, c.snapshot_id, c.id, &payload)
                        .await
                        .ok()
                        .flatten();
                    match derived {
                        Some((pct, diff_payload)) => (Some(diff_payload.to_string()), Some(pct)),
                        None => continue,
                    }
                }
                "static-analysis" => {
                    let mv = payload["errorCount"].as_f64().unwrap_or(0.0)
                        + payload["warningCount"].as_f64().unwrap_or(0.0);
                    (serde_json::to_string(&payload).ok(), Some(mv))
                }
                _ => {
                    if payload.get("total").is_none() {
                        continue;
                    }
                    (serde_json::to_string(&payload).ok(), None)
                }
            };
            out.push(oxplow_db::Observation {
                kind: obs_kind.to_string(),
                provenance: c.provenance.clone(),
                source: c.source.clone(),
                metric_value,
                payload_json,
                local_snapshot_id: c.snapshot_id,
                created_at: c.captured_at,
            });
        }
        out
    }

    /// Roll every metric up over `window` (`v_request_metric_delta`) — the
    /// request panel's read. Reads the spec catalog and, per
    /// family, aggregates the window's own facts (T-D; see metrics.md):
    /// - **per-file gauges** (`File`): Σ over the window's files of
    ///   `(current − baseline)` fact value — the slice this work actually
    ///   moved, even on a branch shared with other work. With no files it
    ///   falls back to the repo-wide before→after.
    /// - **run + operational** (`Run`/`Window`): before→after (or `sum` flow) over
    ///   the facts of the window's OWN captures (its turns', `Members::Turns`),
    ///   so overlapping windows stay disjoint.
    /// - **coverage** (`Coverage`): a diff derived from each run's detail
    ///   payload (line-sets aren't facts — a documented special case).
    ///
    /// Returns only metrics the window moved/touched, grouped code-health →
    /// coverage → tests → operational, then by title.
    pub async fn metric_deltas(&self, window: &Window) -> Vec<oxplow_db::MetricDelta> {
        // Every metric is a spec now (built-in ∪ producer ∪ config); each read
        // aggregates the spec's source measure's facts (T-D).
        let Ok(specs) = self.facts.list_specs().await else {
            return vec![];
        };
        // The window's OWN captures — the attribution spine for the run +
        // operational families. File gauges are snapshot scans (unstamped),
        // so they read by its files × time below. Full rows (not just ids):
        // an EMPTY capture (a clean analysis run) is a zero record the
        // stamped read fills in.
        let groups = self
            .facts
            .capture_groups(window.members.clone())
            .await
            .unwrap_or_default();

        use crate::attribution::{classify_window_attribution, AttributionFamily};
        // Per-call memo: several File-family specs share one `source_measure`
        // (e.g. the count-over-threshold specs over `oxplow.complexity`), so
        // each capture list and capture pair is read once per call.
        let mut fact_cache = FileDeltaCache::default();
        let mut out: Vec<oxplow_db::MetricDelta> = Vec::new();
        for spec in &specs {
            // Entity metrics measure the project's data, not a
            // window's work; they have no window-scoped delta.
            if spec.entity_json.is_some() {
                continue;
            }
            // One classifier (in `attribution.rs`, beside the write-side
            // `AttributionKind` each family maps to) decides the family; this match
            // is the only place each family's read computation is named.
            // A spec whose source measure isn't known (not declared here, or
            // not yet synced) has nothing to read: computing it anyway would
            // read every capture of the window as its own.
            if let Some(source) = spec.source_measure.as_deref() {
                if !matches!(self.facts.get_measure(source).await, Ok(Some(_))) {
                    continue;
                }
            }
            let inputs = self.delta_inputs(spec, window, &groups).await;
            let memo_key = (window.key.clone(), spec.key.clone());
            if let Some(inputs) = &inputs {
                let memo = self.delta_memo.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((from, row)) = memo.get(&memo_key) {
                    if *from == inputs.key {
                        out.extend(row.clone());
                        continue;
                    }
                }
            }
            #[cfg(test)]
            self.computed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(spec.key.clone());
            let row = match classify_window_attribution(spec) {
                AttributionFamily::File => {
                    self.file_delta_from_facts(spec, window, &mut fact_cache)
                        .await
                }
                // Coverage stays window-relative, on the capture's detail
                // payload (line-sets aren't in facts yet): the diff is derived
                // from it (T-D scope guard).
                AttributionFamily::Coverage => self.coverage_delta_for_spec(spec, window).await,
                // Run + operational read identically now: before→after / `sum` over
                // the facts of the window's own captures (the spine).
                AttributionFamily::Run | AttributionFamily::Window => {
                    let producers = match &inputs {
                        Some(i) => i.producers.clone(),
                        // A spec with no named source: all the window's.
                        None => groups.iter().map(|g| g.producer.clone()).collect(),
                    };
                    self.stamped_delta(spec, window, &producers, &groups).await
                }
            };
            if let Some(inputs) = inputs {
                self.delta_memo
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(memo_key, (inputs.key, row.clone()));
            }
            if let Some(row) = row {
                out.push(row);
            }
        }
        out.sort_by(|a, b| {
            metric_group_order(a)
                .cmp(&metric_group_order(b))
                .then_with(|| a.title.cmp(&b.title))
        });
        out
    }

    /// What `spec`'s delta for `window` is computed from: the spec itself,
    /// the window's span and start/end snapshots, its stream and files, the
    /// own captures it reads, and the capture token of the producers of the
    /// spec's source measure. The own captures it reads are those of the
    /// producers of its source measure (the run and window families read
    /// their facts; the file family matches the window's members on those
    /// producers' captures) — except the coverage family, which reads every
    /// one of the window's test-run captures' detail. An agent's token
    /// report, stamped to the running turn every few seconds, is neither, so
    /// it recomputes none of them. `None` when that can't be named (a formula
    /// spec with no source measure): then it's always computed.
    async fn delta_inputs(
        &self,
        spec: &oxplow_db::MetricSpec,
        window: &Window,
        groups: &[oxplow_db::CaptureGroup],
    ) -> Option<DeltaInputs> {
        let measure = self
            .facts
            .get_measure(spec.source_measure.as_deref()?)
            .await
            .ok()??;
        let producers = self.facts.producers_for_measure(measure.id).await.ok()?;
        let token = self
            .facts
            .capture_token_for_producers(producers.clone())
            .await
            .ok()?;
        let reads_all_runs = matches!(
            crate::attribution::classify_window_attribution(spec),
            crate::attribution::AttributionFamily::Coverage
        );
        // The window's captures this spec reads, as how many there are and
        // the newest id per producer and trigger: a capture it does not read
        // changes neither, and the window's rows are not read to tell.
        let mut read: Vec<_> = groups
            .iter()
            .filter(|g| {
                if reads_all_runs {
                    g.trigger.as_deref() == Some(RUN_TRIGGER)
                } else {
                    producers.contains(&g.producer)
                }
            })
            .map(|g| (g.producer.clone(), g.trigger.clone(), g.count, g.max_id))
            .collect();
        read.sort();
        Some(DeltaInputs {
            key: format!(
                "{spec:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{read:?}|{token:?}",
                window.started_at,
                window.ended_at,
                window.start_snapshot_id,
                window.end_snapshot_id,
                window.stream,
                window.files,
            ),
            producers,
        })
    }

    /// Captures and facts read to compute deltas since the last reset.
    #[cfg(test)]
    pub(crate) fn reads(&self) -> (usize, usize) {
        use std::sync::atomic::Ordering::Relaxed;
        (self.reads.0.load(Relaxed), self.reads.1.load(Relaxed))
    }

    #[cfg(test)]
    pub(crate) fn reset_reads(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        self.reads.0.store(0, Relaxed);
        self.reads.1.store(0, Relaxed);
    }

    /// Forget every memoized and folded delta: the next read computes
    /// from scratch.
    #[cfg(test)]
    pub(crate) fn forget_deltas(&self) {
        self.delta_memo
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.sum_folds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// The specs whose deltas were computed, in order.
    #[cfg(test)]
    pub(crate) fn computed_deltas(&self) -> Vec<String> {
        self.computed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Per-file attribution for a code gauge, over facts: Σ over the window's
    /// files of the file's `(current − baseline)` value, treating a file
    /// absent from a capture as 0 (sparse emission — how a drop-to-zero is
    /// detected). Facts are scoped to the window's `stream` (gauge captures are
    /// per-worktree scans — another stream's values must not pollute the delta,). Baseline capture = the latest before the window started; current
    /// = the latest at/before the window end (the newest when open; a capture
    /// one of its turns made — a gauge landing just after the end — also
    /// counts). A finished window with no capture in its span
    /// yields `None` — never a post-close capture's repo changes. `None` when
    /// the measure is unknown or nothing moved.
    async fn file_delta_from_facts(
        &self,
        spec: &oxplow_db::MetricSpec,
        window: &Window,
        cache: &mut FileDeltaCache,
    ) -> Option<oxplow_db::MetricDelta> {
        let (claimed, stream) = (&window.files, window.stream);
        let measure_key = spec.source_measure.as_deref()?;
        let measure = self.facts.get_measure(measure_key).await.ok().flatten()?;
        let filter = spec_fact_filter(spec).ok()?;
        // The spec's aggregation decides what one kept fact contributes: a
        // `count` spec counts offenders (each fact = 1) — summing their raw
        // values would report Σ complexity where the Metrics page counts
        // functions, and feed a value-sum into count-calibrated thresholds.
        // Everything else keeps the Σ-of-values read (correct for the per-file
        // `sum` gauges; the min/avg-style aggregations have no meaningful
        // per-file Σ and don't reach the File family today).
        let agg = crate::metric_engine::Aggregation::parse(&spec.aggregation)?;
        let contribution = |f: &oxplow_db::FactRow| -> f64 {
            match agg {
                crate::metric_engine::Aggregation::Count => 1.0,
                _ => f.value,
            }
        };
        // The baseline and current captures come from capture metadata —
        // the captures of the producers that emit this spec's slice, in the
        // window's stream (EMPTY zero-hit scans included: "scanned, found
        // nothing" is a real baseline or current, or a drop-to-zero is
        // invisible). Only those two captures' facts are then loaded: the
        // measure's whole history was the cost (millions of facts per read).
        let producers = self.producers_of_slice(measure.id, &filter).await;
        if producers.is_empty() {
            return None;
        }
        // A scan that names its snapshot is placed by it: the baseline is
        // the latest at or before the window's start take, the current the
        // latest at or before its end take (whose scan lands after its last
        // turn ended). One that names none is placed by its time. Read as two
        // capture ids, never the producers' whole capture history.
        let key: Vec<String> = producers.iter().cloned().collect();
        let (baseline, current) = match cache.captures.get(&key) {
            Some(pair) => *pair,
            None => {
                let pair = self
                    .facts
                    .window_captures(
                        key.clone(),
                        oxplow_db::CaptureWindow {
                            stream,
                            started_at: window.started_at,
                            start_snapshot_id: window.start_snapshot_id,
                            ended_at: window.ended_at,
                            end_snapshot_id: window.end_snapshot_id,
                            members: window.members.clone(),
                        },
                    )
                    .await
                    .ok()?;
                cache.captures.insert(key, pair);
                pair
            }
        };
        // A finished window with no capture in (or made by its turns) its
        // span has nothing attributable — never fabricate a drop-to-zero
        // against an earlier baseline, and never read a later capture.
        let (current_id, current_at) = current?;
        let baseline_cap = baseline.map(|c| c.0);
        let current_cap = Some(current_id);
        let wanted: Vec<i64> = baseline_cap.into_iter().chain([current_id]).collect();
        let facts = match cache.facts.get(&(measure.id, wanted.clone())) {
            Some(f) => f.clone(),
            None => {
                let loaded = std::sync::Arc::new(
                    self.facts
                        .facts_for_captures(measure.id, wanted.clone())
                        .await
                        .ok()?,
                );
                cache.facts.insert((measure.id, wanted), loaded.clone());
                loaded
            }
        };
        // Index the two captures' kept facts once: per capture, and per
        // (capture, path).
        let mut by_capture: std::collections::HashMap<i64, f64> = Default::default();
        let mut by_path: std::collections::HashMap<(i64, &str), f64> = Default::default();
        let mut kept = 0i64;
        let mut path_grained = false;
        for f in facts
            .iter()
            .filter(|f| filter.matches(f))
            .filter(|f| stream.is_none_or(|s| f.stream_id == s))
        {
            kept += 1;
            *by_capture.entry(f.capture_id).or_default() += contribution(f);
            if let Some(path) = f.path.as_deref() {
                path_grained = true;
                *by_path.entry((f.capture_id, path)).or_default() += contribution(f);
            }
        }
        // A claimed file's value in a capture: its kept facts there, combined
        // per the spec's aggregation (count ⇒ each fact is 1), else 0.
        let file_value = |cap: Option<i64>, path: &str| -> f64 {
            cap.and_then(|c| by_path.get(&(c, path)).copied())
                .unwrap_or(0.0)
        };
        // Repo total AS OF a capture. For a `complete` measure a capture
        // restates the whole population, so it's the capture's own kept facts.
        // For a **per-path** measure a capture is a DELTA, and the repo total
        // as of it is the folded tree state there — the metric engine's
        // series point for that capture (cube-backed, so it doesn't replay the
        // history).
        let per_path = measure.capture_scope == "per-path";
        let tree_totals: std::collections::HashMap<i64, f64> = if per_path {
            // Only the span from the baseline to the current capture is
            // read: a point's value is its capture's folded state, so the
            // history before it changes nothing.
            let span = crate::metric_engine::TimeWindow {
                from: Some(baseline.map_or(current_at, |c| c.1)),
                to: Some(current_at),
            };
            self.metric_engine
                .series_in_stream(measure_key, agg, &filter, None, stream, Some(span))
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|p| p.capture_id == current_id || Some(p.capture_id) == baseline_cap)
                .map(|p| (p.capture_id, p.value))
                .collect()
        } else {
            Default::default()
        };
        let repo_total = |cap: Option<i64>| -> f64 {
            match cap {
                Some(c) if per_path => tree_totals.get(&c).copied().unwrap_or(0.0),
                Some(c) => by_capture.get(&c).copied().unwrap_or(0.0),
                None => 0.0,
            }
        };
        let crossing = threshold_state(
            &spec.direction,
            repo_total(current_cap),
            spec.warn_at,
            spec.fail_at,
        )
        .map(str::to_string);

        // Per-file attribution needs path-grained facts. A repo-scalar gauge
        // (facts with no path) sums 0/0 over the claimed paths and would
        // silently drop the row — its movement is the repo-wide window.
        if claimed.is_empty() || !path_grained {
            // No files (an early request) or no per-file grain → the
            // repo-wide before→after, so the movement still surfaces.
            let baseline = repo_total(baseline_cap);
            let current = repo_total(current_cap);
            if baseline == 0.0 && current == 0.0 {
                return None;
            }
            let changed = (current - baseline).abs() > f64::EPSILON;
            return Some(delta_row_spec(
                spec,
                DeltaCalc {
                    agg: "level",
                    baseline: Some(baseline),
                    current,
                    delta: changed.then_some(current - baseline),
                    changed,
                    attributed_files: None,
                    sample_count: kept,
                    latest_capture_id: current_cap,
                    crossing,
                },
            ));
        }

        let mut baseline = 0.0;
        let mut current = 0.0;
        let mut attributed = 0i64;
        for p in claimed {
            let b = file_value(baseline_cap, p);
            let c = file_value(current_cap, p);
            if b != 0.0 || c != 0.0 {
                attributed += 1;
            }
            baseline += b;
            current += c;
        }
        // The window's files never carried this metric → nothing to show.
        if baseline == 0.0 && current == 0.0 {
            return None;
        }
        let changed = (current - baseline).abs() > f64::EPSILON;
        Some(delta_row_spec(
            spec,
            DeltaCalc {
                agg: "files",
                baseline: Some(baseline),
                current,
                delta: changed.then_some(current - baseline),
                changed,
                attributed_files: Some(attributed),
                sample_count: kept,
                latest_capture_id: current_cap,
                crossing,
            },
        ))
    }

    /// The producers with ANY fact of `measure_id` inside the filter's value
    /// bounds (and its slice-key predicates): a slice's lowest-id fact says
    /// nothing of its other facts' values, so a threshold is asked of every
    /// fact. `None` when the filter has no value bound, or also reads a
    /// column outside the slice key. Kept per newest capture of the measure,
    /// so a producer's later facts are one query and nothing between.
    async fn producers_with_fact_in_bounds(
        &self,
        measure_id: i64,
        filter: &crate::metric_engine::FactFilter,
    ) -> Option<std::collections::BTreeSet<String>> {
        if filter.min_value.is_none() && filter.max_value.is_none() {
            return None;
        }
        let db = self.facts.database();
        if !filter.slice_key_only_besides_value(&db) {
            return None;
        }
        let key = (
            measure_id,
            format!(
                "{:?}|{:?}|{:?}|{:?}",
                filter.min_value, filter.max_value, filter.severity, filter.dim_eq
            ),
        );
        let (min, max) = (filter.min_value, filter.max_value);
        let newest: i64 = db
            .read(move |conn| {
                conn.query_row(
                    "SELECT COALESCE(MAX(capture_id), 0) FROM fact WHERE measure_id = ?1",
                    [measure_id],
                    |r| r.get(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .ok()?;
        if let Some((at, producers)) = self
            .slice_producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            if *at == newest {
                return Some(producers.clone());
            }
        }
        let keys = db
            .read(move |conn| {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT DISTINCT c.producer, f.rule, f.severity,
                                (SELECT json FROM fact_dims WHERE id = f.dims_id)
                           FROM fact f JOIN metric_capture c ON c.id = f.capture_id
                          WHERE f.measure_id = ?1 AND f.capture_id <= ?4
                            AND (?2 IS NULL OR f.value >= ?2)
                            AND (?3 IS NULL OR f.value <= ?3)",
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = stmt
                    .query_map(rusqlite::params![measure_id, min, max, newest], |r| {
                        Ok(oxplow_db::FactSliceKey {
                            producer: r.get(0)?,
                            rule: r.get(1)?,
                            severity: r.get(2)?,
                            dims_json: r.get(3)?,
                        })
                    })
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .ok()?;
        let producers: std::collections::BTreeSet<String> = keys
            .iter()
            .filter(|k| filter.matches_slice(k))
            .map(|k| k.producer.clone())
            .collect();
        self.slice_producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (newest, producers.clone()));
        Some(producers)
    }

    /// Which producers emit the slice of `measure` that `filter` keeps,
    /// answered as cheaply as the filter allows. All three branches agree;
    /// they differ only in how much of the measure's history they touch, and
    /// on a 900k-fact measure that gap was 38% of backend CPU.
    async fn producers_of_slice(
        &self,
        measure_id: i64,
        filter: &crate::metric_engine::FactFilter,
    ) -> std::collections::BTreeSet<String> {
        if filter.is_unconstrained() {
            // Nothing is filtered out, so "producers of the matching
            // slices" IS "producers of the measure" — memoized, no
            // scan at all.
            self.facts
                .producers_for_measure(measure_id)
                .await
                .unwrap_or_default()
                .into_iter()
                .collect()
        } else if filter.slice_key_only(&self.facts.database()) {
            // The predicate reads only (rule, severity, dims_json), and
            // every fact of a slice agrees on those — so the slice key
            // decides it and no representative row is needed. Same
            // scan, ~half the cost: 4 columns through the sorter, no
            // join-back.
            self.facts
                .distinct_slice_keys(measure_id)
                .await
                .unwrap_or_default()
                .iter()
                .filter(|k| filter.matches_slice(k))
                .map(|k| k.producer.clone())
                .collect()
        } else if let Some(producers) = self.producers_with_fact_in_bounds(measure_id, filter).await
        {
            producers
        } else {
            // The predicate reads a column outside the slice key
            // (a `package`/`branch`/`subject`/`model` dim),
            // so it needs a real fact: one representative — the lowest-id
            // member — per slice.
            self.facts
                .representative_facts_by_slice(measure_id)
                .await
                .unwrap_or_default()
                .iter()
                .filter(|f| filter.matches(f))
                .map(|f| f.producer.clone())
                .collect()
        }
    }

    /// Before→after (or `sum` flow) for a run/operational metric over the facts of
    /// the window's OWN captures (its turns', `metric_capture.turn_id`, stamped
    /// at ingest). One series point per capture (within-capture aggregation is the
    /// spec's); `sum`-aggregation specs (token/turn/nudge flows) are summed across
    /// captures, everything else is first→last. A count/sum spec's EMPTY
    /// capture (a clean analysis run) reads as an explicit 0 point, so
    /// "3 errors → 0" shows in the panel. `None` when the window has no
    /// captures carrying (or zero-recording) this metric's facts.
    async fn stamped_delta(
        &self,
        spec: &oxplow_db::MetricSpec,
        window: &Window,
        producers: &[String],
        groups: &[oxplow_db::CaptureGroup],
    ) -> Option<oxplow_db::MetricDelta> {
        // What the window holds of the producers this spec reads.
        let held: Vec<&oxplow_db::CaptureGroup> = groups
            .iter()
            .filter(|g| producers.contains(&g.producer))
            .collect();
        let count: i64 = held.iter().map(|g| g.count).sum();
        if count == 0 {
            return None;
        }
        let max_id = held.iter().map(|g| g.max_id).max().unwrap_or(0);
        if spec.aggregation == "sum" {
            return self
                .folded_sum_delta(spec, window, producers, count, max_id)
                .await;
        }
        let own = self.captures_read(&window.members, producers, 0).await?;
        let (series, samples) = self.stamped_series(spec, &own).await?;
        let (first, last) = (series.first()?, series.last()?);
        let latest = Some(last.capture_id);
        let baseline = first.value;
        let current = last.value;
        let changed = (current - baseline).abs() > f64::EPSILON;
        let crossing = threshold_state(&spec.direction, current, spec.warn_at, spec.fail_at)
            .map(str::to_string);
        Some(delta_row_spec(
            spec,
            DeltaCalc {
                agg: "level",
                baseline: Some(baseline),
                current,
                delta: changed.then_some(current - baseline),
                changed,
                attributed_files: None,
                sample_count: samples,
                latest_capture_id: latest,
                crossing,
            },
        ))
    }

    /// The window's captures of `producers` after `after_id`, counted for
    /// the tests' read tally.
    async fn captures_read(
        &self,
        members: &oxplow_db::Members,
        producers: &[String],
        after_id: i64,
    ) -> Option<Vec<oxplow_db::MetricCapture>> {
        let caps = self
            .facts
            .captures_after(members.clone(), producers.to_vec(), after_id)
            .await
            .ok()?;
        #[cfg(test)]
        self.reads
            .0
            .fetch_add(caps.len(), std::sync::atomic::Ordering::Relaxed);
        Some(caps)
    }

    /// A `sum` spec's delta over a window's reports: the running total
    /// folded so far plus the reports since. Its history is untouched when
    /// the reports it covered are all still there (the count before the
    /// newest id is what it was), so only the new ones are read; otherwise
    /// (the first read, a pruned capture, a changed spec or window) it is
    /// read whole. A token report lands every ~30 s per live agent, so a
    /// request running for days holds thousands, and each used to be read again
    /// by every one that followed.
    async fn folded_sum_delta(
        &self,
        spec: &oxplow_db::MetricSpec,
        window: &Window,
        producers: &[String],
        count: i64,
        max_id: i64,
    ) -> Option<oxplow_db::MetricDelta> {
        let members = &window.members;
        let base = format!("{spec:?}|{:?}|{:?}", window.started_at, window.ended_at);
        let fold_key = (window.key.clone(), spec.key.clone());
        let prior = self
            .sum_folds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&fold_key)
            .filter(|f| f.base == base && f.count <= count && f.max_id <= max_id)
            .cloned();
        let (mut fold, caps) = match prior {
            Some(prior) => {
                let new = self.captures_read(members, producers, prior.max_id).await?;
                if count - new.len() as i64 == prior.count {
                    (prior, new)
                } else {
                    // A covered capture is gone: start over.
                    let all = self.captures_read(members, producers, 0).await?;
                    (SumFold::empty(base), all)
                }
            }
            None => {
                let all = self.captures_read(members, producers, 0).await?;
                (SumFold::empty(base), all)
            }
        };
        if !caps.is_empty() {
            if let Some((series, samples)) = self.stamped_series(spec, &caps).await {
                fold.total += series.iter().map(|p| p.value).sum::<f64>();
                fold.samples += samples;
                if let Some(last) = series.last() {
                    let at = (last.captured_at, last.capture_id);
                    if fold.latest.is_none_or(|l| l < at) {
                        fold.latest = Some(at);
                    }
                }
            }
        }
        fold.count = count;
        fold.max_id = max_id;
        self.sum_folds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(fold_key, fold.clone());
        if fold.total == 0.0 {
            return None;
        }
        let crossing = threshold_state(&spec.direction, fold.total, spec.warn_at, spec.fail_at)
            .map(str::to_string);
        Some(delta_row_spec(
            spec,
            DeltaCalc {
                agg: "sum",
                baseline: None,
                current: fold.total,
                delta: Some(fold.total),
                changed: true,
                attributed_files: None,
                sample_count: fold.samples,
                latest_capture_id: fold.latest.map(|(_, id)| id),
                crossing,
            },
        ))
    }

    /// One point per capture of `own_caps` for this spec's measure
    /// (a window's EMPTY capture of a count/sum spec's producer is an
    /// explicit zero), oldest first, with how many facts of the measure the
    /// captures held. `None` when the measure, aggregation or filter can't
    /// be read.
    async fn stamped_series(
        &self,
        spec: &oxplow_db::MetricSpec,
        own_caps: &[oxplow_db::MetricCapture],
    ) -> Option<(Vec<crate::metric_engine::SeriesPoint>, i64)> {
        if own_caps.is_empty() {
            return None;
        }
        let measure_key = spec.source_measure.as_deref()?;
        let measure = self.facts.get_measure(measure_key).await.ok().flatten()?;
        let agg = crate::metric_engine::Aggregation::parse(&spec.aggregation)?;
        let filter = spec_fact_filter(spec).ok()?;
        let cap_ids: Vec<i64> = own_caps.iter().map(|c| c.id).collect();
        let facts = self
            .facts
            .facts_for_captures(measure.id, cap_ids)
            .await
            .ok()?;
        #[cfg(test)]
        self.reads
            .1
            .fetch_add(facts.len(), std::sync::atomic::Ordering::Relaxed);
        let mut series = crate::metric_engine::aggregate_series(&facts, agg, &filter, None);
        if matches!(
            agg,
            crate::metric_engine::Aggregation::Count | crate::metric_engine::Aggregation::Sum
        ) {
            // Which producers emit this metric's slice — from the window's own
            // kept facts, else the measure's global facts (a window whose only
            // run was clean). A window's capture from those producers that
            // aggregated to no point is an explicit zero.
            let mut producers: std::collections::BTreeSet<String> = facts
                .iter()
                .filter(|f| filter.matches(f))
                .map(|f| f.producer.clone())
                .collect();
            if producers.is_empty() {
                // Which producers emit this metric's slice, answered as cheaply
                // as the filter allows. All three branches agree; they differ
                // only in how much of the measure's history they have to touch,
                // and on a 900k-fact measure that gap was 38% of backend CPU.
                producers = self.producers_of_slice(measure.id, &filter).await;
            }
            let have: std::collections::HashSet<i64> =
                series.iter().map(|p| p.capture_id).collect();
            for c in own_caps {
                if producers.contains(&c.producer) && !have.contains(&c.id) {
                    series.push(crate::metric_engine::SeriesPoint {
                        capture_id: c.id,
                        captured_at: c.captured_at,
                        value: 0.0,
                        numerator: None,
                        denominator: None,
                        group: None,
                        branch: c.branch.clone(),
                        provenance: Some(c.provenance.clone()),
                        vcs_rev: c.closest_vcs_rev.clone(),
                        source: Some(c.source.clone()),
                    });
                }
            }
            series.sort_by(|a, b| {
                a.captured_at
                    .cmp(&b.captured_at)
                    .then(a.capture_id.cmp(&b.capture_id))
            });
        }
        Some((series, facts.len() as i64))
    }

    /// The window's run captures (tests, coverage, analysis), oldest first —
    /// not the thousands of other reports a running request holds.
    async fn run_captures(&self, members: &oxplow_db::Members) -> Vec<oxplow_db::MetricCapture> {
        let caps = self
            .facts
            .captures_by_trigger(members.clone(), RUN_TRIGGER)
            .await
            .unwrap_or_default();
        #[cfg(test)]
        self.reads
            .0
            .fetch_add(caps.len(), std::sync::atomic::Ordering::Relaxed);
        caps
    }

    /// Coverage delta (the `Coverage` family): coverage is
    /// **observe-always** (absolute) AND **window-relative** (diff vs the
    /// window's start snapshot), so neither the time span nor a stored value
    /// is right. For each coverage run CAPTURE of the window's (its turns' —
    /// the capture is the run, T-E1), derive its diff-coverage from the
    /// capture's ABSOLUTE per-file line-sets (`detail_json`) against the
    /// snapshot it measured, then before→after over the derived sequence.
    async fn coverage_delta_for_spec(
        &self,
        spec: &oxplow_db::MetricSpec,
        window: &Window,
    ) -> Option<oxplow_db::MetricDelta> {
        let mut caps = self.run_captures(&window.members).await;
        caps.sort_by(|a, b| a.captured_at.cmp(&b.captured_at).then(a.id.cmp(&b.id)));
        let mut derived: Vec<f64> = Vec::new();
        let mut latest_cap = None;
        for c in &caps {
            let payload = c
                .detail_json
                .as_deref()
                .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
                .filter(|env| env["kind"].as_str() == Some("coverage-detail"))
                .and_then(|env| env.get("payload").cloned());
            if let Some(abs) = payload {
                if let Ok(Some((pct, _))) =
                    self.diff_coverage(window, c.snapshot_id, c.id, &abs).await
                {
                    derived.push(pct);
                    latest_cap = Some(c.id);
                }
            }
        }
        let (first, last) = (derived.first()?, derived.last()?);
        let (baseline, current) = (*first, *last);
        let changed = (current - baseline).abs() > f64::EPSILON;
        let crossing = threshold_state(&spec.direction, current, spec.warn_at, spec.fail_at)
            .map(str::to_string);
        Some(delta_row_spec(
            spec,
            DeltaCalc {
                agg: "level",
                baseline: Some(baseline),
                current,
                delta: changed.then_some(current - baseline),
                changed,
                attributed_files: None,
                sample_count: derived.len() as i64,
                latest_capture_id: latest_cap,
                crossing,
            },
        ))
    }

    /// The measured side's changed line numbers (1-based) for `path` between
    /// `start` and `measured`. Empty when the run's tree doesn't have it, it
    /// is unchanged, or a side is too big to have kept its bytes; a path new
    /// since the start is all changed. `None` when a side's bytes should be
    /// there and aren't (collected): no honest diff exists.
    fn changed_lines_between(
        &self,
        path: &str,
        start: &oxplow_db::SnapshotTree,
        measured: &oxplow_db::SnapshotTree,
    ) -> Option<BTreeSet<u32>> {
        let Some(now) = measured.get(path) else {
            return Some(BTreeSet::new());
        };
        let before = start.get(path);
        if before.is_some_and(|b| b.identity() == now.identity()) {
            return Some(BTreeSet::new());
        }
        // A path new since the start that holds the bytes a deleted path
        // held is that path renamed: nothing in it changed.
        if before.is_none() && renamed_from(now, start, measured) {
            return Some(BTreeSet::new());
        }
        // `Some(None)`: no bytes kept by design (oversize); `None`: gone.
        let text = |entry: &oxplow_db::TreeEntry| -> Option<Option<String>> {
            match entry.content_ref() {
                None => Some(None),
                Some(r) => self
                    .content
                    .read_ref(&r)
                    .ok()
                    .map(|bytes| Some(String::from_utf8_lossy(&bytes).into_owned())),
            }
        };
        let Some(new) = text(now)? else {
            return Some(BTreeSet::new());
        };
        let old = match before {
            Some(b) => match text(b)? {
                Some(old) => old,
                None => return Some(BTreeSet::new()),
            },
            None => String::new(),
        };
        if old == new {
            return Some(BTreeSet::new());
        }
        Some(diff_new_side_lines(&old, &new))
    }
}

/// Per (measure, value-bounded filter): the newest capture and its producers.
type SliceProducers =
    std::collections::HashMap<(i64, String), (i64, std::collections::BTreeSet<String>)>;

/// A report's text: UTF-8 (a BOM dropped), or UTF-16 by its BOM (what
/// PowerShell's redirection writes). `None` for any other bytes.
fn decode_report(bytes: &[u8]) -> Option<String> {
    let utf16 = |rest: &[u8], le: bool| {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| {
                if le {
                    u16::from_le_bytes(*p)
                } else {
                    u16::from_be_bytes(*p)
                }
            })
            .collect();
        rest.len()
            .is_multiple_of(2)
            .then(|| String::from_utf16(&units).ok())
            .flatten()
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, true),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, false),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8(rest.to_vec()).ok(),
        _ => String::from_utf8(bytes.to_vec()).ok(),
    }
}

/// Whether `now`, a path new since `start`, holds the bytes of a path
/// `measured` no longer has: a rename with no edit. Found by content hash,
/// so a rename that also edits (or a git-backed entry not yet hashed) counts
/// as a new file.
fn renamed_from(
    now: &oxplow_db::TreeEntry,
    start: &oxplow_db::SnapshotTree,
    measured: &oxplow_db::SnapshotTree,
) -> bool {
    let Some(hash) = now.content_hash.as_deref().filter(|_| now.size_bytes > 0) else {
        return false;
    };
    start.iter().any(|(old, entry)| {
        entry.content_hash.as_deref() == Some(hash) && !measured.contains_key(old)
    })
}

/// Does `run` (a test run's sub-command) invoke the project's configured
/// `command` or `fastCommand`?
fn names_configured_runner(cfg: &oxplow_config::TestingConfig, run: &str) -> bool {
    let run = run.to_ascii_lowercase();
    [cfg.command.as_deref(), cfg.fast_command.as_deref()]
        .into_iter()
        .flatten()
        .map(|c| c.trim().to_ascii_lowercase())
        .any(|c| !c.is_empty() && run.contains(&c))
}

/// A missing report notice for a project that has configured collection.
fn report_nudge_message(
    cfg: &oxplow_config::TestingConfig,
    has_report_collectors: bool,
) -> Option<String> {
    let runner = [cfg.fast_command.as_deref(), cfg.command.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|command| !command.is_empty());
    if let Some(runner) = runner {
        Some(format!(
            "Oxplow received no report from this test run. The project's report command is `{runner}`."
        ))
    } else {
        has_report_collectors.then(|| {
            "Oxplow received none of the reports this project's test collectors read.".to_owned()
        })
    }
}

fn unread_reports_message(unread: &[String]) -> String {
    format!(
        "Oxplow could not read this test run's reports. {}",
        unread.join("; ")
    )
}

/// Delta group ordering: code-health gauges first, then coverage, tests,
/// static-analysis, operational. Drives the grouped rendering on a page.
fn metric_group_order(d: &oxplow_db::MetricDelta) -> u8 {
    match d.category.as_deref() {
        Some("coverage") => 1,
        Some("testing") => 2,
        Some("static-quality") => 3,
        Some("operational") => 4,
        _ => 0,
    }
}

/// The computed half of an [`oxplow_db::MetricDelta`] — the per-family
/// numbers, joined with the spec's metadata by [`delta_row_spec`].
struct DeltaCalc {
    agg: &'static str,
    baseline: Option<f64>,
    current: f64,
    delta: Option<f64>,
    changed: bool,
    attributed_files: Option<i64>,
    sample_count: i64,
    latest_capture_id: Option<i64>,
    crossing: Option<String>,
}

/// Build a metric-delta row from a metric SPEC + the computed `DeltaCalc`.
/// `kind` ← the spec's `display_kind`.
fn delta_row_spec(spec: &oxplow_db::MetricSpec, c: DeltaCalc) -> oxplow_db::MetricDelta {
    oxplow_db::MetricDelta {
        key: spec.key.clone(),
        title: spec.title.clone(),
        unit: spec.unit.clone(),
        direction: spec.direction.clone(),
        kind: spec.display_kind.clone(),
        category: spec.category.clone(),
        language: spec.language.clone(),
        agg: c.agg.to_string(),
        baseline: c.baseline,
        current: c.current,
        delta: c.delta,
        changed: c.changed,
        attributed_files: c.attributed_files,
        sample_count: c.sample_count,
        target: spec.target,
        warn_at: spec.warn_at,
        fail_at: spec.fail_at,
        crossing: c.crossing,
        latest_capture_id: c.latest_capture_id,
    }
}

/// A spec's `filter_json` as a [`FactFilter`](crate::metric_engine::FactFilter)
/// (the empty filter when absent) — the delta-read counterpart of the engine's
/// private `spec_filter`. A malformed predicate is surfaced, never ignored.
/// What one `metric_deltas` call reads once and every File-family
/// spec sharing it reuses: a producer set's captures, and a measure's facts
/// in the captures a delta compares. Rebuilt every call — never stale.
#[derive(Default)]
struct FileDeltaCache {
    /// Per producer set: the window's baseline and current capture, as
    /// `(id, captured_at)`.
    captures: std::collections::HashMap<
        Vec<String>,
        (Option<oxplow_db::CaptureAt>, Option<oxplow_db::CaptureAt>),
    >,
    facts: std::collections::HashMap<(i64, Vec<i64>), std::sync::Arc<Vec<oxplow_db::FactRow>>>,
}

fn spec_fact_filter(
    spec: &oxplow_db::MetricSpec,
) -> Result<crate::metric_engine::FactFilter, DomainError> {
    match spec.filter_json.as_deref() {
        Some(j) => crate::metric_engine::FactFilter::from_json(j),
        None => Ok(crate::metric_engine::FactFilter::default()),
    }
}

/// How far back a report's mtime can be and still count as "fresh" for passive
/// ingestion, so collection works whatever the thread is doing
/// (observe-always). A report regenerated by the command that just ran is
/// seconds old; stale reports from prior runs/other stacks fall outside the
/// window and are skipped (router/anti-replay). 10 minutes is generous
/// for a slow suite that finishes writing well after its command started.
const REPORT_FRESH_WINDOW_MS: i64 = 10 * 60 * 1000;

/// Pause before the coverage leg's single retry — long enough for a
/// DB-contention blip to clear, short enough that the detached task still
/// finishes well within a test run's shadow.
const COVERAGE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// Build the ABSOLUTE coverage payload from a report: whole-report %
/// plus per-file instrumented/covered line-sets, stored verbatim so the
/// a request's diff can be derived with its analysis. Returns
/// `(abs_pct, covered, instrumented, payload)`; `None` when nothing is
/// instrumented.
fn coverage_abs_payload(
    report: &oxplow_coverage::CoverageReport,
) -> Option<(f64, usize, usize, serde_json::Value)> {
    let mut total_instr = 0usize;
    let mut total_cov = 0usize;
    let mut files_payload = Vec::new();
    for (path, fc) in &report.files {
        if fc.instrumented.is_empty() {
            continue;
        }
        let covered_instr: BTreeSet<u32> =
            fc.covered.intersection(&fc.instrumented).copied().collect();
        total_instr += fc.instrumented.len();
        total_cov += covered_instr.len();
        files_payload.push(json!({
            "path": path,
            "instrumented": fc.instrumented.iter().copied().collect::<Vec<u32>>(),
            "covered": covered_instr.iter().copied().collect::<Vec<u32>>(),
        }));
    }
    if total_instr == 0 {
        return None;
    }
    let abs_pct = (total_cov as f64 / total_instr as f64) * 100.0;
    Some((
        abs_pct,
        total_cov,
        total_instr,
        json!({ "absPct": abs_pct, "files": files_payload }),
    ))
}

/// How far past a run's event a report's mtime may be and still be its
/// report: filesystem timestamp granularity and clock skew.
const REPORT_FRESH_SLACK_MS: i64 = 60 * 1000;
/// How coarse a file's mtime may be against the clock: a report written
/// in the run's first second still counts as the run's.
const MTIME_GRANULARITY_MS: i64 = 1000;

/// Why a report collector's parser couldn't be made.
enum ParserProblem {
    /// Its script can't be read or its format isn't one oxplow reads.
    Broken(String),
}

/// How a report collector is being run: what ran it (`on` / `manual`), as
/// whom (an event source), and for which detected run.
/// A report collector and the extension that declares it.
#[derive(Debug, Clone)]
struct ReportCollector {
    owner: String,
    /// Its extension's namespace: its settings are stored under it.
    namespace: String,
    contribution: oxplow_domain::run::ContributionRef,
    /// Whether its extension is one of the project's own (in the
    /// checkout, not installed): it wins a collision over one that isn't.
    own: bool,
    /// Its extension's `configuration:`, which `report.setting` points into.
    configuration: Option<crate::extension::extensions::config_schema::ConfigurationFile>,
    /// Its extension's folder, project-relative (`.oxplow/extensions/oxplow-custom`).
    dir: String,
    spec: CollectorSpec,
}

impl ReportCollector {
    fn matches(&self, owner: &str, id: &str) -> bool {
        self.spec.id == id && (self.namespace == owner || self.owner == owner)
    }
}

struct ReportRun<'a> {
    trigger: &'static str,
    parent: &'a RunContext,
    cause: Option<&'a RunCause>,
}

/// What reading one report collector came to.
#[derive(Debug)]
enum ReportRead {
    /// Its report wasn't written by this run: nothing ran.
    NotFresh,
    /// Its report isn't there: nothing ran.
    Missing(String),
    /// Its failures disabled it until a person enables it: nothing ran.
    Disabled(String),
    /// It ran and parsed. `exec` names a program parser (a lower-trust
    /// source); `label` is the parser (`clippy`, or the collector's id).
    Parsed {
        output: CollectorOutput,
        exec: Option<String>,
        label: String,
    },
    /// It ran and failed: recorded, counted toward disabling it.
    Failed(String),
}

/// A detected run's report collectors' outputs, merged by kind, with the
/// program parsers among them (their output is tagged lower-trust).
#[derive(Debug, Default)]
struct RunReports {
    tests: Option<oxplow_coverage::TestReport>,
    coverage: Option<oxplow_coverage::CoverageReport>,
    analysis: Option<oxplow_coverage::AnalysisReport>,
    /// The bundled analyzers whose findings joined (`clippy`, `eslint`),
    /// or the collector's id for its own parser: the UI's "which analyzer
    /// ran" label.
    analyzers: Vec<String>,
    /// Program parsers by kind.
    exec_tests: Vec<String>,
    exec_coverage: Vec<String>,
    exec_analysis: Vec<String>,
    /// Coverage reports this run wrote that failed to parse, or whose
    /// collector didn't run (a lost coverage run is recorded, not
    /// only logged).
    coverage_errors: Vec<String>,
    /// Why each collector that should have read a report didn't count:
    /// disabled, awaiting approval, or its parse failed.
    unread: Vec<String>,
}

impl RunReports {
    fn add(&mut self, output: CollectorOutput, exec: Option<String>, label: String) {
        match output {
            CollectorOutput::Test(parsed) => {
                self.tests
                    .get_or_insert_with(Default::default)
                    .suites
                    .extend(parsed.suites);
                self.exec_tests.extend(exec);
            }
            CollectorOutput::Coverage(parsed) => {
                self.coverage
                    .get_or_insert_with(Default::default)
                    .merge(parsed);
                self.exec_coverage.extend(exec);
            }
            CollectorOutput::Analysis(parsed) => {
                self.analysis
                    .get_or_insert_with(Default::default)
                    .findings
                    .extend(parsed.findings);
                if !self.analyzers.contains(&label) {
                    self.analyzers.push(label);
                }
                self.exec_analysis.extend(exec);
            }
        }
    }

    /// The merged test tree, unless no case was in it.
    fn tests(&self) -> Option<(&oxplow_coverage::TestReport, String)> {
        let t = self.tests.as_ref()?;
        if t.suites.iter().all(|s| s.cases.is_empty()) {
            return None;
        }
        Some((t, trust("post-tool-bash", &self.exec_tests)))
    }

    fn coverage(&self) -> Option<(&oxplow_coverage::CoverageReport, String)> {
        Some((
            self.coverage.as_ref()?,
            trust("coverage-report", &self.exec_coverage),
        ))
    }

    fn analysis(&self) -> Option<(&oxplow_coverage::AnalysisReport, String)> {
        Some((
            self.analysis.as_ref()?,
            trust("analysis-report", &self.exec_analysis),
        ))
    }
}

/// A run's `source`: `observed` from oxplow's own parse, or flagged
/// `exec:<ids>` when a program parser contributed ([[]]).
fn trust(observed: &str, exec: &[String]) -> String {
    if exec.is_empty() {
        observed.to_string()
    } else {
        format!("exec:{}", exec.join(","))
    }
}

/// The report mtimes a run could have produced: after `from`, no later than
/// `to`. A report outside it belongs to an earlier run (or a later one).
#[derive(Debug, Clone, Copy)]
pub(crate) struct FreshWindow {
    from_ms: i64,
    to_ms: i64,
    /// The run's start is unknown, so the window reaches back further than
    /// the run: a version of a report a run already read is an earlier
    /// run's, not this one's.
    unstarted: bool,
}

impl FreshWindow {
    /// A run's reports: written after it `started` — less a
    /// second of mtime granularity — or, its start unknown, in the 10
    /// minutes before it `ended`; and by a minute after it ended.
    fn of_run(started: Option<oxplow_domain::Timestamp>, ended: oxplow_domain::Timestamp) -> Self {
        Self {
            from_ms: started.map_or(ended.unix_ms() - REPORT_FRESH_WINDOW_MS, |s| {
                s.unix_ms() - MTIME_GRANULARITY_MS
            }),
            to_ms: ended.unix_ms() + REPORT_FRESH_SLACK_MS,
            unstarted: started.is_none(),
        }
    }

    /// Around a run that finished at `at`, its start unknown.
    fn around(at: oxplow_domain::Timestamp) -> Self {
        Self::of_run(None, at)
    }

    /// Around a run that finished just now (an explicit ingest).
    fn ending_now() -> Self {
        Self::around(oxplow_domain::Timestamp::now())
    }

    /// Whether `path` was written inside the window. An unreadable mtime
    /// counts as fresh: the parse decides.
    fn holds(&self, path: &std::path::Path) -> bool {
        mtime_ms(path).is_none_or(|ms| ms > self.from_ms && ms <= self.to_ms)
    }
}

/// When `path` was last written, in Unix milliseconds; `None` when its
/// mtime can't be read.
fn mtime_ms(path: &std::path::Path) -> Option<i64> {
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
    let since = mtime.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

/// 1-based line numbers on the NEW side that were inserted or replaced.
/// A modified line shows as delete+insert, so the inserted new-side line
/// is captured.
fn diff_new_side_lines(old: &str, new: &str) -> BTreeSet<u32> {
    let diff = TextDiff::from_lines(old, new);
    let mut changed = BTreeSet::new();
    let mut new_line: u32 = 0;
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Equal => new_line += 1,
            ChangeTag::Insert => {
                new_line += 1;
                changed.insert(new_line);
            }
            ChangeTag::Delete => {}
        }
    }
    changed
}

/// What the collection tests declare.
#[cfg(test)]
pub(crate) mod test_support {
    /// A project report collector's manifest entry: `records` (`tests` /
    /// `coverage` / `analysis`) read from `path` by `entry`
    /// (`oxplow:<parser>` or a script) after a `run` (`test` / `analysis`).
    /// It is declared by [`write_project_extension`].
    pub(crate) fn report_collector(
        id: &str,
        records: &str,
        entry: &str,
        path: &str,
        run: &str,
    ) -> String {
        // The tool parsers are their packs' (`extensions/oxplow-rust`,
        // `oxplow-typescript`), jaq files; a test names one as `oxplow:clippy`
        // or `oxplow:eslint` and gets the same collector as a project's own
        // (`write_project_extension` writes the file beside the manifest).
        let (entry, runtime) = match entry {
            "oxplow:clippy" => ("clippy.jq", ", runtime: jaq, report_format: lines"),
            "oxplow:eslint" => ("eslint.jq", ", runtime: jaq, report_format: json"),
            other => (other, ""),
        };
        let (runtime, format) = match runtime.split_once(", report_format: ") {
            Some((rt, f)) => (rt.to_string(), format!(", format: {f}")),
            None => (String::new(), String::new()),
        };
        let yaml = format!(
            "- {{ id: {id}, records: {records}, entry: \"{entry}\"{runtime}, report: {{ path: \"{path}\"{format} }}, on: {{ run: {run} }} }}"
        );
        let value: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let (specs, errors) = oxplow_config::collectors::parse_collectors(
            &oxplow_config::collectors::Declarer::own(oxplow_config::collectors::PROJECT_EXTENSION),
            &value,
            &|_| true,
        );
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(specs.len(), 1);
        yaml
    }

    /// Declare `entries` (from [`report_collector`]) as the collectors of the
    /// project extension under `root` (`.oxplow/extensions/oxplow-custom/`),
    /// replacing what it declared.
    pub(crate) fn write_project_extension(root: &std::path::Path, entries: &[String]) {
        let dir = root.join(".oxplow/extensions/oxplow-custom");
        std::fs::create_dir_all(&dir).unwrap();
        let mut manifest = String::from(
            "manifest: 2\nname: oxplow-custom\nintent:\n  purpose: test\ncollectors:\n",
        );
        for entry in entries {
            manifest.push_str("  ");
            manifest.push_str(entry);
            manifest.push('\n');
        }
        std::fs::write(dir.join("extension.yaml"), manifest).unwrap();
        write_tool_parsers(&dir);
    }

    /// The pack-owned jaq parsers a test names `oxplow:clippy` and
    /// `oxplow:eslint`, written into `dir` (an extension's folder).
    pub(crate) fn write_tool_parsers(dir: &std::path::Path) {
        std::fs::write(
            dir.join("clippy.jq"),
            include_str!("../../../extensions/oxplow-rust/collectors/rust/clippy.jq"),
        )
        .unwrap();
        std::fs::write(
            dir.join("eslint.jq"),
            include_str!("../../../extensions/oxplow-typescript/collectors/ts/eslint.jq"),
        )
        .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extension::extensions::run_patterns::parse_run_patterns;

    /// What the extensions that ship with oxplow declare for `kind`
    /// (`run_patterns:`): foundation's and every language pack's, as a
    /// project with the packs on matches before it adds its own.
    fn foundation(kind: RunKind) -> Vec<String> {
        let mut out = Vec::new();
        for b in crate::bundled_extensions::BUNDLED {
            let Some(text) = b.file("extension.yaml") else {
                continue;
            };
            let v: serde_yaml::Value = serde_yaml::from_str(text).unwrap();
            if v.get("run_patterns").is_none() {
                continue;
            }
            let (declared, errors) = parse_run_patterns(&v["run_patterns"], "extension.yaml", text);
            assert!(errors.is_empty(), "{}: {errors:?}", b.name);
            out.extend(
                declared
                    .into_iter()
                    .filter(|d| d.kind == kind)
                    .flat_map(|d| d.patterns),
            );
        }
        out
    }

    /// Two collectors that name one report differently (`./x.json`, `x.json`,
    /// `a//b.json`) read the same file.
    #[test]
    fn report_paths_are_compared_normalised() {
        assert_eq!(normalized_report_path("./target/x.json"), "target/x.json");
        assert_eq!(normalized_report_path("target//x.json"), "target/x.json");
        assert_eq!(normalized_report_path("a/./b.json"), "a/b.json");
        assert_eq!(normalized_report_path("target\\x.json"), "target/x.json");
        assert_eq!(normalized_report_path("/abs/x.json"), "abs/x.json");
    }

    /// A pattern is a command, not a piece of a longer name: `go vet` is
    /// no `cargo vet`, and `go test` is no `go testing`; a path or a `:` can
    /// precede or follow it.
    #[test]
    fn a_pattern_matches_on_word_boundaries() {
        let go = vec!["go vet".to_string(), "go test".to_string()];
        assert!(detect_analysis_run("go vet ./...", &go));
        assert!(detect_analysis_run("cd x && sudo go vet", &go));
        assert!(!detect_analysis_run("cargo vet", &go));
        assert!(!detect_analysis_run("go testing --list", &go));
        assert!(!detect_test_run("mygo test ./...", &go));
        let others = vec!["gradlew test".to_string(), "npm run test".to_string()];
        assert!(detect_test_run("./gradlew test --info", &others));
        assert!(detect_test_run("npm run test:unit", &others));
        assert!(detect_test_run("npm run test.unit", &others));
    }

    fn with(kind: RunKind, extra: &[String]) -> Vec<String> {
        let mut all = foundation(kind);
        all.extend(extra.iter().cloned());
        all
    }

    // The detection tests below read as they always did: the shipped
    // extensions' patterns, and what a test adds.
    fn detect_test_run(command: &str, extra: &[String]) -> bool {
        super::detect_test_run(command, &with(RunKind::Test, extra))
    }

    fn test_run_segment(command: &str, extra: &[String]) -> Option<String> {
        super::test_run_segment(command, &with(RunKind::Test, extra))
    }

    fn detect_analysis_run(command: &str, extra: &[String]) -> bool {
        super::detect_analysis_run(command, &with(RunKind::Analysis, extra))
    }
    use crate::blob_store::BlobStore;

    #[test]
    fn threshold_state_respects_direction() {
        // lower-better: worse is higher.
        assert_eq!(
            threshold_state("lower-better", 12.0, Some(5.0), Some(10.0)),
            Some("fail")
        );
        assert_eq!(
            threshold_state("lower-better", 7.0, Some(5.0), Some(10.0)),
            Some("warn")
        );
        assert_eq!(
            threshold_state("lower-better", 3.0, Some(5.0), Some(10.0)),
            None
        );
        // higher-better: worse is lower (e.g. coverage %).
        assert_eq!(
            threshold_state("higher-better", 40.0, Some(80.0), Some(50.0)),
            Some("fail")
        );
        assert_eq!(
            threshold_state("higher-better", 70.0, Some(80.0), Some(50.0)),
            Some("warn")
        );
        assert_eq!(
            threshold_state("higher-better", 90.0, Some(80.0), Some(50.0)),
            None
        );
        // A value AT a threshold hasn't crossed it — the Metrics page
        // (`metricsRows.ts::metricStatus`) draws the same line, so
        // `target: 80, warnAt: 80` means 80 is fine.
        assert_eq!(
            threshold_state("higher-better", 80.0, Some(80.0), Some(50.0)),
            None
        );
        assert_eq!(
            threshold_state("higher-better", 50.0, Some(80.0), Some(50.0)),
            Some("warn")
        );
        assert_eq!(
            threshold_state("lower-better", 10.0, Some(5.0), Some(10.0)),
            Some("warn")
        );
        assert_eq!(
            threshold_state("lower-better", 5.0, Some(5.0), Some(10.0)),
            None
        );
        // neutral never crosses.
        assert_eq!(
            threshold_state("neutral", 999.0, Some(1.0), Some(1.0)),
            None
        );
    }

    fn testing(command: Option<&str>, fast: Option<&str>) -> oxplow_config::TestingConfig {
        oxplow_config::TestingConfig {
            command: command.map(str::to_string),
            fast_command: fast.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn report_nudge_names_configured_test_command() {
        let msg = report_nudge_message(&testing(Some("bun run test:collect"), None), true).unwrap();
        // Names the project's own command — tool-agnostic, no built-in
        // tool→command knowledge in the hook.
        assert!(msg.contains("bun run test:collect"), "{msg}");
        assert!(!msg.contains("`configure` slash command"), "{msg}");
    }

    /// With a fast command configured, the nudge names only it: which
    /// tests to run, and whether to pay for the full run with coverage, is
    /// the agent's call, and naming the full run steered agents into it on
    /// every commit.
    #[test]
    fn report_nudge_offers_only_the_fast_command() {
        let msg = report_nudge_message(
            &testing(Some("bun run test:collect"), Some("bun run test:fast")),
            true,
        )
        .unwrap();
        assert!(msg.contains("`bun run test:fast`"), "{msg}");
        assert!(!msg.contains("test:collect"), "{msg}");
    }

    #[test]
    fn missing_report_notices_require_collection_configuration() {
        assert!(report_nudge_message(&testing(None, None), false).is_none());
        let with_collectors = report_nudge_message(&testing(None, None), true).unwrap();
        assert!(
            with_collectors.contains("test collectors"),
            "{with_collectors}"
        );
    }

    #[test]
    fn report_nudge_has_no_repo_specific_context_path() {
        // The nudge ships in oxplow-app and fires in every downstream
        // project — it must never point at this repo's own `.context/`
        // docs, which don't exist in a user's project.
        for (cfg, collectors) in [
            (testing(Some("bun run test:collect"), None), true),
            (testing(None, None), true),
            (testing(None, None), false),
        ] {
            let msg = report_nudge_message(&cfg, collectors).unwrap_or_default();
            assert!(!msg.contains(".context/"), "leaked repo path: {msg}");
        }
    }

    #[test]
    fn a_program_parser_keeps_its_lower_trust_label() {
        assert_eq!(trust("coverage-report", &[]), "coverage-report");
        assert_eq!(
            trust("coverage-report", &["tests.parse".into(), "x".into()]),
            "exec:tests.parse,x"
        );
    }

    /// An enabled extension's `run_patterns:` are matched — the foundation's
    /// and a project extension's — and a disabled extension's are not.
    #[tokio::test]
    async fn an_extensions_run_patterns_count_while_it_is_enabled() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let dir = fx.svc.layout.project_dir.join(".oxplow/extensions/mine");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("extension.yaml"),
            "manifest: 2\nname: mine\nintent: { purpose: t, origin: null, examples: [] }\nrun_patterns:\n  - { kind: test, patterns: [run-my-suite] }\n  - { kind: analysis, patterns: [lint-it] }\n",
        )
        .unwrap();
        let problems = crate::test_fixtures::activate_with_problems(&fx.svc).await;
        assert!(problems.is_empty(), "{problems:?}");
        let tests = || async { fx.svc.collection.test_patterns().await };
        let analysis = || async {
            fx.svc
                .collection
                .declared_patterns(oxplow_config::collectors::RunKind::Analysis)
                .await
        };
        let t = tests().await;
        assert!(t.contains(&"run-my-suite".to_string()), "{t:?}");
        assert!(
            t.contains(&"cargo test".to_string()),
            "foundation's too: {t:?}"
        );
        assert!(super::detect_test_run("./run-my-suite --fast", &t));
        let a = analysis().await;
        assert!(a.contains(&"lint-it".to_string()) && a.contains(&"ruff".to_string()));
        // A test pattern is no analysis pattern.
        assert!(!a.contains(&"run-my-suite".to_string()));

        fx.svc
            .commands
            .run(
                &oxplow_domain::Actor::Human,
                "oxplow.extension.disable",
                json!({ "name": "mine" }),
                true,
            )
            .await
            .unwrap();
        let t = tests().await;
        assert!(!t.contains(&"run-my-suite".to_string()), "{t:?}");
        assert!(!analysis().await.contains(&"lint-it".to_string()));
        assert!(t.contains(&"cargo test".to_string()));
    }

    #[test]
    fn detect_test_run_matches_builtins_and_extras() {
        assert!(detect_test_run("cargo test --workspace", &[]));
        assert!(detect_test_run("PYTEST -q tests/", &[]));
        assert!(detect_test_run("npx vitest run", &[]));
        assert!(!detect_test_run("cargo build", &[]));
        assert!(!detect_test_run("ls -la", &[]));
        // Extra pattern from the profile.
        assert!(detect_test_run("./run-suite.sh", &["run-suite".into()]));
        // Empty extra patterns are ignored (don't match everything).
        assert!(!detect_test_run("echo hi", &["".into(), "   ".into()]));
    }

    /// a run shows the sub-command that ran the tests, not the
    /// agent's whole Bash call (a heredoc that edited a file, a `cd`).
    #[test]
    fn a_test_run_shows_the_sub_command_that_ran_it() {
        let call = "python3 - <<'EOF'\nopen('a.ts','w').write('x')\nEOF\nbun test --coverage 2>&1 | tail -5";
        assert_eq!(
            test_run_segment(call, &[]).as_deref(),
            Some("bun test --coverage 2>&1")
        );
        assert_eq!(
            test_run_segment(
                "cd app && RUST_LOG=debug bun run test:collect",
                &["test:collect".into()]
            )
            .as_deref(),
            Some("RUST_LOG=debug bun run test:collect")
        );
        assert_eq!(test_run_segment("ls -la", &[]), None);
    }

    /// A heredoc's body is data — a script piped to an interpreter, a file
    /// written with `cat` — so a test command named inside it is no run.
    #[test]
    fn a_test_command_inside_a_heredoc_is_not_a_run() {
        let extra = ["test:fast".to_string()];
        let edit = "python3 - <<'EOF'\ns = 'bun run test:fast -p x'\nprint('cargo test')\nEOF";
        assert!(!detect_test_run(edit, &extra));
        assert!(!detect_test_run(
            "cat > notes.md <<EOF\nrun cargo test\nEOF",
            &[]
        ));
        assert!(!detect_test_run(
            "cat <<-\"END\" > x\n\tcargo test\n\tEND",
            &[]
        ));
        // The command after the heredoc still counts.
        assert!(detect_test_run(
            "python3 - <<'EOF'\nprint(1)\nEOF\nbun run test:fast -p x",
            &extra
        ));
    }

    /// `--no-run` builds the tests without running any.
    #[test]
    fn a_build_only_test_command_is_not_a_run() {
        assert!(!detect_test_run("cargo test -p oxplow-app --no-run", &[]));
        assert!(detect_test_run(
            "cargo test --no-run && cargo test -p oxplow-app",
            &[]
        ));
    }

    #[test]
    fn detect_test_run_ignores_read_only_commands_that_only_mention_a_pattern() {
        let extra = ["test:collect".to_string()];
        // grep/echo/cat that merely MENTION a pattern are not runs.
        assert!(!detect_test_run(
            "grep -n test:collect .oxplow/project.yaml",
            &extra
        ));
        assert!(!detect_test_run("echo run cargo test later", &[]));
        assert!(!detect_test_run("cat notes | grep nextest", &[]));
        // The real command still detects — compound, env-prefixed, and piped.
        assert!(detect_test_run("cd app && bun run test:collect", &extra));
        assert!(detect_test_run(
            "RUST_LOG=debug bun run test:collect 2>&1 | tail -5",
            &extra,
        ));
    }

    #[test]
    fn detect_test_run_does_not_split_a_command_inside_quotes() {
        let extra = ["test:collect".to_string()];
        assert!(!detect_test_run(
            r#"grep -n "test:fast\"\|test:collect\"" package.json"#,
            &extra
        ));
        assert!(!detect_test_run(r#"grep "a;test:collect" f"#, &extra));
        assert!(!detect_test_run("grep 'a|test:collect' f", &extra));
        // A real operator outside quotes still splits.
        assert!(detect_test_run(
            r#"echo "x;y" && bun run test:collect"#,
            &extra
        ));
        assert!(detect_test_run(r"echo a\;b; bun run test:collect", &extra));
    }

    /// Text in quotes is an argument, not a command, unless it is what a
    /// shell is told to run. A quoted word is still that word.
    #[test]
    fn a_test_command_only_mentioned_in_quotes_is_not_a_run() {
        for said in [
            r#"git commit -m "Run cargo test in CI""#,
            "git commit -m 'fix: cargo test -p x hung'",
            r#"python3 -c "print('cargo test')""#,
            r#"gh pr create --title="Make cargo test fast""#,
            r#"NOTE="see cargo test" ls"#,
            r#"git commit -m "Run \`cargo test\` in CI""#,
            r#"gh pr create --body "ran \$(cargo test): green""#,
            "ls # then cargo test",
        ] {
            assert!(!detect_test_run(said, &[]), "{said}");
        }
        for ran in [
            r#"bash -lc "cd app && cargo test -p x""#,
            "timeout 60 sh -o pipefail -c 'cargo test | tail -3'",
            r#"eval "cargo test""#,
            r#"out="$(cargo test 2>&1)""#,
            r#"cargo "test" -p x"#,
            r#"RUSTFLAGS="-C debuginfo=0 -C x" cargo test"#,
            // A shell's name that is only an argument.
            "go test ./internal/sh -count=1 -v",
            "cargo test -p eval --lib",
            "vitest run src/eval -c vitest.config.ts",
            "eval cargo test -p x",
            // A comment's apostrophe quotes nothing.
            "# don't stop on failure\ncargo test -p x",
            "cargo test -p x # don't stop",
            // What runs a quoted command without being a shell.
            r#"nix-shell --run "cargo test""#,
            "ssh host 'cd app && pytest'",
            r#"su ci -c "cargo test""#,
            r#"script -qc "bun test" /dev/null"#,
            "watch -n 5 'cargo test'",
        ] {
            assert!(detect_test_run(ran, &[]), "{ran}");
        }
        assert!(!detect_test_run(
            "bash -c 'grep -r \"cargo test\" docs'",
            &[]
        ));
        assert_eq!(
            test_run_segment(r#"bash -lc "cd app && cargo test -p x""#, &[]).as_deref(),
            Some("cargo test -p x")
        );
        // A substitution in the script doesn't make the script one command.
        assert_eq!(
            test_run_segment(r#"bash -lc "cd $(pwd)/app && cargo test -p x""#, &[]).as_deref(),
            Some("cargo test -p x")
        );
        for said in [
            r#"bash -lc "cd $(git rev-parse --show-toplevel) && grep -rn 'cargo test' docs""#,
            r#"bash -lc "cd $(pwd) && cargo test --no-run""#,
            r#"bash -lc "echo `date`; echo remember to run cargo test later""#,
        ] {
            assert!(!detect_test_run(said, &[]), "{said}");
        }
        // A pattern that has quotes itself is looked for as written.
        let quoted = [r#"./check "all tests""#.to_string()];
        assert!(detect_test_run(r#"./check "all tests" -v"#, &quoted));
    }

    /// Installing, staging, finding or killing a tool names it and runs no
    /// test; neither does a file named after it.
    #[test]
    fn a_command_that_only_names_a_tool_is_not_a_run() {
        for named in [
            "pip install pytest",
            "python3 -m pip install -U pytest",
            "uv pip install pytest",
            "uv add --dev pytest",
            "npm install -D vitest",
            "sudo npm i -g jest",
            "pnpm add -D vitest",
            "brew install bats-core pytest",
            "git add jest.config.js",
            "git rm -r src/jest",
            "which pytest",
            "command -v pytest",
            "pkill -f vitest",
            "rm -rf .cache/jest",
            "cp jest.config.js old/",
            "node scripts/jest.setup.js",
        ] {
            assert!(!detect_test_run(named, &[]), "{named}");
        }
        for named in ["pip install ruff", "git add eslint.config.js"] {
            assert!(!detect_analysis_run(named, &[]), "{named}");
        }
        for ran in [
            "python3 -m pytest -x",
            "uv run pytest",
            "npm run vitest",
            "npx jest --ci",
            "node node_modules/jest/bin/jest.js",
            "command pytest",
            "env CI=1 pytest",
            "git bisect run pytest",
            "git -C sub -c a.b=c bisect run pytest",
            "git submodule foreach npm test",
            "vitest run -c vitest.config.ts",
            "pip install pytest && pytest",
        ] {
            assert!(detect_test_run(ran, &[]), "{ran}");
        }
    }

    #[test]
    fn detect_analysis_run_matches_builtins_and_extras() {
        assert!(detect_analysis_run("cargo clippy --workspace", &[]));
        assert!(detect_analysis_run("npx ESLint src/", &[]));
        assert!(detect_analysis_run("ruff check .", &[]));
        assert!(!detect_analysis_run("cargo build", &[]));
        assert!(!detect_analysis_run("cargo test", &[]));
        // Extra pattern from the profile.
        assert!(detect_analysis_run("./lint.sh", &["./lint.sh".into()]));
    }

    #[test]
    fn diff_new_side_lines_flags_inserts_and_replacements() {
        // old: a,b,c  new: a,B,c,d  → line 2 replaced, line 4 inserted.
        let old = "a\nb\nc\n";
        let new = "a\nB\nc\nd\n";
        let changed = diff_new_side_lines(old, new);
        assert_eq!(changed, [2u32, 4].into_iter().collect());
    }

    #[test]
    fn a_renamed_file_is_not_changed() {
        let entry = |hash: &str, size: i64| oxplow_db::TreeEntry {
            storage: oxplow_db::SnapshotStorage::Oxplow,
            address: Some(hash.into()),
            content_hash: Some(hash.into()),
            size_bytes: size,
            mtime_ms: None,
        };
        let start: oxplow_db::SnapshotTree = [
            ("old.rs".to_string(), entry("h1", 10)),
            ("keep.rs".to_string(), entry("h2", 5)),
        ]
        .into();
        let measured: oxplow_db::SnapshotTree = [
            ("new.rs".to_string(), entry("h1", 10)),
            ("keep.rs".to_string(), entry("h2", 5)),
        ]
        .into();
        assert!(renamed_from(&measured["new.rs"], &start, &measured));
        // A copy (the old path stays) is a new file; so is edited content
        // and an empty file.
        let copied: oxplow_db::SnapshotTree = [
            ("old.rs".to_string(), entry("h1", 10)),
            ("new.rs".to_string(), entry("h1", 10)),
        ]
        .into();
        assert!(!renamed_from(&copied["new.rs"], &start, &copied));
        assert!(!renamed_from(&entry("h3", 10), &start, &measured));
        let empty: oxplow_db::SnapshotTree = [("e.rs".to_string(), entry("h0", 0))].into();
        assert!(!renamed_from(&entry("h0", 0), &empty, &measured));
    }

    #[test]
    fn a_report_is_decoded_from_utf8_or_by_its_utf16_bom() {
        assert_eq!(decode_report(b"plain").as_deref(), Some("plain"));
        assert_eq!(decode_report(b"\xEF\xBB\xBFbom").as_deref(), Some("bom"));
        let utf16 = |bom: [u8; 2], le: bool| {
            let mut bytes = bom.to_vec();
            for unit in "caf\u{e9} {}".encode_utf16() {
                bytes.extend(if le {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            bytes
        };
        assert_eq!(
            decode_report(&utf16([0xFF, 0xFE], true)).as_deref(),
            Some("caf\u{e9} {}")
        );
        assert_eq!(
            decode_report(&utf16([0xFE, 0xFF], false)).as_deref(),
            Some("caf\u{e9} {}")
        );
        // Neither: not text oxplow can read.
        assert_eq!(decode_report(&[0x80, 0x81, 0x82]), None);
    }

    #[test]
    fn diff_new_side_lines_empty_when_identical() {
        assert!(diff_new_side_lines("x\ny\n", "x\ny\n").is_empty());
    }

    #[test]
    fn a_report_is_fresh_only_inside_its_runs_window() {
        use oxplow_domain::Timestamp;
        let f = tempfile::NamedTempFile::new().unwrap();
        let hour = 60 * 60 * 1000;
        let written = Timestamp::now().unix_ms() - hour;
        f.as_file()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(written as u64))
            .unwrap();
        // A run that finished just after the report was written, judged an
        // hour later (a redelivery): still its report.
        assert!(FreshWindow::around(Timestamp::from_unix_ms(written + 1_000)).holds(f.path()));
        // A run long after it: an old report.
        assert!(!FreshWindow::ending_now().holds(f.path()));
        // A run long before it: a later run's report.
        assert!(!FreshWindow::around(Timestamp::from_unix_ms(written - hour)).holds(f.path()));
    }

    /// a run's own reports are written after it started — one
    /// written before is an earlier run's, however recent. With its start
    /// unknown, the window reaches back 10 minutes.
    #[test]
    fn a_report_written_before_its_run_started_isnt_its() {
        use oxplow_domain::Timestamp;
        let f = tempfile::NamedTempFile::new().unwrap();
        let now = Timestamp::now().unix_ms();
        let written = now - 3 * 60 * 1000;
        f.as_file()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(written as u64))
            .unwrap();
        let ended = Timestamp::from_unix_ms(now);
        let started = Timestamp::from_unix_ms(now - 60 * 1000);
        assert!(!FreshWindow::of_run(Some(started), ended).holds(f.path()));
        assert!(FreshWindow::of_run(None, ended).holds(f.path()));
        let earlier = Timestamp::from_unix_ms(written - 1_000);
        assert!(FreshWindow::of_run(Some(earlier), ended).holds(f.path()));
    }

    /// End-to-end exercises of the orchestration: a real in-memory DB +
    /// tempdir project, with stream/thread/task/turn/snapshot/blob rows
    /// built through the public store APIs.
    mod integration {
        use super::*;
        use oxplow_db::{Database, SqliteSnapshotStore, SqliteStreamStore};
        use oxplow_domain::stores::StreamStore;
        use oxplow_domain::{Stream, StreamId, StreamKind, Thread, Timestamp};

        const COBERTURA_50PCT: &str = r#"<?xml version="1.0"?>
<coverage><packages><package name="p"><classes>
  <class name="Foo" filename="src/foo.rs"><lines>
    <line number="1" hits="3"/>
    <line number="2" hits="1"/>
    <line number="4" hits="0"/>
  </lines></class>
</classes></package></packages></coverage>"#;

        /// The harness's turn (in request 1): the turn a run is made in.
        const TURN: i64 = 1;

        struct Harness {
            service: CollectionService,
            thread: ThreadId,
            /// When the harness's turn (and its window) began.
            started_at: Timestamp,
            /// The take at the window's start.
            start_snapshot: i64,
            /// The files the window changed: what a file gauge sums over.
            files: std::sync::Mutex<Vec<String>>,
            nudges: Arc<SqliteAgentNudgeStore>,
            tmp: tempfile::TempDir,
            /// Shared in-memory db handle — lets a test seed a second turn
            /// (e.g. the overlapping-windows disentangle case).
            db: Database,
            /// The stream's snapshot capture: a test's later edits.
            capture: Arc<crate::snapshot_capture::SnapshotCaptureService>,
        }

        impl Harness {
            /// The window of the harness's turn, live.
            fn window(&self) -> Window {
                self.window_of(TURN)
            }

            /// The window of `turn` over the harness's span, live.
            fn window_of(&self, turn: i64) -> Window {
                Window {
                    key: format!("turn:{turn}"),
                    stream: Some(1),
                    started_at: self.started_at,
                    ended_at: None,
                    start_snapshot_id: Some(self.start_snapshot),
                    end_snapshot_id: None,
                    files: self.files.lock().unwrap().clone(),
                    members: oxplow_db::Members::Turns(vec![turn]),
                }
            }

            /// The captures `turn` made, oldest first.
            async fn turn_captures(&self, turn: i64) -> Vec<oxplow_db::MetricCapture> {
                let ids: Vec<i64> = self
                    .db
                    .read(move |tx| {
                        tx.prepare(
                            "SELECT id FROM metric_capture WHERE turn_id = ?1
                              ORDER BY captured_at, id",
                        )
                        .and_then(|mut st| {
                            st.query_map([turn], |r| r.get(0))?
                                .collect::<rusqlite::Result<Vec<_>>>()
                        })
                        .map_err(oxplow_db::map_sql_err)
                    })
                    .await
                    .unwrap();
                let facts = oxplow_db::SqliteFactStore::new(self.db.clone());
                let mut out = Vec::new();
                for id in ids {
                    out.extend(facts.get_capture(id).await.unwrap());
                }
                out
            }
        }

        /// A tool event's anchors: made in the harness's turn.
        fn in_turn() -> oxplow_domain::Anchors {
            oxplow_domain::Anchors {
                turn_id: Some(TURN),
                ..oxplow_domain::Anchors::default()
            }
        }

        /// Seed turn `id` (in request `id`) on thread 1, started at `at`.
        async fn seed_turn(db: &Database, id: i64, at: Timestamp) {
            let at = oxplow_db::ts_to_string(at);
            db.transaction(move |tx| {
                tx.execute(
                    "INSERT INTO agent_turn (id, thread_id, prompt, started_at) VALUES (?1, 1, 'p', ?2)",
                    rusqlite::params![id, at],
                )
                .map_err(oxplow_db::map_sql_err)?;
                tx.execute(
                    "INSERT INTO request (id, thread_id, first_turn_id) VALUES (?1, 1, ?1)",
                    [id],
                )
                .map_err(oxplow_db::map_sql_err)?;
                tx.execute("UPDATE agent_turn SET request_id = ?1 WHERE id = ?1", [id])
                    .map_err(oxplow_db::map_sql_err)?;
                Ok(())
            })
            .await
            .unwrap();
        }

        /// Build the fixture. `report_xml` Some → write it + configure the
        /// `tests.coverage` report collector (cobertura/coverage.xml); None →
        /// no report collector. The window's start snapshot holds
        /// `src/foo.rs` as `a\nb\nc\n`; the working tree has
        /// `a\nB\nc\nd\n` (lines 2 changed, 4 added), in no snapshot yet:
        /// a coverage run takes the snapshot of what it measured.
        async fn build(report_xml: Option<&str>) -> Harness {
            build_full(report_xml, false).await
        }

        use super::super::test_support::report_collector;

        /// Declare `specs` as the project's report collectors.
        fn declare(h: &Harness, specs: Vec<String>) {
            super::super::test_support::write_project_extension(h.tmp.path(), &specs);
        }

        /// What a run of `kind` that ended just now reads.
        async fn run_reads(h: &Harness, kind: RunKind) -> RunReports {
            h.service
                .read_run_reports(
                    kind,
                    FreshWindow::ending_now(),
                    crate::collection::RunOrigin::Command { turn: Some(TURN) },
                    h.tmp.path(),
                )
                .await
        }

        /// Run the harness's coverage collector by hand (`oxplow.collector.sync`).
        async fn sync_coverage(h: &Harness) -> CoverageIngest {
            match h
                .service
                .sync_report_collector(
                    &h.thread,
                    oxplow_config::collectors::PROJECT_EXTENSION,
                    "tests.coverage",
                    &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
                    Some(TURN),
                )
                .await
                .unwrap()
            {
                ReportSync::Coverage(c) => c,
                other => panic!("{other:?}"),
            }
        }

        /// Like [`build`], plus `git_init`: `git init` the project and lay
        /// down a base commit, for tests that need a real repo (HEAD with a
        /// parent, commit detail, revert trailers).
        async fn build_full(report_xml: Option<&str>, git_init: bool) -> Harness {
            let tmp = tempfile::tempdir().unwrap();
            let project_dir = tmp.path().to_path_buf();
            std::fs::create_dir_all(project_dir.join(".oxplow/snapshots")).unwrap();
            // The language packs on: their run patterns mark `cargo test`.
            crate::test_fixtures::enable_language_packs(&project_dir);
            let db = Database::in_memory();
            let now = Timestamp::now();

            let stream = Stream {
                id: StreamId::new(1),
                kind: StreamKind::Primary,
                title: "p".into(),
                branch: "main".into(),
                branch_ref: "refs/heads/main".into(),
                branch_source: "main".into(),
                worktree_path: project_dir.to_string_lossy().into_owned(),
                working_pane: String::new(),
                talking_pane: String::new(),
                working_session_id: String::new(),
                talking_session_id: String::new(),
                host: oxplow_domain::HostId::LOCAL,
                custom_prompt: None,
                created_at: now,
                updated_at: now,
                archived_at: None,
            };
            SqliteStreamStore::new(db.clone())
                .upsert(&stream)
                .await
                .unwrap();
            let thread = Thread {
                id: ThreadId::new(1),
                stream_id: stream.id,
                title: "x".into(),
                sort_index: 0,
                summary: String::new(),
                summary_updated_at: None,
                closed_at: None,
                custom_prompt: None,
                created_at: now,
                updated_at: now,
                archived_at: None,
                mark: None,
            };
            SqliteThreadStore::new(db.clone())
                .upsert(&thread)
                .await
                .unwrap();
            // The stream's snapshot taker, as boot registers one.
            let blobs = BlobStore::new(project_dir.join(".oxplow/snapshots"));
            let snapshots = Arc::new(SqliteSnapshotStore::new(db.clone()));
            let (marks_store, marks_blobs) = (snapshots.clone(), blobs.clone());
            let capture = Arc::new(
                crate::snapshot_capture::SnapshotCaptureService::new(
                    snapshots.clone(),
                    blobs.clone(),
                    project_dir.clone(),
                    Arc::new(crate::vcs::GitProvider::default()),
                    stream.id,
                    1_000_000,
                    oxplow_fs_watch::WorkspaceFilter::default(),
                )
                .with_settle_duration(std::time::Duration::ZERO)
                .with_predrain_delay(std::time::Duration::ZERO),
            );
            let captures = crate::snapshot_capture_registry::SnapshotCaptureRegistry::new(
                crate::snapshot_capture_registry::SnapshotCaptureRegistryConfig {
                    vcs: Arc::new(crate::vcs::GitProvider::default()),
                    snapshot_store: snapshots.clone(),
                    blobs: blobs.clone(),
                    max_file_bytes: 1_000_000.into(),
                    build_output: Default::default(),
                },
            );
            captures.insert_for_test(stream.id, capture.clone());

            // The window's start snapshot: src/foo.rs as `a b c`.
            let foo = project_dir.join("src/foo.rs");
            std::fs::create_dir_all(project_dir.join("src")).unwrap();
            std::fs::write(&foo, "a\nb\nc\n").unwrap();
            capture.mark_dirty(foo.clone(), oxplow_fs_watch::WatchEventKind::Other);
            let snap_id = capture
                .request_snapshot(oxplow_domain::snapshot::SnapshotTrigger::TurnEnd)
                .await
                .unwrap()
                .expect("start snapshot");

            let started_at = Timestamp::now();
            seed_turn(&db, TURN, started_at).await;

            // The agent's edit, on disk only — line 2 changed, line 4 added.
            // A coverage run takes the snapshot it measured.
            std::fs::write(&foo, NEW_FOO).unwrap();
            capture.mark_dirty(foo, oxplow_fs_watch::WatchEventKind::Other);
            // Optional git repo + base commit so HEAD has a parent.
            if git_init {
                git_in(&project_dir, &["init", "-q"]);
                std::fs::write(project_dir.join("README.md"), "base\n").unwrap();
                git_in(&project_dir, &["add", "README.md"]);
                git_commit(&project_dir, "base");
            }

            let cfg = oxplow_config::load_project_config(
                &oxplow_config::layout::Layout::in_checkout(&project_dir),
            )
            .unwrap();
            if let Some(xml) = report_xml {
                std::fs::write(project_dir.join("coverage.xml"), xml).unwrap();
                super::super::test_support::write_project_extension(
                    &project_dir,
                    &[super::super::test_support::report_collector(
                        "tests.coverage",
                        "coverage",
                        "oxplow:cobertura",
                        "coverage.xml",
                        "test",
                    )],
                );
            }

            let nudges = Arc::new(SqliteAgentNudgeStore::new(db.clone()));
            // Seed the producer specs the way boot's `seed_catalog` does — the
            // producers gate their collection on `measure_has_active_spec`,
            // so without an active spec over each measure the gate stays closed.
            let facts = Arc::new(oxplow_db::SqliteFactStore::new(db.clone()));
            for spec in crate::test_fixtures::foundation_producer_specs() {
                facts.upsert_spec(spec).await.unwrap();
            }
            let marks_captures = captures.clone();
            let service = CollectionService::new(
                facts,
                nudges.clone(),
                Arc::new(SqliteThreadStore::new(db.clone())),
                snapshots,
                captures,
                Arc::new(crate::worktrees::WorktreeRouter::new(
                    project_dir.clone(),
                    Arc::new(SqliteStreamStore::new(db.clone())),
                )),
                crate::snapshot_content::SnapshotContent::new(
                    blobs,
                    oxplow_domain::vcs::Vcs::object_store(
                        &crate::vcs::GitProvider::default(),
                        &project_dir,
                    ),
                ),
                Arc::new(crate::vcs::GitProvider::default()),
                Arc::new(RwLock::new(cfg)),
                crate::metric_engine::MetricEngine::new(oxplow_db::SqliteFactStore::new(
                    db.clone(),
                ))
                .with_visibility(Arc::new(
                    crate::metric_visibility::VisibilityResolver::new(
                        SqliteSnapshotStore::new(db.clone()),
                        oxplow_domain::vcs::Vcs::revision_graph(
                            &crate::vcs::GitProvider::default(),
                            &project_dir,
                        ),
                    ),
                )),
            )
            .with_run_log(crate::collector_runner::RunLog {
                db: db.clone(),
                vocabulary: oxplow_domain::vocabulary::VocabularyHandle::core(),
                layer: crate::sql_gateway::SqlGateway::new(db.clone()),
            })
            .with_marks(crate::snapshots::registry_over(
                &marks_captures,
                marks_store,
                &db,
                marks_blobs,
                &project_dir,
            ));
            Harness {
                service,
                thread: thread.id,
                started_at,
                start_snapshot: snap_id,
                files: std::sync::Mutex::new(Vec::new()),
                nudges,
                tmp,
                db,
                capture,
            }
        }

        #[tokio::test]
        async fn a_coverage_report_stores_diff_coverage_over_changed_lines() {
            let h = build(Some(COBERTURA_50PCT)).await;
            // Changed lines {2,4}; report instruments {1,2,4}, covers {1,2}.
            // So changed∩instrumented = {2,4}, covered = {2} → 50%, line 4
            // uncovered.
            // skip_if_stale = false: this test exercises the parse +
            // changed-line intersection deterministically; the mtime guard
            // is covered by the freshness-window tests (a just-written
            // report's mtime vs. the run is wall-clock/fs-granularity
            // sensitive and would flake here).
            // ingest records ABSOLUTE coverage (instruments {1,2,4},
            // covers {1,2} → 2/3 ≈ 66.7%); the window-relative DIFF (changed∩instr
            // = {2,4}, covered {2} → 50%, line 4 uncovered) is derived at READ.
            let outcome = sync_coverage(&h).await;
            match outcome {
                CoverageIngest::Stored {
                    run,
                    summary_pct,
                    changed_lines,
                    covered_lines,
                } => {
                    // `run` is the coverage capture agents claim.
                    let capture = h.service.facts.get_capture(run).await.unwrap();
                    assert_eq!(capture.map(|c| c.producer), Some("coverage".to_string()));
                    assert_eq!(changed_lines, 3, "absolute instrumented");
                    assert_eq!(covered_lines, 2, "absolute covered");
                    assert!((summary_pct - 66.666).abs() < 0.01, "abs got {summary_pct}");
                }
                other => panic!("expected Stored, got {other:?}"),
            }
            // The DIFF is derived at read against the window's changed lines.
            let rows = h
                .service
                .observations(&h.window(), Some("diff-coverage"))
                .await;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].provenance, "observed");
            assert!(
                (rows[0].metric_value.unwrap() - 50.0).abs() < 1e-6,
                "derived diff %"
            );
            let payload = rows[0].payload_json.as_deref().unwrap();
            let cov: DiffCovPayload = serde_json::from_str(payload).expect("payload parses");
            let foo = cov.files.iter().find(|f| f.path == "src/foo.rs").unwrap();
            assert_eq!(foo.uncovered, vec![4]);
            // The payload names the revisions its line numbers are of: the
            // request's start take, the snapshot the run measured, and the
            // capture that is the run.
            assert_eq!(cov.base, format!("snap:{}", h.start_snapshot));
            assert_eq!(
                cov.measured,
                format!("snap:{}", rows[0].local_snapshot_id.unwrap())
            );
            assert!(cov.capture > 0, "capture ref: {}", cov.capture);
        }

        /// The harness's measured `src/foo.rs` (start: `a b c`).
        const NEW_FOO: &str = "a\nB\nc\nd\n";

        /// The derived diff-coverage % of the harness's window, if any.
        async fn diff_pct(h: &Harness) -> Option<f64> {
            let rows = h
                .service
                .observations(&h.window(), Some("diff-coverage"))
                .await;
            assert!(rows.len() <= 1, "{rows:?}");
            rows.first().and_then(|r| r.metric_value)
        }

        /// the diff is of the code the run measured — the snapshot
        /// its capture is pinned to — so an edit after the run moves nothing.
        #[tokio::test]
        async fn diff_coverage_ignores_edits_after_the_run() {
            let h = build(Some(COBERTURA_50PCT)).await;
            sync_coverage(&h).await;
            std::fs::write(h.tmp.path().join("src/foo.rs"), "x\n").unwrap();
            let pct = diff_pct(&h).await.expect("a diff");
            assert!((pct - 50.0).abs() < 1e-6, "got {pct}");
        }

        /// The diff is of two snapshots' bytes: under "Track changes only"
        /// there is none to derive — skipped with a reason, not an error.
        #[tokio::test]
        async fn diff_coverage_is_skipped_when_snapshots_keep_no_contents() {
            let h = build(Some(COBERTURA_50PCT)).await;
            sync_coverage(&h).await;
            h.service
                .captures
                .set_content_policy(crate::snapshot_capture::ContentPolicy::HashesOnly);
            assert_eq!(diff_pct(&h).await, None);
            h.service
                .captures
                .set_content_policy(crate::snapshot_capture::ContentPolicy::Keep);
            assert!(diff_pct(&h).await.is_some());
        }

        /// the diff reads snapshots, never a working tree: with the
        /// file gone from the checkout it is still computed — so a worktree
        /// stream, whose files aren't under the project directory, gets one
        /// too (its report is read from its own worktree:
        /// `a_worktree_threads_report_is_read_from_its_worktree`).
        #[tokio::test]
        async fn the_diff_comes_from_snapshots_not_the_checkout() {
            let h = build(Some(COBERTURA_50PCT)).await;
            sync_coverage(&h).await;
            std::fs::remove_file(h.tmp.path().join("src/foo.rs")).unwrap();
            let pct = diff_pct(&h).await.expect("a diff from snapshots alone");
            assert!((pct - 50.0).abs() < 1e-6, "got {pct}");
        }

        /// a thread in a worktree stream reads its reports from its
        /// own worktree, never the primary checkout.
        #[tokio::test]
        async fn a_worktree_threads_report_is_read_from_its_worktree() {
            let h = build(Some(COBERTURA_50PCT)).await;
            std::fs::remove_file(h.tmp.path().join("coverage.xml")).unwrap();
            let worktree = tempfile::tempdir().unwrap();
            std::fs::write(worktree.path().join("coverage.xml"), COBERTURA_50PCT).unwrap();
            // A worktree is a checkout of the repo: it has the project extension.
            super::super::test_support::write_project_extension(
                worktree.path(),
                &[super::super::test_support::report_collector(
                    "tests.coverage",
                    "coverage",
                    "oxplow:cobertura",
                    "coverage.xml",
                    "test",
                )],
            );
            let now = Timestamp::now();
            let stream = Stream {
                id: StreamId::new(2),
                kind: StreamKind::Worktree,
                title: "w".into(),
                branch: "feature".into(),
                branch_ref: "refs/heads/feature".into(),
                branch_source: "main".into(),
                worktree_path: worktree.path().to_string_lossy().into_owned(),
                working_pane: String::new(),
                talking_pane: String::new(),
                working_session_id: String::new(),
                talking_session_id: String::new(),
                host: oxplow_domain::HostId::LOCAL,
                custom_prompt: None,
                created_at: now,
                updated_at: now,
                archived_at: None,
            };
            SqliteStreamStore::new(h.db.clone())
                .upsert(&stream)
                .await
                .unwrap();
            let thread = Thread {
                id: ThreadId::new(2),
                stream_id: stream.id,
                title: "w".into(),
                sort_index: 0,
                summary: String::new(),
                summary_updated_at: None,
                closed_at: None,
                custom_prompt: None,
                created_at: now,
                updated_at: now,
                archived_at: None,
                mark: None,
            };
            SqliteThreadStore::new(h.db.clone())
                .upsert(&thread)
                .await
                .unwrap();
            match h
                .service
                .sync_report_collector(
                    &thread.id,
                    oxplow_config::collectors::PROJECT_EXTENSION,
                    "tests.coverage",
                    &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
                    Some(TURN),
                )
                .await
            {
                Ok(ReportSync::Coverage(CoverageIngest::Stored { summary_pct, .. })) => {
                    assert!((summary_pct - 66.666).abs() < 0.01, "{summary_pct}")
                }
                other => panic!("{other:?}"),
            }
        }

        /// a run delivered after an edit landed can't know what it
        /// measured — its coverage is recorded, with no snapshot and so no
        /// diff rather than a wrong one.
        #[tokio::test]
        async fn a_run_delivered_after_an_edit_gets_no_diff() {
            let h = build(Some(COBERTURA_50PCT)).await;
            let cause = RunCause {
                event_id: "evt-before-the-edit".into(),
                seq: 0,
                anchors: in_turn(),
                // The run ended before the harness's edit landed.
                at: Timestamp::from_unix_ms(Timestamp::now().unix_ms() - 30_000),
                started: None,
            };
            h.service
                .on_shell_run(
                    &h.thread,
                    bash_payload("bun test", 0),
                    crate::collection::RunOrigin::Event(&cause),
                )
                .await
                .unwrap();
            let pinned: Vec<Option<i64>> =
                h.db.transaction(|tx| {
                    let mut stmt = tx
                        .prepare(
                            "SELECT snapshot_id FROM metric_capture WHERE producer = 'coverage'",
                        )
                        .map_err(oxplow_db::map_sql_err)?;
                    let rows = stmt
                        .query_map([], |r| r.get(0))
                        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
                        .map_err(oxplow_db::map_sql_err)?;
                    Ok(rows)
                })
                .await
                .unwrap();
            assert_eq!(pinned, vec![None], "recorded, unpinned");
            assert_eq!(diff_pct(&h).await, None);
        }

        /// every capture a tool event's run records carries that
        /// event's turn — coverage, analysis and the nudge alike, not only
        /// the test run.
        #[tokio::test]
        async fn coverage_analysis_and_nudge_captures_carry_the_tools_turn() {
            const ESLINT: &str = r#"[{"filePath":"src/a.ts","messages":[{"ruleId":"r","severity":2,"message":"m","line":1,"column":1}]}]"#;
            let h = build(Some(COBERTURA_50PCT)).await;
            std::fs::write(h.tmp.path().join("eslint.json"), ESLINT).unwrap();
            declare(
                &h,
                vec![
                    report_collector(
                        "tests.coverage",
                        "coverage",
                        "oxplow:cobertura",
                        "coverage.xml",
                        "test",
                    ),
                    report_collector(
                        "lint.eslint",
                        "analysis",
                        "oxplow:eslint",
                        "eslint.json",
                        "analysis",
                    ),
                ],
            );
            let thread = h.thread;
            let turn: i64 =
                h.db.transaction(move |tx| {
                    tx.execute(
                        "INSERT INTO agent_turn (thread_id, prompt, started_at)
                         VALUES (?1, 'go', '2026-01-01T00:00:00.000000Z')",
                        [thread.value()],
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                    Ok(tx.last_insert_rowid())
                })
                .await
                .unwrap();
            for (n, command) in ["bun test", "cargo clippy --workspace"]
                .into_iter()
                .enumerate()
            {
                let cause = RunCause {
                    event_id: format!("evt-tool-{n}"),
                    seq: n as i64,
                    anchors: oxplow_domain::Anchors {
                        turn_id: Some(turn),
                        ..Default::default()
                    },
                    at: Timestamp::now(),
                    started: None,
                };
                h.service
                    .on_shell_run(
                        &h.thread,
                        bash_payload(command, 0),
                        crate::collection::RunOrigin::Event(&cause),
                    )
                    .await
                    .unwrap();
            }
            // A nudge a tool event fires — every nudge goes through here.
            let cause = RunCause {
                event_id: "evt-nudge".into(),
                seq: 9,
                anchors: oxplow_domain::Anchors {
                    turn_id: Some(turn),
                    ..Default::default()
                },
                at: Timestamp::now(),
                started: None,
            };
            h.service
                .persist_nudge(
                    &h.thread,
                    crate::collection::Raised::agent("report-less-run", "m", "cmd"),
                    crate::collection::RunOrigin::Event(&cause),
                )
                .await;
            let by_producer: Vec<(String, Option<i64>)> =
                h.db.transaction(|tx| {
                    let mut stmt = tx
                        .prepare("SELECT producer, turn_id FROM metric_capture ORDER BY producer")
                        .map_err(oxplow_db::map_sql_err)?;
                    let rows = stmt
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
                        .map_err(oxplow_db::map_sql_err)?;
                    Ok(rows)
                })
                .await
                .unwrap();
            let producers: Vec<&str> = by_producer.iter().map(|(p, _)| p.as_str()).collect();
            for wanted in ["coverage", "lint.eslint", "nudges", "test-run"] {
                assert!(producers.contains(&wanted), "{wanted}: {by_producer:?}");
            }
            assert!(
                by_producer.iter().all(|(_, t)| *t == Some(turn)),
                "{by_producer:?}"
            );
        }

        /// `cargo llvm-cov` names files by absolute path. They're
        /// read repo-relative, so they diff against the snapshots and their
        /// facts name repo files; a file outside the project is dropped.
        #[tokio::test]
        async fn an_absolute_report_path_is_read_repo_relative() {
            let h = build(Some(COBERTURA_50PCT)).await;
            let root = h.tmp.path().to_string_lossy().into_owned();
            let absolute = COBERTURA_50PCT.replace(
                r#"filename="src/foo.rs""#,
                &format!(r#"filename="{root}/src/foo.rs""#),
            );
            let outside = r#"<class name="Dep" filename="/elsewhere/dep.rs"><lines>
    <line number="1" hits="1"/></lines></class>
</classes>"#;
            let absolute = absolute.replace("</classes>", outside);
            std::fs::write(h.tmp.path().join("coverage.xml"), absolute).unwrap();
            sync_coverage(&h).await;

            let pct = diff_pct(&h).await.expect("a diff");
            assert!((pct - 50.0).abs() < 1e-6, "got {pct}");
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let measure = facts.get_measure("oxplow.coverage").await.unwrap().unwrap();
            let refs: Vec<_> = facts
                .facts_for_measure(measure.id)
                .await
                .unwrap()
                .into_iter()
                .map(|f| f.subject)
                .collect();
            assert_eq!(
                refs,
                vec![Some("oxplow:oxplow/file?path=src/foo.rs".to_string())]
            );
        }

        /// a baseline whose bytes are gone (collected) can't be
        /// diffed — no row, not "every line changed".
        #[tokio::test]
        async fn an_expired_baseline_gives_no_diff() {
            let h = build(Some(COBERTURA_50PCT)).await;
            sync_coverage(&h).await;
            let keep = std::collections::HashSet::from([BlobStore::hash(NEW_FOO.as_bytes())]);
            BlobStore::new(h.tmp.path().join(".oxplow/snapshots"))
                .gc(&keep, std::time::SystemTime::now())
                .unwrap();
            assert_eq!(diff_pct(&h).await, None);
        }

        #[tokio::test]
        async fn a_coverage_report_mirrors_into_metric_substrate() {
            // git_init = true so a branch is present to capture.
            let h = build_full(Some(COBERTURA_50PCT), true).await;
            sync_coverage(&h).await;

            // The durable fact layer (the legacy sample write is
            // gone, T-E2): one `oxplow.coverage` fact for the report's single
            // file, carrying the covered/instrumented counts so a module/repo
            // roll-up re-derives Σcovered/Σinstrumented rather than averaging
            // percentages. The capture carries the observed spine.
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let measure = facts
                .get_measure("oxplow.coverage")
                .await
                .unwrap()
                .expect("coverage measure seeded by V43");
            let cov = facts.facts_for_measure(measure.id).await.unwrap();
            assert_eq!(cov.len(), 1, "one coverage fact per file");
            assert!(
                (cov[0].value - 66.666).abs() < 0.01,
                "value {}",
                cov[0].value
            );
            assert_eq!(cov[0].numerator, Some(2.0));
            assert_eq!(cov[0].denominator, Some(3.0));
            assert_eq!(cov[0].subject_kind.as_deref(), Some("oxplow/file"));
            assert!(
                cov[0]
                    .subject
                    .as_deref()
                    .unwrap()
                    .starts_with("oxplow:oxplow/file?"),
                "subject is file:<path>, got {:?}",
                cov[0].subject
            );
            assert!(cov[0].branch.is_some(), "fact inherits the capture branch");
            assert_eq!(cov[0].provenance, "observed");
            assert_eq!(cov[0].source, "coverage-report");
        }

        /// A report that names a file by its package's folder is about the
        /// file of the checkout that ends so, committed or new.
        #[tokio::test]
        async fn a_file_named_from_its_source_root_is_the_checkouts() {
            for committed in [true, false] {
                let report = COBERTURA_50PCT.replace("src/foo.rs", "com/acme/foo.rs");
                assert_ne!(report, COBERTURA_50PCT);
                let h = build_full(Some(&report), true).await;
                let dir = h.tmp.path().join("app/src/main/com/acme");
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("foo.rs"), "one\n").unwrap();
                if committed {
                    git_in(h.tmp.path(), &["add", "app"]);
                    git_commit(h.tmp.path(), "a");
                }
                sync_coverage(&h).await;
                let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
                let measure = facts.get_measure("oxplow.coverage").await.unwrap();
                let found = facts.facts_for_measure(measure.unwrap().id).await.unwrap();
                assert_eq!(found.len(), 1);
                let subject = found[0].subject.as_deref().unwrap();
                assert!(
                    subject.contains("app/src/main/com/acme/foo.rs"),
                    "{subject}"
                );
            }
        }

        #[tokio::test]
        async fn a_coverage_report_records_branch_and_function_facts() {
            // a report carrying branch (condition-coverage) + function
            // (methods) data lands per-file facts on oxplow.coverage.branch /
            // .function beside the line facts, num/den = hit/found so the headline
            // reads Σhit/Σfound. Branch 3/4 → 75%, function 1/2 → 50%.
            const COBERTURA_BF: &str = r#"<?xml version="1.0"?>
<coverage><packages><package name="p"><classes>
  <class name="Foo" filename="src/foo.rs">
    <methods>
      <method name="a" signature="()V" line-rate="1.0"/>
      <method name="b" signature="()V" line-rate="0.0"/>
    </methods>
    <lines>
      <line number="1" hits="3" branch="true" condition-coverage="100% (2/2)"/>
      <line number="2" hits="1" branch="true" condition-coverage="50% (1/2)"/>
      <line number="4" hits="0"/>
    </lines>
  </class>
</classes></package></packages></coverage>"#;
            let h = build_full(Some(COBERTURA_BF), true).await;
            sync_coverage(&h).await;

            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let bm = facts
                .get_measure("oxplow.coverage.branch")
                .await
                .unwrap()
                .expect("branch measure seeded by V68");
            let br = facts.facts_for_measure(bm.id).await.unwrap();
            assert_eq!(br.len(), 1, "one branch fact for the file");
            assert_eq!(br[0].numerator, Some(3.0));
            assert_eq!(br[0].denominator, Some(4.0));
            assert!(
                (br[0].value - 75.0).abs() < 0.01,
                "branch value {}",
                br[0].value
            );
            assert_eq!(br[0].subject_kind.as_deref(), Some("oxplow/file"));

            let fm = facts
                .get_measure("oxplow.coverage.function")
                .await
                .unwrap()
                .expect("function measure seeded by V68");
            let fnf = facts.facts_for_measure(fm.id).await.unwrap();
            assert_eq!(fnf.len(), 1, "one function fact for the file");
            assert_eq!(fnf[0].numerator, Some(1.0));
            assert_eq!(fnf[0].denominator, Some(2.0));
            assert!(
                (fnf[0].value - 50.0).abs() < 0.01,
                "function value {}",
                fnf[0].value
            );
        }

        #[tokio::test]
        async fn merged_coverage_reports_keep_branch_and_function_counts() {
            // the passive ride-along is the PRIMARY ingestion path, and
            // it merges per-file coverage from every fresh report. It used to
            // copy only the line sets, so branch/function counters arrived as 0
            // and observe_coverage's `*_found > 0` gate meant
            // oxplow.coverage.branch/.function never got a fact here — while the
            // by-hand sync path (which passes the parse straight through)
            // worked. Same report as
            // `a_coverage_report_records_branch_and_function_facts`: branch 3/4,
            // function 1/2.
            const COBERTURA_BF: &str = r#"<?xml version="1.0"?>
<coverage><packages><package name="p"><classes>
  <class name="Foo" filename="src/foo.rs">
    <methods>
      <method name="a" signature="()V" line-rate="1.0"/>
      <method name="b" signature="()V" line-rate="0.0"/>
    </methods>
    <lines>
      <line number="1" hits="3" branch="true" condition-coverage="100% (2/2)"/>
      <line number="2" hits="1" branch="true" condition-coverage="50% (1/2)"/>
      <line number="4" hits="0"/>
    </lines>
  </class>
</classes></package></packages></coverage>"#;
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("cov.xml"), COBERTURA_BF).unwrap();
            declare(
                &h,
                vec![report_collector(
                    "r0",
                    "coverage",
                    "oxplow:cobertura",
                    "cov.xml",
                    "test",
                )],
            );
            // Floor at the epoch so the just-written report is always fresh
            // (same approach as the merged-test-report tests).
            let (merged, _errors) = {
                let reads = run_reads(&h, RunKind::Test).await;
                (
                    reads.coverage().map(|(r, s)| (r.clone(), s)),
                    reads.coverage_errors.clone(),
                )
            };
            let (report, _source) = merged.expect("fresh cobertura report should merge");
            let fc = report
                .files
                .get("src/foo.rs")
                .expect("src/foo.rs in the merged report");

            assert_eq!(
                fc.branches_found, 4,
                "branch denominator survives the merge"
            );
            assert_eq!(fc.branches_hit, 3, "branch numerator survives the merge");
            assert_eq!(
                fc.functions_found, 2,
                "function denominator survives the merge"
            );
            assert_eq!(fc.functions_hit, 1, "function numerator survives the merge");
        }

        /// coverage.py and coverlet write a class's `filename` relative to
        /// the report's `<source>`: the file is read from there.
        #[tokio::test]
        async fn a_cobertura_filename_is_read_from_its_source() {
            let h = build(None).await;
            let src = h.tmp.path().join("mypkg");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(src.join("core.py"), "").unwrap();
            let report = format!(
                r#"<?xml version="1.0"?>
<coverage><sources><source>{}</source></sources>
<packages><package name="p"><classes>
  <class name="core" filename="core.py">
    <lines><line number="1" hits="1"/></lines>
  </class>
</classes></package></packages></coverage>"#,
                src.display()
            );
            std::fs::write(h.tmp.path().join("cov.xml"), report).unwrap();
            declare(
                &h,
                vec![report_collector(
                    "r0",
                    "coverage",
                    "oxplow:cobertura",
                    "cov.xml",
                    "test",
                )],
            );
            let reads = run_reads(&h, RunKind::Test).await;
            let (report, _) = reads.coverage().expect("the report merges");
            let files: Vec<&String> = report.files.keys().collect();
            assert_eq!(files, vec!["mypkg/core.py"]);
        }

        /// A coverage report that fails beside one that parses is no less
        /// lost: it leaves a failed capture, and the run says it couldn't
        /// read it.
        #[tokio::test]
        async fn a_coverage_report_that_fails_beside_one_that_parses_leaves_a_failed_capture() {
            const GOOD: &str = r#"<?xml version="1.0"?>
<coverage><packages><package name="p"><classes>
  <class name="Foo" filename="src/foo.rs"><lines><line number="1" hits="1"/></lines></class>
</classes></package></packages></coverage>"#;
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("good.xml"), GOOD).unwrap();
            std::fs::write(h.tmp.path().join("bad.xml"), "<coverage this is not xml").unwrap();
            declare(
                &h,
                vec![
                    report_collector("good", "coverage", "oxplow:cobertura", "good.xml", "test"),
                    report_collector("bad", "coverage", "oxplow:cobertura", "bad.xml", "test"),
                ],
            );
            let msg = h
                .service
                .on_shell_run(
                    &h.thread,
                    bash_payload("bun test", 0),
                    crate::collection::RunOrigin::Command { turn: Some(TURN) },
                )
                .await
                .unwrap()
                .expect("a nudge naming what couldn't be read");
            assert!(msg.contains("bad"), "{msg}");
            let failed: i64 =
                h.db.transaction(|tx| {
                    tx.query_row(
                        "SELECT count(*) FROM metric_capture \
                         WHERE producer = 'coverage' AND status = 'failed'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap();
            assert_eq!(failed, 1);
        }

        #[tokio::test]
        async fn merged_coverage_reports_sum_counts() {
            // Two reports covering the same file (a polyglot repo reporting from
            // more than one toolchain, which 0.5 explicitly supports) must SUM
            // their branch/function counters, matching how the line sets union.
            const A: &str = r#"<?xml version="1.0"?>
<coverage><packages><package name="p"><classes>
  <class name="Foo" filename="src/foo.rs">
    <methods><method name="a" signature="()V" line-rate="1.0"/></methods>
    <lines><line number="1" hits="1" branch="true" condition-coverage="50% (1/2)"/></lines>
  </class>
</classes></package></packages></coverage>"#;
            const B: &str = r#"<?xml version="1.0"?>
<coverage><packages><package name="p"><classes>
  <class name="Foo" filename="src/foo.rs">
    <methods><method name="b" signature="()V" line-rate="0.0"/></methods>
    <lines><line number="2" hits="0" branch="true" condition-coverage="0% (0/2)"/></lines>
  </class>
</classes></package></packages></coverage>"#;
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("a.xml"), A).unwrap();
            std::fs::write(h.tmp.path().join("b.xml"), B).unwrap();
            declare(
                &h,
                vec![
                    report_collector("r0", "coverage", "oxplow:cobertura", "a.xml", "test"),
                    report_collector("r1", "coverage", "oxplow:cobertura", "b.xml", "test"),
                ],
            );
            let (merged, _errors) = {
                let reads = run_reads(&h, RunKind::Test).await;
                (
                    reads.coverage().map(|(r, s)| (r.clone(), s)),
                    reads.coverage_errors.clone(),
                )
            };
            let (report, _source) = merged.expect("both reports should merge");
            let fc = report.files.get("src/foo.rs").expect("merged file");

            assert_eq!(fc.branches_found, 4, "2 + 2");
            assert_eq!(fc.branches_hit, 1, "1 + 0");
            assert_eq!(fc.functions_found, 2, "1 + 1");
            assert_eq!(fc.functions_hit, 1, "1 + 0");
            assert_eq!(fc.instrumented.len(), 2, "line sets still union");
        }

        #[tokio::test]
        async fn coverage_parse_failure_records_a_failed_capture() {
            // a FRESH but malformed coverage report used to vanish with
            // only a tty warn — the run's coverage just never existed. Now the
            // miss is durable: a facts-empty `status=failed` coverage capture
            // (the gauge-failure convention) lands in the substrate.
            let h = build(Some("<coverage this is not xml")).await;
            let out = h
                .service
                .on_shell_run(
                    &h.thread,
                    bash_payload("bun test --watch false", 0),
                    crate::collection::RunOrigin::Command { turn: Some(TURN) },
                )
                .await
                .unwrap();
            // The failure is recorded, not returned — the hook never fails.
            // (A nudge may still fire for the report-less run; either is fine.)
            let _ = out;
            let caps = oxplow_db::SqliteFactStore::new(h.db.clone())
                .captures_in_window_by_trigger(
                    h.thread.value(),
                    "on-report",
                    Timestamp::from_unix_ms(0),
                    None,
                )
                .await
                .unwrap();
            let failed: Vec<_> = caps
                .iter()
                .filter(|c| c.producer == "coverage" && c.status == "failed")
                .collect();
            assert_eq!(failed.len(), 1, "one failed coverage capture: {caps:?}");
            assert!(
                !failed[0].error.as_deref().unwrap_or_default().is_empty(),
                "carries the parse error"
            );
        }

        #[derive(serde::Deserialize)]
        struct DiffCovPayload {
            files: Vec<DiffCovFile>,
            base: String,
            measured: String,
            capture: i64,
        }
        #[derive(serde::Deserialize)]
        struct DiffCovFile {
            path: String,
            #[serde(rename = "uncoveredChangedLines")]
            uncovered: Vec<u32>,
        }

        #[tokio::test]
        async fn a_recorded_test_run_is_its_turns() {
            let h = build(None).await;
            let id = h
                .service
                .record_test_run(
                    &h.thread,
                    "cargo test --workspace",
                    Some(0),
                    Some(1200),
                    Some(5),
                    Some(0),
                    Some(5),
                    "observed",
                    "post-tool-bash",
                    None,
                    Some(TURN),
                )
                .await
                .unwrap();
            assert!(id.is_some());
            let rows = h.service.observations(&h.window(), Some("test-run")).await;
            assert_eq!(rows.len(), 1);
            assert!(rows[0]
                .payload_json
                .as_deref()
                .unwrap()
                .contains("cargo test"));
        }

        /// The `test.run.recorded` events logged so far.
        async fn run_events(h: &Harness) -> Vec<oxplow_domain::StoredEvent> {
            h.db.transaction(|tx| oxplow_db::event_log_store::read_after_tx(tx, 0, 500))
                .await
                .unwrap()
                .into_iter()
                .filter(|e| e.envelope.event_type == "test.run.recorded")
                .collect()
        }

        /// The coverage captures recorded so far, with their turn.
        async fn coverage_captures(h: &Harness) -> Vec<Option<i64>> {
            h.db.transaction(|tx| {
                let mut st = tx
                    .prepare("SELECT turn_id FROM metric_capture WHERE producer = 'coverage' ORDER BY id")
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = st
                    .query_map([], |r| r.get(0))
                    .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
                    .map_err(oxplow_db::map_sql_err)?;
                Ok(rows)
            })
            .await
            .unwrap()
        }

        /// a run reported any way but the agent's own shell command
        /// (`oxplow.test.record_run`, a by-hand sync) has its coverage read from its
        /// `test.run.recorded` — the coverage collectors whose report it
        /// wrote — in the run's turn. A run the collection reactor
        /// saw read its reports already: its event reads nothing more.
        #[tokio::test]
        async fn a_recorded_runs_coverage_is_read_from_its_event() {
            let h = build(Some(COBERTURA_50PCT)).await;
            h.service
                .record_test_run(
                    &h.thread,
                    "make test",
                    Some(0),
                    Some(1200),
                    Some(5),
                    Some(0),
                    Some(5),
                    "asserted",
                    "mcp",
                    None,
                    Some(TURN),
                )
                .await
                .unwrap();
            assert_eq!(coverage_captures(&h).await, Vec::<Option<i64>>::new());
            let [event] = run_events(&h).await.try_into().expect("one run event");
            h.service.on_test_run_recorded(&event).await.unwrap();
            assert_eq!(coverage_captures(&h).await, vec![Some(TURN)]);

            // A tool run's event: its reports were read with it.
            let cause = RunCause {
                event_id: "evt-tool".into(),
                seq: 1,
                anchors: in_turn(),
                at: Timestamp::now(),
                started: None,
            };
            h.service
                .on_shell_run(
                    &h.thread,
                    bash_payload("bun test", 0),
                    crate::collection::RunOrigin::Event(&cause),
                )
                .await
                .unwrap();
            let tool_run = run_events(&h).await.pop().unwrap();
            let before = coverage_captures(&h).await.len();
            h.service.on_test_run_recorded(&tool_run).await.unwrap();
            assert_eq!(coverage_captures(&h).await.len(), before);
        }

        /// A run reported with no start reads only a coverage report written
        /// since the thread's last coverage was read: an earlier run's report,
        /// still on disk, is not this run's.
        #[tokio::test]
        async fn a_recorded_run_does_not_reread_an_earlier_runs_coverage() {
            let h = build(Some(COBERTURA_50PCT)).await;
            let cause = RunCause {
                event_id: "evt-tool".into(),
                seq: 1,
                anchors: in_turn(),
                at: Timestamp::now(),
                started: None,
            };
            h.service
                .on_shell_run(
                    &h.thread,
                    bash_payload("bun test", 0),
                    crate::collection::RunOrigin::Event(&cause),
                )
                .await
                .unwrap();
            assert_eq!(coverage_captures(&h).await.len(), 1);
            let record = || async {
                h.service
                    .record_test_run(
                        &h.thread,
                        "make test",
                        Some(0),
                        Some(1200),
                        Some(5),
                        Some(0),
                        Some(5),
                        "asserted",
                        "mcp",
                        None,
                        Some(TURN),
                    )
                    .await
                    .unwrap();
                let event = run_events(&h).await.pop().unwrap();
                h.service.on_test_run_recorded(&event).await.unwrap();
            };
            // The agent edits on (a new snapshot), then reports a run that
            // wrote no report.
            let foo = h.tmp.path().join("src/foo.rs");
            std::fs::write(&foo, "edited\n").unwrap();
            h.capture
                .mark_dirty(foo, oxplow_fs_watch::WatchEventKind::Other);
            h.capture
                .request_snapshot(oxplow_domain::snapshot::SnapshotTrigger::TurnEnd)
                .await
                .unwrap();
            record().await;
            assert_eq!(
                coverage_captures(&h).await.len(),
                1,
                "the old report is not read again"
            );

            // A report the run did write is read.
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let report = std::fs::read_dir(h.tmp.path())
                .unwrap()
                .filter_map(Result::ok)
                .map(|e| e.path())
                .find(|p| p.extension().is_some_and(|x| x == "xml"))
                .expect("the coverage report");
            std::fs::write(&report, COBERTURA_50PCT).unwrap();
            record().await;
            assert_eq!(coverage_captures(&h).await.len(), 2);
        }

        /// What a run with no start has read is kept per report: another
        /// collector's capture since doesn't make a report it never read
        /// stale.
        #[tokio::test]
        async fn a_report_no_run_read_is_read_after_another_collectors_capture() {
            let h = build(None).await;
            declare(
                &h,
                vec![
                    report_collector("ra", "coverage", "oxplow:cobertura", "a.xml", "test"),
                    report_collector("rb", "coverage", "oxplow:cobertura", "b.xml", "test"),
                ],
            );
            std::fs::write(h.tmp.path().join("b.xml"), COBERTURA_50PCT).unwrap();
            let cause = RunCause {
                event_id: "evt-tool".into(),
                seq: 1,
                anchors: in_turn(),
                at: Timestamp::now(),
                started: None,
            };
            h.service
                .on_shell_run(
                    &h.thread,
                    bash_payload("bun test", 0),
                    crate::collection::RunOrigin::Event(&cause),
                )
                .await
                .unwrap();
            assert_eq!(coverage_captures(&h).await.len(), 1);
            // A run the reactor didn't see wrote a.xml a minute before (its
            // own numbers: the same ones at the same take are one capture).
            let a = h.tmp.path().join("a.xml");
            std::fs::write(
                &a,
                COBERTURA_50PCT.replace(r#"number="4" hits="0""#, r#"number="4" hits="2""#),
            )
            .unwrap();
            std::fs::File::options()
                .write(true)
                .open(&a)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60))
                .unwrap();
            h.service
                .record_test_run(
                    &h.thread,
                    "make test-ts",
                    Some(0),
                    Some(1200),
                    Some(5),
                    Some(0),
                    Some(5),
                    "asserted",
                    "mcp",
                    None,
                    Some(TURN),
                )
                .await
                .unwrap();
            let event = run_events(&h).await.pop().unwrap();
            h.service.on_test_run_recorded(&event).await.unwrap();
            assert_eq!(coverage_captures(&h).await.len(), 2, "a.xml is read");
        }

        #[tokio::test]
        async fn record_test_run_mirrors_counts_into_metric_substrate() {
            let h = build(None).await;
            h.service
                .record_test_run(
                    &h.thread,
                    "cargo test --workspace",
                    Some(0),
                    Some(1200),
                    Some(5),
                    Some(1),
                    Some(6),
                    "observed",
                    "post-tool-bash",
                    None,
                    Some(TURN),
                )
                .await
                .unwrap();
            // The run CAPTURE carries the counts in its detail envelope (T-E2:
            // the legacy count samples are gone; asserted counts also become
            // status-sliced facts — see asserted_counts_without_report_…).
            let caps = oxplow_db::SqliteFactStore::new(h.db.clone())
                .captures_in_window_by_trigger(
                    h.thread.value(),
                    "on-report",
                    Timestamp::from_unix_ms(0),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(caps.len(), 1, "one run capture");
            assert_eq!(caps[0].provenance, "observed");
            // Stamped with the stream's current snapshot (the code state) so the
            // panel can group runs into exact iterations.
            assert!(
                caps[0].snapshot_id.is_some(),
                "the run capture carries the stream's current snapshot"
            );
            let envelope: serde_json::Value =
                serde_json::from_str(caps[0].detail_json.as_deref().unwrap()).unwrap();
            assert_eq!(envelope["kind"], "test-detail");
            assert_eq!(envelope["payload"]["passed"], 5);
            assert_eq!(envelope["payload"]["failed"], 1);
            assert_eq!(envelope["payload"]["total"], 6);
        }

        #[tokio::test]
        async fn report_less_test_run_records_a_run_capture_but_not_a_tests_zero() {
            // A report-less, count-less run (a bare `cargo test` the hook saw) is
            // a run RECORD, not a measurement — it must not read as "suite ran,
            // found 0 tests" and zero the semi-additive oxplow.tests.* timeline
            // via the zero-fill.
            use oxplow_coverage::{TestCase, TestReport, TestStatus, TestSuite};
            let h = build(None).await;
            let report = TestReport {
                suites: vec![TestSuite {
                    name: "s".into(),
                    cases: vec![TestCase {
                        classname: "m".into(),
                        name: "t1".into(),
                        status: TestStatus::Passed,
                        time_ms: None,
                        message: None,
                    }],
                }],
            };
            h.service
                .record_test_run(
                    &h.thread,
                    "bun run test:collect",
                    Some(0),
                    None,
                    None,
                    None,
                    None,
                    "observed",
                    "post-tool-bash",
                    Some(&report),
                    Some(TURN),
                )
                .await
                .unwrap();
            h.service
                .record_test_run(
                    &h.thread,
                    "cargo test",
                    Some(0),
                    None,
                    None,
                    None,
                    None,
                    "observed",
                    "post-tool-bash",
                    None,
                    Some(TURN),
                )
                .await
                .unwrap();

            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let engine = crate::metric_engine::MetricEngine::new(facts.clone());
            let series = engine
                .series(
                    "oxplow.test_case",
                    crate::metric_engine::Aggregation::Count,
                    &Default::default(),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(
                series.iter().map(|p| p.value).collect::<Vec<_>>(),
                vec![1.0],
                "the report-less run must not splice a value-0 point"
            );
            // The run record itself survives for the request's analysis.
            let caps = h.turn_captures(TURN).await;
            let test_caps: Vec<_> = caps
                .iter()
                .filter(|c| {
                    c.detail_json
                        .as_deref()
                        .is_some_and(|d| d.contains("test-detail"))
                })
                .collect();
            assert_eq!(test_caps.len(), 2, "both runs recorded as captures");
        }

        #[tokio::test]
        async fn asserted_counts_without_report_become_status_sliced_facts() {
            // The MCP record_test_run path (a sub-agent's run): no report, but
            // real pass/fail counts — they must land as status-sliced facts so
            // the oxplow.tests.* specs read them, not ride only detail_json.
            let h = build(None).await;
            h.service
                .record_test_run(
                    &h.thread,
                    "cargo test -p sub",
                    None,
                    None,
                    Some(2),
                    Some(1),
                    Some(4),
                    "asserted",
                    "agent",
                    None,
                    Some(TURN),
                )
                .await
                .unwrap();
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let engine = crate::metric_engine::MetricEngine::new(facts.clone());
            let total = engine
                .series(
                    "oxplow.test_case",
                    crate::metric_engine::Aggregation::Count,
                    &Default::default(),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(
                total.last().map(|p| p.value),
                Some(4.0),
                "2 passed + 1 failed + 1 skipped (total 4)"
            );
            let failed = engine
                .series(
                    "oxplow.test_case",
                    crate::metric_engine::Aggregation::Count,
                    &crate::metric_engine::FactFilter {
                        dim_eq: Some(("oxplow.status".into(), "failed".into())),
                        ..Default::default()
                    },
                    None,
                )
                .await
                .unwrap();
            assert_eq!(failed.last().map(|p| p.value), Some(1.0));
        }

        #[tokio::test]
        async fn test_run_capture_stamps_the_commit_it_tested() {
            // a test result is about a CODE STATE, not a branch name, so
            // the run capture must record which commit HEAD was at when it
            // ran, which joins it to git's history — and it is NOT
            // backfillable: which commit a past run tested is unrecoverable.
            // Gauge captures got this for free via the snapshot-driven
            // `CollectorRunContext`; test runs went unstamped for 125 captures.
            let h = build_full(None, true).await;
            h.service
                .record_test_run(
                    &h.thread,
                    "cargo test --workspace",
                    Some(0),
                    None,
                    Some(3),
                    Some(0),
                    Some(3),
                    "observed",
                    "post-tool-bash",
                    None,
                    Some(TURN),
                )
                .await
                .unwrap();
            let caps = oxplow_db::SqliteFactStore::new(h.db.clone())
                .captures_in_window_by_trigger(
                    h.thread.value(),
                    "on-report",
                    Timestamp::from_unix_ms(0),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(caps.len(), 1, "one run capture");
            assert!(
                caps[0]
                    .closest_vcs_rev
                    .as_deref()
                    .is_some_and(|v| !v.is_empty()),
                "the run capture must carry the commit it tested, got {:?}",
                caps[0].closest_vcs_rev
            );
        }

        #[tokio::test]
        async fn record_test_run_returns_the_real_capture_id() {
            // The returned id is the capture id (the run identity the ledger
            // claims, T-E1) — not a placeholder 0.
            let h = build(None).await;
            let id = h
                .service
                .record_test_run(
                    &h.thread,
                    "cargo test --workspace",
                    Some(0),
                    None,
                    Some(3),
                    Some(0),
                    Some(3),
                    "observed",
                    "post-tool-bash",
                    None,
                    Some(TURN),
                )
                .await
                .unwrap()
                .expect("a capture was recorded");
            let caps = h.turn_captures(TURN).await;
            assert!(
                caps.iter().any(|c| c.id == id),
                "returned id {id} must be the recorded capture's id ({:?})",
                caps.iter().map(|c| c.id).collect::<Vec<_>>()
            );
        }

        #[tokio::test]
        async fn record_test_run_writes_test_detail_finding_to_substrate() {
            // the suite/case tree is kept verbatim on the substrate as a
            // `test-detail` finding so a page renders off the model.
            use oxplow_coverage::{TestCase, TestReport, TestStatus, TestSuite};
            let h = build(None).await;
            let report = TestReport {
                suites: vec![TestSuite {
                    name: "oxplow-app".into(),
                    cases: vec![
                        TestCase {
                            classname: "mod".into(),
                            name: "t1".into(),
                            status: TestStatus::Passed,
                            time_ms: Some(3),
                            message: None,
                        },
                        TestCase {
                            classname: "mod".into(),
                            name: "t2".into(),
                            status: TestStatus::Failed,
                            time_ms: None,
                            message: None,
                        },
                    ],
                }],
            };
            h.service
                .record_test_run(
                    &h.thread,
                    "cargo test",
                    Some(0),
                    None,
                    None,
                    None,
                    None,
                    "observed",
                    "post-tool-bash",
                    Some(&report),
                    Some(TURN),
                )
                .await
                .unwrap();
            // The suite/case tree rides verbatim in the run CAPTURE's detail
            // envelope (T-E1/T-E2 — the legacy test-detail finding is gone).
            let caps = oxplow_db::SqliteFactStore::new(h.db.clone())
                .captures_in_window_by_trigger(
                    h.thread.value(),
                    "on-report",
                    Timestamp::from_unix_ms(0),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(caps.len(), 1);
            let envelope: serde_json::Value =
                serde_json::from_str(caps[0].detail_json.as_deref().unwrap()).unwrap();
            assert_eq!(envelope["kind"], "test-detail");
            let payload = &envelope["payload"];
            assert_eq!(payload["suites"][0]["name"], "oxplow-app");
            assert_eq!(payload["suites"][0]["cases"][1]["status"], "failed");

            // The durable fact layer: one `oxplow.test_case` fact
            // per case, status carried as the `oxplow.status` dim so Count()
            // sliced by status reconstructs the passed/failed headline.
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let measure = facts
                .get_measure("oxplow.test_case")
                .await
                .unwrap()
                .expect("test_case measure seeded by V43");
            let cases = facts.facts_for_measure(measure.id).await.unwrap();
            assert_eq!(cases.len(), 2, "one fact per test case");
            assert!(cases.iter().all(|f| f.value == 1.0));
            let status_of = |sref: &str| -> String {
                cases
                    .iter()
                    .find(|f| f.subject.as_deref() == Some(sref))
                    .and_then(|f| f.dims_json.as_deref())
                    .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
                    .and_then(|v| v["oxplow.status"].as_str().map(String::from))
                    .unwrap_or_default()
            };
            assert_eq!(status_of("oxplow:oxplow/test?class=mod&name=t1"), "passed");
            assert_eq!(status_of("oxplow:oxplow/test?class=mod&name=t2"), "failed");

            // Keystone (T-B): the producer test specs re-aggregate these facts to
            // the baked counts through the engine — Count(oxplow.test_case) sliced
            // by status. The read-flip then serves them from the engine.
            for spec in crate::test_fixtures::foundation_producer_specs() {
                facts.upsert_spec(spec).await.unwrap();
            }
            let engine = crate::metric_engine::MetricEngine::new(facts.clone());
            for (key, expected) in [
                ("oxplow.tests.passed", 1.0),
                ("oxplow.tests.failed", 1.0),
                ("oxplow.tests.total", 2.0),
            ] {
                let spec = facts.get_spec(key).await.unwrap().unwrap();
                assert_eq!(
                    engine.headline_for_spec(&spec).await.unwrap(),
                    Some(expected),
                    "{key}: Count(oxplow.test_case) by status == baked count",
                );
            }
        }

        #[tokio::test]
        async fn test_headlines_report_the_latest_run_not_a_lifetime_sum() {
            // tsk42: `oxplow.test_case` is a SNAPSHOT of the suite state (a new
            // run replaces the previous one — semi-additive), so the tests.total
            // headline is the LATEST run's count, never the sum of every run
            // ever ("run a 100-test suite 10 times" must read 100, not 1000).
            use oxplow_coverage::{TestCase, TestReport, TestStatus, TestSuite};
            let h = build(None).await;
            let case = |name: &str, status: TestStatus| TestCase {
                classname: "mod".into(),
                name: name.into(),
                status,
                time_ms: None,
                message: None,
            };
            let report = |cases: Vec<TestCase>| TestReport {
                suites: vec![TestSuite {
                    name: "oxplow-app".into(),
                    cases,
                }],
            };
            for r in [
                report(vec![
                    case("t1", TestStatus::Passed),
                    case("t2", TestStatus::Passed),
                ]),
                report(vec![
                    case("t1", TestStatus::Passed),
                    case("t2", TestStatus::Failed),
                    case("t3", TestStatus::Passed),
                ]),
            ] {
                h.service
                    .record_test_run(
                        &h.thread,
                        "cargo test",
                        Some(0),
                        None,
                        None,
                        None,
                        None,
                        "observed",
                        "post-tool-bash",
                        Some(&r),
                        Some(TURN),
                    )
                    .await
                    .unwrap();
            }

            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            for spec in crate::test_fixtures::foundation_producer_specs() {
                facts.upsert_spec(spec).await.unwrap();
            }
            let engine = crate::metric_engine::MetricEngine::new(facts.clone());
            for (key, expected) in [
                ("oxplow.tests.total", 3.0),
                ("oxplow.tests.passed", 2.0),
                ("oxplow.tests.failed", 1.0),
            ] {
                let spec = facts.get_spec(key).await.unwrap().unwrap();
                assert_eq!(
                    engine.headline_for_spec(&spec).await.unwrap(),
                    Some(expected),
                    "{key}: headline is the latest run's count, not a lifetime sum",
                );
            }
        }

        #[tokio::test]
        async fn record_test_run_stamps_test_case_capture_with_its_turn() {
            // the on-report test producer stamps its fact-capture with
            // the turn the run was made in, so the T-D fact-attribution read
            // (`Members::Turns`) attributes the test facts.
            use oxplow_coverage::{TestCase, TestReport, TestStatus, TestSuite};
            let h = build(None).await;
            let report = TestReport {
                suites: vec![TestSuite {
                    name: "oxplow-app".into(),
                    cases: vec![TestCase {
                        classname: "mod".into(),
                        name: "t1".into(),
                        status: TestStatus::Passed,
                        time_ms: Some(3),
                        message: None,
                    }],
                }],
            };
            h.service
                .record_test_run(
                    &h.thread,
                    "cargo test",
                    Some(0),
                    None,
                    None,
                    None,
                    None,
                    "observed",
                    "post-tool-bash",
                    Some(&report),
                    Some(TURN),
                )
                .await
                .unwrap();

            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let caps = h.turn_captures(TURN).await;
            let test_cap = caps
                .iter()
                .find(|c| c.producer == "tests")
                .expect("the test capture is attributed to its turn");
            assert_eq!(test_cap.turn_id, Some(TURN));
            // Its facts are reachable through the fact-attribution read.
            let measure = facts
                .get_measure("oxplow.test_case")
                .await
                .unwrap()
                .unwrap();
            let scoped = facts
                .facts_for_captures(measure.id, vec![test_cap.id])
                .await
                .unwrap();
            assert_eq!(scoped.len(), 1, "the one test case, attributed to the turn");
        }

        #[tokio::test]
        async fn observations_reconstruct_the_panel_shape() {
            // a window's observation rows are reconstructed from the
            // substrate (its captures + their detail payload).
            use oxplow_coverage::{TestCase, TestReport, TestStatus, TestSuite};
            let h = build(None).await;
            let report = TestReport {
                suites: vec![TestSuite {
                    name: "s".into(),
                    cases: vec![TestCase {
                        classname: "c".into(),
                        name: "t1".into(),
                        status: TestStatus::Passed,
                        time_ms: None,
                        message: None,
                    }],
                }],
            };
            h.service
                .record_test_run(
                    &h.thread,
                    "cargo test",
                    Some(0),
                    None,
                    None,
                    None,
                    None,
                    "observed",
                    "post-tool-bash",
                    Some(&report),
                    Some(TURN),
                )
                .await
                .unwrap();
            let obs = h.service.observations(&h.window(), Some("test-run")).await;
            assert_eq!(obs.len(), 1, "one test-run row reconstructed");
            assert_eq!(obs[0].kind, "test-run");
            assert_eq!(obs[0].provenance, "observed");
            assert!(
                obs[0]
                    .payload_json
                    .as_deref()
                    .unwrap()
                    .contains("\"suites\""),
                "carries the suite/case tree from the substrate"
            );
            // Filtering by a different kind yields nothing.
            assert!(h
                .service
                .observations(&h.window(), Some("diff-coverage"))
                .await
                .is_empty());
        }

        /// a window's runs come oldest first, as `seq` numbers them
        /// and every reader takes the highest `seq` as the latest. A red run
        /// then a green one reads green last.
        #[tokio::test]
        async fn observations_come_oldest_first() {
            use oxplow_coverage::{TestCase, TestReport, TestStatus, TestSuite};
            let h = build(None).await;
            let report = |status| TestReport {
                suites: vec![TestSuite {
                    name: "s".into(),
                    cases: vec![TestCase {
                        classname: "c".into(),
                        name: "t1".into(),
                        status,
                        time_ms: None,
                        message: None,
                    }],
                }],
            };
            for (status, exit) in [(TestStatus::Failed, 1), (TestStatus::Passed, 0)] {
                h.service
                    .record_test_run(
                        &h.thread,
                        "cargo test",
                        Some(exit),
                        None,
                        None,
                        None,
                        None,
                        "observed",
                        "post-tool-bash",
                        Some(&report(status)),
                        Some(TURN),
                    )
                    .await
                    .unwrap();
            }
            let failed: Vec<i64> = h
                .service
                .observations(&h.window(), Some("test-run"))
                .await
                .iter()
                .map(|o| {
                    let p: serde_json::Value =
                        serde_json::from_str(o.payload_json.as_deref().unwrap()).unwrap();
                    p["failed"].as_i64().unwrap()
                })
                .collect();
            assert_eq!(failed, vec![1, 0], "the red run, then the green one");
        }

        // ---- metric_deltas -------------------------------

        /// A per-file code-gauge SPEC (category custom → the `File` family) over a
        /// fresh measure, `sum` within a capture (per-file counts total the tree),
        /// semi-additive over time. Returns `(measure_id, fact_store)`; record its
        /// captures with [`seed_gauge_capture`].
        async fn seed_file_gauge(
            h: &Harness,
            key: &str,
            direction: &str,
            target: Option<f64>,
        ) -> (i64, oxplow_db::SqliteFactStore) {
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let measure_key = format!("{key}.m");
            // Production parity: the built-in code gauges seed a
            // path-grain measure (`subject_kind: file`) + a `static-quality`
            // spec — the classifier must still route them to the File family
            // (their snapshot-scan captures are never turn-stamped).
            let mut nm = oxplow_db::NewMeasure::new(&measure_key, key);
            nm.subject_kind = Some("file".into());
            let m = facts.upsert_measure(nm).await.unwrap();
            let mut s = oxplow_db::NewMetricSpec::base(key, key, &measure_key, "sum");
            s.unit = Some("count".into());
            s.direction = direction.into();
            s.display_kind = "findings".into();
            s.category = Some("static-quality".into());
            s.target = target;
            facts.upsert_spec(s).await.unwrap();
            (m, facts)
        }

        /// Record one gauge CAPTURE at `at` with sparse `oxplow:oxplow/file?path=<path>` facts (a file
        /// absent from a capture reads as 0), mimicking a snapshot scan. Gauge
        /// captures are NOT turn-stamped — the `File` family reads them by the window's
        /// files × time. Returns the capture id.
        async fn seed_gauge_capture(
            facts: &oxplow_db::SqliteFactStore,
            measure_id: i64,
            at: Timestamp,
            per_file: &[(&str, f64)],
        ) -> i64 {
            seed_gauge_capture_in_stream(facts, measure_id, 1, at, per_file).await
        }

        /// [`seed_gauge_capture`] against an explicit stream — the cross-worktree
        /// pollution fixture.
        async fn seed_gauge_capture_in_stream(
            facts: &oxplow_db::SqliteFactStore,
            measure_id: i64,
            stream: i64,
            at: Timestamp,
            per_file: &[(&str, f64)],
        ) -> i64 {
            let mut cap = oxplow_db::NewMetricCapture::done(stream, "test.gauge", "test");
            cap.captured_at = Some(at);
            let rows: Vec<oxplow_db::NewFact> = per_file
                .iter()
                .map(|(path, v)| oxplow_db::NewFact {
                    subject: Some(oxplow_domain::uri::build::file_uri(path)),
                    path: Some((*path).into()),
                    ..oxplow_db::NewFact::new(measure_id, *v)
                })
                .collect();
            facts.record_facts(cap, rows).await.unwrap()
        }

        /// The window changed `path`.
        async fn claim(h: &Harness, path: &str) {
            h.files.lock().unwrap().push(path.to_string());
        }

        /// The window's own captures key a spec's memo only where its producers
        /// wrote them: an agent's token report lands every few seconds,
        /// stamped with the running turn, and must not recompute the specs of
        /// other measures (the File family reloads whole capture histories).
        #[tokio::test]
        async fn a_turn_stamped_capture_recomputes_only_its_producers_specs() {
            let h = build(None).await;
            let turn = TURN;
            let start = h.started_at;
            let before = Timestamp::from_unix_ms(start.unix_ms() - 60_000);
            let after = Timestamp::from_unix_ms(start.unix_ms() + 60_000);
            let (m, facts) =
                seed_file_gauge(&h, "oxplow.rust.unsafe_blocks", "lower-better", Some(0.0)).await;
            claim(&h, "src/a.rs").await;
            seed_gauge_capture(&facts, m, before, &[("src/a.rs", 2.0)]).await;
            seed_gauge_capture(&facts, m, after, &[("src/a.rs", 3.0)]).await;
            let computed = |svc: &CollectionService| {
                svc.computed_deltas()
                    .iter()
                    .filter(|k| *k == "oxplow.rust.unsafe_blocks")
                    .count()
            };
            h.service.metric_deltas(&h.window()).await;
            assert_eq!(computed(&h.service), 1);
            // A token report from another producer, stamped to this turn.
            let tokens = facts
                .upsert_measure(oxplow_db::NewMeasure::new("acme.tokens", "tokens"))
                .await
                .unwrap();
            let mut report = oxplow_db::NewMetricCapture::done(1, "otel-tokens", "otel");
            report.turn_id = Some(turn);
            facts
                .record_facts(report, vec![oxplow_db::NewFact::new(tokens, 10.0)])
                .await
                .unwrap();
            h.service.metric_deltas(&h.window()).await;
            assert_eq!(
                computed(&h.service),
                1,
                "another producer's capture, though stamped to the turn"
            );
            // A capture of the spec's own producer, stamped to it, does.
            let mut own = oxplow_db::NewMetricCapture::done(1, "test.gauge", "test");
            own.turn_id = Some(turn);
            own.captured_at = Some(after);
            facts
                .record_facts(
                    own,
                    vec![oxplow_db::NewFact {
                        subject: Some("oxplow:oxplow/file?path=src/a.rs".into()),
                        path: Some("src/a.rs".into()),
                        ..oxplow_db::NewFact::new(m, 5.0)
                    }],
                )
                .await
                .unwrap();
            h.service.metric_deltas(&h.window()).await;
            assert_eq!(computed(&h.service), 2, "a capture of its own producer");
        }

        /// A spec's delta is recomputed only when what it's computed from
        /// moved: another producer's capture (a token count landing every few
        /// seconds) leaves it memoized; a capture of its own measure doesn't.
        #[tokio::test]
        async fn a_spec_delta_is_recomputed_only_when_its_inputs_move() {
            let h = build(None).await;
            let start = h.started_at;
            let before = Timestamp::from_unix_ms(start.unix_ms() - 60_000);
            let after = Timestamp::from_unix_ms(start.unix_ms() + 60_000);
            let (m, facts) =
                seed_file_gauge(&h, "oxplow.rust.unsafe_blocks", "lower-better", Some(0.0)).await;
            claim(&h, "src/a.rs").await;
            seed_gauge_capture(&facts, m, before, &[("src/a.rs", 2.0)]).await;
            seed_gauge_capture(&facts, m, after, &[("src/a.rs", 3.0)]).await;
            let computed = |svc: &CollectionService| {
                svc.computed_deltas()
                    .iter()
                    .filter(|k| *k == "oxplow.rust.unsafe_blocks")
                    .count()
            };
            h.service.metric_deltas(&h.window()).await;
            assert_eq!(computed(&h.service), 1);
            h.service.metric_deltas(&h.window()).await;
            assert_eq!(computed(&h.service), 1, "nothing moved");
            let tokens = facts
                .upsert_measure(oxplow_db::NewMeasure::new("acme.tokens", "tokens"))
                .await
                .unwrap();
            facts
                .record_facts(
                    oxplow_db::NewMetricCapture::done(1, "otel-tokens", "otel"),
                    vec![oxplow_db::NewFact::new(tokens, 10.0)],
                )
                .await
                .unwrap();
            h.service.metric_deltas(&h.window()).await;
            assert_eq!(computed(&h.service), 1, "another producer's capture");
            seed_gauge_capture(&facts, m, after, &[("src/a.rs", 4.0)]).await;
            let deltas = h.service.metric_deltas(&h.window()).await;
            assert_eq!(computed(&h.service), 2, "its own measure's capture");
            let row = deltas
                .iter()
                .find(|d| d.key == "oxplow.rust.unsafe_blocks")
                .unwrap();
            assert_eq!(row.current, 4.0);
        }

        /// Seed a token flow: a `sum` spec in the operational family over a
        /// measure only the `otel-tokens` producer writes.
        async fn seed_token_flow(h: &Harness) -> (i64, oxplow_db::SqliteFactStore) {
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let m = facts
                .upsert_measure(oxplow_db::NewMeasure::new("acme.tokens", "tokens"))
                .await
                .unwrap();
            let mut s = oxplow_db::NewMetricSpec::base(
                "agent.acme.tokens",
                "Acme tokens",
                "acme.tokens",
                "sum",
            );
            s.category = Some("operational".into());
            facts.upsert_spec(s).await.unwrap();
            (m, facts)
        }

        /// One token report stamped to `turn`: two facts, `input + output`.
        async fn token_report(
            facts: &oxplow_db::SqliteFactStore,
            m: i64,
            turn: i64,
            input: f64,
            output: f64,
        ) {
            let mut report = oxplow_db::NewMetricCapture::done(1, "otel-tokens", "otel");
            report.turn_id = Some(turn);
            facts
                .record_facts(
                    report,
                    vec![
                        oxplow_db::NewFact::new(m, input),
                        oxplow_db::NewFact::new(m, output),
                    ],
                )
                .await
                .unwrap();
        }

        fn flow_row(deltas: &[oxplow_db::MetricDelta]) -> &oxplow_db::MetricDelta {
            deltas
                .iter()
                .find(|d| d.key == "agent.acme.tokens")
                .unwrap()
        }

        /// A token report folds into the window's running total: it reads the
        /// new report's facts, not the window's whole history (a long-running
        /// request holds thousands of reports, one every ~30 s), and the
        /// total is what a full read gives.
        #[tokio::test]
        async fn a_token_report_folds_into_the_total_without_rereading_the_window() {
            let h = build(None).await;
            let turn = TURN;
            let (m, facts) = seed_token_flow(&h).await;
            for i in 0..40 {
                token_report(&facts, m, turn, 10.0 + f64::from(i), 5.0).await;
            }
            let first = h.service.metric_deltas(&h.window()).await;
            assert_eq!(flow_row(&first).current, 40.0 * 15.0 + 780.0);

            h.service.reset_reads();
            token_report(&facts, m, turn, 100.0, 50.0).await;
            let folded = h.service.metric_deltas(&h.window()).await;
            let (captures, fact_rows) = h.service.reads();
            assert!(
                captures <= 1 && fact_rows <= 2,
                "read {captures} captures and {fact_rows} facts for one report"
            );
            assert_eq!(flow_row(&folded).current, 40.0 * 15.0 + 780.0 + 150.0);

            // The fold equals a read from scratch.
            h.service.forget_deltas();
            let whole = h.service.metric_deltas(&h.window()).await;
            assert_eq!(flow_row(&whole), flow_row(&folded));
        }

        /// Measurement for `.context/performance.md`: a request running for days
        /// holds thousands of token reports. Prints what reading them all
        /// again costs (what every recompute used to do) next to what a
        /// recompute after one more report costs now.
        /// `cargo test -p oxplow-app --release a_long_running_request -- --ignored --nocapture`
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "a measurement, printed"]
        async fn a_long_running_request_recomputes_in_milliseconds() {
            let h = build(None).await;
            let turn = TURN;
            let (m, facts) = seed_token_flow(&h).await;
            for i in 0..13_000 {
                token_report(&facts, m, turn, 10.0 + f64::from(i % 50), 5.0).await;
            }
            h.service.metric_deltas(&h.window()).await;
            token_report(&facts, m, turn, 1.0, 1.0).await;
            let t = std::time::Instant::now();
            h.service.metric_deltas(&h.window()).await;
            let folded = t.elapsed();
            let t = std::time::Instant::now();
            let caps = h.turn_captures(turn).await;
            let ids: Vec<i64> = caps.iter().map(|c| c.id).collect();
            let rows = facts.facts_for_captures(m, ids).await.unwrap();
            let reread = t.elapsed();
            println!(
                "13,000 reports: reading them all {reread:?} ({} captures, {} facts); \
                 a recompute after one more report {folded:?}",
                caps.len(),
                rows.len()
            );
        }

        /// A capture of a producer no spec reads (stamped to the turn, as
        /// everything an agent does is) costs no capture or fact read at all.
        #[tokio::test]
        async fn a_capture_nothing_reads_costs_no_reads() {
            let h = build(None).await;
            let turn = TURN;
            let (m, facts) = seed_token_flow(&h).await;
            token_report(&facts, m, turn, 1.0, 2.0).await;
            h.service.metric_deltas(&h.window()).await;
            let other = facts
                .upsert_measure(oxplow_db::NewMeasure::new("acme.unread", "unread"))
                .await
                .unwrap();
            h.service.reset_reads();
            let mut unread = oxplow_db::NewMetricCapture::done(1, "acme-unread", "acme");
            unread.turn_id = Some(turn);
            facts
                .record_facts(unread, vec![oxplow_db::NewFact::new(other, 3.0)])
                .await
                .unwrap();
            h.service.metric_deltas(&h.window()).await;
            assert_eq!(h.service.reads(), (0, 0));
        }

        /// A finished window's file gauges read the scan of its end take,
        /// which lands after its last turn ended: baseline and current are
        /// the captures at or before its start and end snapshots, by
        /// snapshot when a capture names one.
        #[tokio::test]
        async fn a_windows_gauges_read_the_scan_of_its_end_take() {
            let h = build(None).await;
            let (m, facts) =
                seed_file_gauge(&h, "oxplow.rust.unsafe_blocks", "lower-better", None).await;
            let t0 = Timestamp::from_unix_ms(1_800_000_000_000);
            let at = |s: i64| Timestamp::from_unix_ms(t0.unix_ms() + s * 1000);
            let scan = |when: i64, snapshot: i64, value: f64| {
                let facts = facts.clone();
                async move {
                    let mut cap = oxplow_db::NewMetricCapture::done(1, "test.gauge", "test");
                    cap.captured_at = Some(at(when));
                    cap.snapshot_id = Some(snapshot);
                    facts
                        .record_facts(
                            cap,
                            vec![oxplow_db::NewFact {
                                subject: Some(oxplow_domain::uri::build::file_uri("src/a.rs")),
                                path: Some("src/a.rs".into()),
                                ..oxplow_db::NewFact::new(m, value)
                            }],
                        )
                        .await
                        .unwrap();
                }
            };
            scan(0, 10, 1.0).await;
            // Mid-window, and the end take's scan just after the window closed.
            scan(30, 15, 2.0).await;
            scan(62, 20, 4.0).await;
            let window = Window {
                key: "a window".into(),
                stream: Some(1),
                started_at: at(5),
                ended_at: Some(at(60)),
                start_snapshot_id: Some(10),
                end_snapshot_id: Some(20),
                files: vec!["src/a.rs".into()],
                members: oxplow_db::Members::Turns(vec![]),
            };
            let deltas = h.service.metric_deltas(&window).await;
            let d = deltas
                .iter()
                .find(|d| d.key == "oxplow.rust.unsafe_blocks")
                .expect("the gauge moved");
            assert_eq!((d.baseline, d.current), (Some(1.0), 4.0));
        }

        #[tokio::test]
        async fn metric_deltas_attribute_a_gauge_by_the_windows_files() {
            let h = build(None).await;
            let start = h.started_at;
            let before = Timestamp::from_unix_ms(start.unix_ms() - 60_000);
            let after = Timestamp::from_unix_ms(start.unix_ms() + 60_000);
            let (m, facts) =
                seed_file_gauge(&h, "oxplow.rust.unsafe_blocks", "lower-better", Some(0.0)).await;
            // The window changed a.rs and b.rs. c.rs is changed elsewhere —
            // it must not leak into this window's delta.
            claim(&h, "src/a.rs").await;
            claim(&h, "src/b.rs").await;
            // Baseline capture (before the window): a.rs=2, c.rs=5.
            seed_gauge_capture(&facts, m, before, &[("src/a.rs", 2.0), ("src/c.rs", 5.0)]).await;
            // Current capture (during the window): a.rs removed (absent ⇒ 0), b.rs=3
            // added, c.rs still 5.
            seed_gauge_capture(&facts, m, after, &[("src/b.rs", 3.0), ("src/c.rs", 5.0)]).await;

            let deltas = h.service.metric_deltas(&h.window()).await;
            assert_eq!(deltas.len(), 1, "one metric touched the window's files");
            let d = &deltas[0];
            assert_eq!(d.agg, "files");
            // a.rs 2→0, b.rs 0→3 ⇒ baseline 2, current 3, Δ +1. c.rs excluded.
            assert_eq!(d.baseline, Some(2.0));
            assert_eq!(d.current, 3.0);
            assert_eq!(d.delta, Some(1.0));
            assert!(d.changed);
            assert_eq!(d.attributed_files, Some(2));
        }

        #[tokio::test]
        async fn metric_deltas_count_spec_counts_offenders_not_value_sum() {
            // A `count` spec (oxplow.high_complexity_fns' shape: count of facts
            // over a threshold) must COUNT offenders in a window's delta — not
            // sum their raw values, which contradicts the Metrics page and feeds
            // a value-sum into the count-calibrated crossing thresholds.
            let h = build(None).await;
            let start = h.started_at;
            let before = Timestamp::from_unix_ms(start.unix_ms() - 60_000);
            let after = Timestamp::from_unix_ms(start.unix_ms() + 60_000);
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let mut nm = oxplow_db::NewMeasure::new("acme.cx", "cx");
            nm.subject_kind = Some("function".into());
            let m = facts.upsert_measure(nm).await.unwrap();
            let mut s =
                oxplow_db::NewMetricSpec::base("acme.hot_fns", "Hot fns", "acme.cx", "count");
            s.direction = "lower-better".into();
            s.display_kind = "findings".into();
            s.category = Some("static-quality".into());
            s.filter_json = Some("{\"min_value\":10.0}".into());
            s.warn_at = Some(3.0);
            s.fail_at = Some(6.0);
            facts.upsert_spec(s).await.unwrap();
            claim(&h, "src/a.rs").await;
            // Baseline: one offender (complexity 15). Current: two offenders
            // (12, 11) plus one function under the threshold (4).
            seed_gauge_capture(&facts, m, before, &[("src/a.rs", 15.0)]).await;
            seed_gauge_capture(
                &facts,
                m,
                after,
                &[("src/a.rs", 12.0), ("src/a.rs", 11.0), ("src/a.rs", 4.0)],
            )
            .await;

            let deltas = h.service.metric_deltas(&h.window()).await;
            assert_eq!(deltas.len(), 1);
            let d = &deltas[0];
            // Offender COUNT 1 → 2 (Δ +1) — not Σ complexity 15 → 23 (Δ +8).
            assert_eq!(d.baseline, Some(1.0));
            assert_eq!(d.current, 2.0);
            assert_eq!(d.delta, Some(1.0));
            // The crossing badge reads the offender count (2 < warn 3 ⇒ none);
            // the value-sum (23) would spuriously cross the fail threshold.
            assert_eq!(d.crossing, None);
        }

        /// The producers of a threshold spec's slice are those with ANY fact
        /// past the threshold, not the one whose lowest-id fact is: a measure
        /// first captured below it still has its offenders counted.
        #[tokio::test]
        async fn metric_deltas_count_spec_sees_offenders_when_the_first_fact_is_below_the_threshold(
        ) {
            let h = build(None).await;
            let start = h.started_at;
            let earlier = Timestamp::from_unix_ms(start.unix_ms() - 120_000);
            let before = Timestamp::from_unix_ms(start.unix_ms() - 60_000);
            let after = Timestamp::from_unix_ms(start.unix_ms() + 60_000);
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let mut nm = oxplow_db::NewMeasure::new("acme.cx", "cx");
            nm.subject_kind = Some("function".into());
            let m = facts.upsert_measure(nm).await.unwrap();
            let mut s =
                oxplow_db::NewMetricSpec::base("acme.hot_fns", "Hot fns", "acme.cx", "count");
            s.direction = "lower-better".into();
            s.display_kind = "findings".into();
            s.category = Some("static-quality".into());
            s.filter_json = Some("{\"min_value\":10.0}".into());
            s.warn_at = Some(3.0);
            s.fail_at = Some(6.0);
            facts.upsert_spec(s).await.unwrap();
            claim(&h, "src/a.rs").await;
            // The slice's lowest-id fact is below the threshold.
            seed_gauge_capture(&facts, m, earlier, &[("src/a.rs", 2.0)]).await;
            seed_gauge_capture(&facts, m, before, &[("src/a.rs", 15.0)]).await;
            seed_gauge_capture(
                &facts,
                m,
                after,
                &[("src/a.rs", 12.0), ("src/a.rs", 11.0), ("src/a.rs", 4.0)],
            )
            .await;
            let deltas = h.service.metric_deltas(&h.window()).await;
            assert_eq!(deltas.len(), 1, "a delta, not none");
            assert_eq!(deltas[0].baseline, Some(1.0));
            assert_eq!(deltas[0].current, 2.0);
        }

        #[tokio::test]
        async fn metric_deltas_ignore_other_streams_captures() {
            // gauge captures are per-worktree scans. A LATER capture from
            // another stream (same repo-relative path, different worktree content)
            // must not become this window's "current" — the window reads only its
            // own stream's timeline.
            let h = build(None).await;
            let start = h.started_at;
            let before = Timestamp::from_unix_ms(start.unix_ms() - 60_000);
            let after = Timestamp::from_unix_ms(start.unix_ms() + 60_000);
            let later = Timestamp::from_unix_ms(start.unix_ms() + 120_000);
            let (m, facts) =
                seed_file_gauge(&h, "oxplow.rust.unsafe_blocks", "lower-better", None).await;
            claim(&h, "src/a.rs").await;
            seed_gauge_capture(&facts, m, before, &[("src/a.rs", 2.0)]).await;
            seed_gauge_capture(&facts, m, after, &[("src/a.rs", 3.0)]).await;
            // A second stream (worktree) whose scan covers the same path.
            let now = Timestamp::now();
            SqliteStreamStore::new(h.db.clone())
                .upsert(&Stream {
                    id: StreamId::new(2),
                    kind: StreamKind::Worktree,
                    title: "w".into(),
                    branch: "feat".into(),
                    branch_ref: "refs/heads/feat".into(),
                    branch_source: "main".into(),
                    worktree_path: "/tmp/other".into(),
                    working_pane: String::new(),
                    talking_pane: String::new(),
                    working_session_id: String::new(),
                    talking_session_id: String::new(),
                    host: oxplow_domain::HostId::LOCAL,
                    custom_prompt: None,
                    created_at: now,
                    updated_at: now,
                    archived_at: None,
                })
                .await
                .unwrap();
            // Stream 2's worktree scans the same path — newer, different value.
            seed_gauge_capture_in_stream(&facts, m, 2, later, &[("src/a.rs", 100.0)]).await;

            let deltas = h.service.metric_deltas(&h.window()).await;
            assert_eq!(deltas.len(), 1);
            assert_eq!(deltas[0].baseline, Some(2.0));
            assert_eq!(
                deltas[0].current, 3.0,
                "stream 2's later capture must not pollute stream 1's delta"
            );
        }

        #[tokio::test]
        async fn metric_deltas_skip_a_finished_window_with_only_later_captures() {
            // a FINISHED window whose span contains no gauge capture
            // gets no row — never a later capture's repo changes (the old
            // `.or_else(caps.last())` fallback), and never a fabricated
            // drop-to-zero against an earlier baseline.
            let h = build(None).await;
            let (m, facts) =
                seed_file_gauge(&h, "oxplow.rust.unsafe_blocks", "lower-better", None).await;
            claim(&h, "src/a.rs").await;
            // The window ends with no capture at all in its span (e.g. the
            // gauge was first enabled after it)…
            let end = Timestamp::now();
            let window = Window {
                ended_at: Some(end),
                ..h.window()
            };
            // …and the only later capture lands AFTER its end.
            let post = Timestamp::from_unix_ms(end.unix_ms() + 60_000);
            seed_gauge_capture(&facts, m, post, &[("src/a.rs", 9.0)]).await;

            let deltas = h.service.metric_deltas(&window).await;
            assert!(
                deltas.is_empty(),
                "no in-window capture → no row, not a later delta: {deltas:?}"
            );
        }

        #[tokio::test]
        async fn metric_deltas_attribute_analysis_by_own_capture() {
            // /T-D: analysis is a run-kind fact attributed by the CAPTURE's
            // stamped `turn_id` (set at ingest from the run's tool call), NOT a
            // time window and NOT files. Under two overlapping windows, a
            // capture of turn 1 shows on turn 1's and must NOT pollute the
            // concurrent turn 2's analysis delta.
            let h = build(None).await;
            seed_turn(&h.db, 2, Timestamp::now()).await;
            // A capture time inside BOTH (open) windows.
            let at = Timestamp::from_unix_ms(Timestamp::now().unix_ms() + 1000);

            // Analysis spec (category static-quality → the Run family), counting
            // `error`-severity facts over the lint-hit measure.
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let m = facts
                .upsert_measure(oxplow_db::NewMeasure::new("oxplow.lint_hit", "Lint hits"))
                .await
                .unwrap();
            let mut s = oxplow_db::NewMetricSpec::base(
                "oxplow.analysis.errors",
                "Analysis errors",
                "oxplow.lint_hit",
                "count",
            );
            s.direction = "lower-better".into();
            s.category = Some("static-quality".into());
            s.display_kind = "findings".into();
            s.filter_json = Some(r#"{"severity":"error"}"#.into());
            facts.upsert_spec(s).await.unwrap();

            // One analysis capture, of turn 1 only, with three error facts (and
            // one warning, filtered out by the spec's severity predicate).
            let mut cap = oxplow_db::NewMetricCapture::done(1, "analysis", "analysis-report");
            cap.captured_at = Some(at);
            cap.thread_id = Some(h.thread.value());
            cap.trigger = Some("on-report".into());
            cap.turn_id = Some(TURN);
            let lint = |sev: &str| oxplow_db::NewFact {
                severity: Some(sev.into()),
                ..oxplow_db::NewFact::new(m, 1.0)
            };
            facts
                .record_facts(
                    cap,
                    vec![lint("error"), lint("error"), lint("error"), lint("warning")],
                )
                .await
                .unwrap();

            let d1 = h.service.metric_deltas(&h.window()).await;
            let analysis = d1
                .iter()
                .find(|d| d.category.as_deref() == Some("static-quality"));
            assert!(
                analysis.is_some(),
                "its turn's window shows its analysis capture"
            );
            // Three error facts survive the severity filter (the warning is dropped).
            assert_eq!(analysis.unwrap().current, 3.0);
            let d2 = h.service.metric_deltas(&h.window_of(2)).await;
            assert!(
                !d2.iter()
                    .any(|d| d.category.as_deref() == Some("static-quality")),
                "another turn's capture must not pollute a concurrent window"
            );
        }

        #[tokio::test]
        async fn metric_deltas_show_analysis_dropping_to_zero() {
            // a CLEAN analysis run writes an EMPTY turn-stamped capture;
            // the stamped read zero-fills it, so the panel shows "3 → 0" instead
            // of a stuck 3 (or no row) after the agent fixes every lint.
            let h = build(None).await;
            let now = Timestamp::now();

            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let m = facts
                .upsert_measure(oxplow_db::NewMeasure::new("oxplow.lint_hit", "Lint hits"))
                .await
                .unwrap();
            let mut s = oxplow_db::NewMetricSpec::base(
                "oxplow.analysis.errors",
                "Analysis errors",
                "oxplow.lint_hit",
                "count",
            );
            s.direction = "lower-better".into();
            s.category = Some("static-quality".into());
            s.display_kind = "findings".into();
            s.filter_json = Some(r#"{"severity":"error"}"#.into());
            facts.upsert_spec(s).await.unwrap();

            // Run 1 (of the turn): three errors.
            let mut cap1 = oxplow_db::NewMetricCapture::done(1, "analysis", "analysis-report");
            cap1.captured_at = Some(now);
            cap1.thread_id = Some(h.thread.value());
            cap1.turn_id = Some(TURN);
            let lint = |sev: &str| oxplow_db::NewFact {
                severity: Some(sev.into()),
                ..oxplow_db::NewFact::new(m, 1.0)
            };
            facts
                .record_facts(cap1, vec![lint("error"), lint("error"), lint("error")])
                .await
                .unwrap();
            // Run 2 (stamped, later): CLEAN — an empty capture, no facts.
            let mut cap2 = oxplow_db::NewMetricCapture::done(1, "analysis", "analysis-report");
            cap2.captured_at = Some(Timestamp::from_unix_ms(now.unix_ms() + 60_000));
            cap2.thread_id = Some(h.thread.value());
            cap2.turn_id = Some(TURN);
            facts.record_facts(cap2, vec![]).await.unwrap();

            let d1 = h.service.metric_deltas(&h.window()).await;
            let analysis = d1
                .iter()
                .find(|d| d.category.as_deref() == Some("static-quality"))
                .expect("the clean run still yields a row");
            assert_eq!(analysis.baseline, Some(3.0));
            assert_eq!(analysis.current, 0.0, "the clean run reads as zero");
            assert_eq!(analysis.delta, Some(-3.0));
        }

        #[tokio::test]
        async fn a_clean_only_window_discovers_producers_from_global_history() {
            // when the window's ONLY run was clean, its own
            // captures carry no matching facts, so the producer set that drives
            // the zero-fill has to come from the measure's global history. Two
            // branches serve that now — an unconstrained filter short-circuits
            // to the memoized `producers_for_measure`, a constrained one walks
            // one representative fact per slice — and BOTH must agree with the
            // filter. The risk this pins down is the short-circuit leaking into
            // the constrained case and zero-filling a metric whose slice this
            // producer never emits.
            let h = build(None).await;
            let now = Timestamp::now();

            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let m = facts
                .upsert_measure(oxplow_db::NewMeasure::new("oxplow.lint_hit", "Lint hits"))
                .await
                .unwrap();
            let spec = |key: &str, title: &str, filter: Option<&str>| {
                let mut s = oxplow_db::NewMetricSpec::base(key, title, "oxplow.lint_hit", "count");
                s.direction = "lower-better".into();
                s.category = Some("static-quality".into());
                s.display_kind = "findings".into();
                s.filter_json = filter.map(str::to_string);
                s
            };
            facts
                .upsert_spec(spec("oxplow.lint.all", "All lint hits", None))
                .await
                .unwrap();
            facts
                .upsert_spec(spec(
                    "oxplow.lint.errors",
                    "Lint errors",
                    Some(r#"{"severity":"error"}"#),
                ))
                .await
                .unwrap();
            facts
                .upsert_spec(spec(
                    "oxplow.lint.warnings",
                    "Lint warnings",
                    Some(r#"{"severity":"warning"}"#),
                ))
                .await
                .unwrap();

            // Global history, NOT of the turn: producer `analysis`
            // has only ever emitted WARNINGS.
            let mut past = oxplow_db::NewMetricCapture::done(1, "analysis", "analysis-report");
            past.captured_at = Some(Timestamp::from_unix_ms(now.unix_ms() - 600_000));
            facts
                .record_facts(
                    past,
                    vec![
                        oxplow_db::NewFact {
                            severity: Some("warning".into()),
                            ..oxplow_db::NewFact::new(m, 1.0)
                        },
                        oxplow_db::NewFact {
                            severity: Some("warning".into()),
                            ..oxplow_db::NewFact::new(m, 1.0)
                        },
                    ],
                )
                .await
                .unwrap();
            // The window's own — and only — run: CLEAN, no facts at all.
            let mut clean = oxplow_db::NewMetricCapture::done(1, "analysis", "analysis-report");
            clean.captured_at = Some(now);
            clean.thread_id = Some(h.thread.value());
            clean.turn_id = Some(TURN);
            facts.record_facts(clean, vec![]).await.unwrap();

            let rows = h.service.metric_deltas(&h.window()).await;
            let row = |title: &str| rows.iter().find(|d| d.title == title);

            // Unconstrained: every fact counts, so the producer is discovered
            // and its clean capture reads as an explicit 0.
            assert_eq!(
                row("All lint hits").map(|d| d.current),
                Some(0.0),
                "the clean run zero-fills for an unfiltered spec"
            );
            // Constrained and matching: warnings ARE this producer's slice.
            assert_eq!(
                row("Lint warnings").map(|d| d.current),
                Some(0.0),
                "the clean run zero-fills for a filter the producer's slice matches"
            );
            // Constrained and NOT matching: `analysis` has never emitted an
            // error, so "errors dropped to 0" would be a fabricated reading.
            assert!(
                row("Lint errors").is_none(),
                "no zero-fill for a filter this producer's slice never matched"
            );
        }

        #[tokio::test]
        async fn metric_deltas_sum_an_operational_flow() {
            let h = build(None).await;
            let start = h.started_at;
            let after = Timestamp::from_unix_ms(start.unix_ms() + 60_000);
            // An operational `sum` flow (tokens): summed over the facts of the
            // window's OWN captures (`metric_capture.turn_id`).
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let m = facts
                .upsert_measure({
                    let mut mm = oxplow_db::NewMeasure::new("oxplow.tokens", "Tokens");
                    mm.temporal_semantics = "additive".into();
                    mm.fold = Some("sum".into());
                    mm
                })
                .await
                .unwrap();
            let mut s = oxplow_db::NewMetricSpec::base(
                "agent.tokens.total",
                "Tokens",
                "oxplow.tokens",
                "sum",
            );
            s.category = Some("operational".into());
            s.display_kind = "event".into();
            facts.upsert_spec(s).await.unwrap();
            let mut cap = oxplow_db::NewMetricCapture::done(1, "tokens", "stop");
            cap.captured_at = Some(after);
            cap.thread_id = Some(1);
            cap.turn_id = Some(TURN);
            facts
                .record_facts(
                    cap,
                    vec![
                        oxplow_db::NewFact::new(m, 1000.0),
                        oxplow_db::NewFact::new(m, 2000.0),
                    ],
                )
                .await
                .unwrap();

            let deltas = h.service.metric_deltas(&h.window()).await;
            assert_eq!(deltas.len(), 1);
            let d = &deltas[0];
            assert_eq!(d.agg, "sum");
            assert_eq!(d.baseline, None);
            assert_eq!(d.current, 3000.0); // 1000 + 2000
            assert_eq!(d.delta, Some(3000.0));
        }

        #[tokio::test]
        async fn a_nudge_fact_takes_the_turn_its_run_was_anchored_to() {
            // A late delivery: the run's event was anchored to a turn; judged
            // now, the `oxplow.nudge` fact still belongs to that turn.
            let h = build(None).await;
            for spec in crate::test_fixtures::foundation_producer_specs() {
                oxplow_db::SqliteFactStore::new(h.db.clone())
                    .upsert_spec(spec)
                    .await
                    .unwrap();
            }
            let cause = RunCause {
                event_id: "evt-anchored".into(),
                seq: 0,
                anchors: in_turn(),
                at: Timestamp::now(),
                started: None,
            };
            h.service
                .persist_nudge(
                    &h.thread,
                    crate::collection::Raised::agent("report-less-run", "m", "cmd"),
                    crate::collection::RunOrigin::Event(&cause),
                )
                .await;
            let owner: Option<i64> =
                h.db.read(|c| {
                    c.query_row(
                        "SELECT turn_id FROM metric_capture WHERE producer = 'nudges'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap();
            assert_eq!(owner, Some(TURN));
        }

        #[tokio::test]
        async fn a_test_run_outside_a_turn_is_recorded_and_no_turns() {
            // Observe-always: a run is recorded into the substrate even when
            // it was made in no turn (a person's), belonging to none.
            let h = build(None).await;

            h.service
                .record_test_run(
                    &h.thread,
                    "cargo test",
                    Some(0),
                    None,
                    Some(5),
                    Some(0),
                    Some(5),
                    "observed",
                    "post-tool-bash",
                    None,
                    None,
                )
                .await
                .unwrap();

            // The run CAPTURE is in the substrate (observed)…
            let runs = oxplow_db::SqliteFactStore::new(h.db.clone())
                .captures_in_window_by_trigger(
                    h.thread.value(),
                    "on-report",
                    Timestamp::from_unix_ms(0),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(runs.len(), 1, "run recorded outside any turn");
            // …but it belongs to no turn.
            assert_eq!(runs[0].turn_id, None);
        }

        #[tokio::test]
        async fn a_recorded_test_runs_capture_is_stamped_with_its_turn() {
            // A recorded test run is its turn's: its capture is stamped with
            // it.
            let h = build(None).await;
            h.service
                .record_test_run(
                    &h.thread,
                    "cargo test",
                    Some(0),
                    None,
                    Some(5),
                    Some(0),
                    Some(5),
                    "observed",
                    "post-tool-bash",
                    None,
                    Some(TURN),
                )
                .await
                .unwrap();
            let caps = h.turn_captures(TURN).await;
            assert_eq!(caps.len(), 1, "the turn's run");
            // The capture IS the run, carrying the verbatim payload in its
            // detail envelope.
            let cap = &caps[0];
            assert_eq!(cap.producer, "tests");
            assert_eq!(cap.trigger.as_deref(), Some("on-report"));
            let envelope: serde_json::Value =
                serde_json::from_str(cap.detail_json.as_deref().unwrap()).unwrap();
            assert_eq!(envelope["kind"], "test-detail");
            assert_eq!(envelope["payload"]["total"], 5);
        }

        #[tokio::test]
        async fn a_coverage_report_writes_its_detail_to_the_capture() {
            let h = build_full(Some(COBERTURA_50PCT), true).await;
            sync_coverage(&h).await;
            // The per-file line-sets ride in the coverage CAPTURE's detail
            // envelope (T-E1/T-E2 — the legacy coverage-detail finding is gone).
            let caps = oxplow_db::SqliteFactStore::new(h.db.clone())
                .captures_in_window_by_trigger(
                    h.thread.value(),
                    "on-report",
                    Timestamp::from_unix_ms(0),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(caps.len(), 1);
            let envelope: serde_json::Value =
                serde_json::from_str(caps[0].detail_json.as_deref().unwrap()).unwrap();
            assert_eq!(envelope["kind"], "coverage-detail");
            // the stored detail is ABSOLUTE (per-file instrumented/covered
            // line-sets + whole-report absPct), not the window-relative diff.
            let payload = envelope["payload"].clone();
            assert!(payload["files"].is_array(), "per-file line-sets kept");
            let foo = payload["files"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["path"] == "src/foo.rs")
                .unwrap();
            assert_eq!(foo["instrumented"], serde_json::json!([1, 2, 4]));
            assert_eq!(foo["covered"], serde_json::json!([1, 2]));
            assert!((payload["absPct"].as_f64().unwrap() - 66.666).abs() < 0.01);
        }

        /// bun gives a top-level test an empty classname: two files' `works`
        /// are two tests, told apart by their suite (the file).
        #[tokio::test]
        async fn top_level_tests_of_one_name_in_two_files_are_two_tests() {
            let h = build(None).await;
            let junit = match Collector::bundled("junit")
                .unwrap()
                .run(
                    r#"<testsuites>
                  <testsuite name="a.test.ts"><testcase classname="" name="works"/></testsuite>
                  <testsuite name="b.test.ts"><testcase classname="" name="works"><failure/></testcase></testsuite>
                </testsuites>"#,
                )
                .unwrap()
            {
                CollectorOutput::Test(r) => r,
                other => panic!("expected test output, got {other:?}"),
            };
            h.service
                .record_test_run(
                    &h.thread,
                    "bun test",
                    Some(1),
                    None,
                    None,
                    None,
                    None,
                    "observed",
                    "post-tool-bash",
                    Some(&junit),
                    Some(TURN),
                )
                .await
                .unwrap();
            let stream = h.service.stream_id_for(&h.thread).await.unwrap().unwrap();
            let stream = oxplow_domain::StreamId::try_from_str(&stream)
                .unwrap()
                .value();
            let stats = h
                .service
                .facts
                .test_case_stats(stream, None, "tests")
                .await
                .unwrap();
            assert_eq!(stats.len(), 2, "{stats:?}");
        }

        #[tokio::test]
        async fn record_test_run_embeds_junit_tree_and_derives_counts() {
            let h = build(None).await;
            // Run the bundled junit collector to build the suite/case tree
            // (oxplow-coverage no longer exposes a parse entry point).
            let junit = match Collector::bundled("junit")
                .unwrap()
                .run(
                    r#"<testsuites><testsuite name="oxplow-app">
                  <testcase classname="oxplow_app::collection" name="a"/>
                  <testcase classname="oxplow_app::collection" name="b"><failure/></testcase>
                  <testcase classname="oxplow_app::collection" name="c"><skipped/></testcase>
                </testsuite></testsuites>"#,
                )
                .unwrap()
            {
                CollectorOutput::Test(r) => r,
                other => panic!("expected test output, got {other:?}"),
            };
            h.service
                .record_test_run(
                    &h.thread,
                    "cargo nextest run",
                    Some(1),
                    None,
                    None,
                    None,
                    None,
                    "observed",
                    "post-tool-bash",
                    Some(&junit),
                    Some(TURN),
                )
                .await
                .unwrap();
            let rows = h.service.observations(&h.window(), Some("test-run")).await;
            let payload: serde_json::Value =
                serde_json::from_str(rows[0].payload_json.as_deref().unwrap()).unwrap();
            // Counts derived from the tree (1 pass, 1 fail, 1 skip).
            assert_eq!(payload["passed"], 1);
            assert_eq!(payload["failed"], 1);
            assert_eq!(payload["skipped"], 1);
            assert_eq!(payload["total"], 3);
            // The suite/case tree is embedded for the UI.
            assert_eq!(payload["suites"][0]["name"], "oxplow-app");
            assert_eq!(payload["suites"][0]["cases"][1]["status"], "failed");
        }

        const JUNIT_ONE: &str = r#"<testsuites><testsuite name="s"><testcase classname="c" name="t1"/></testsuite></testsuites>"#;

        /// The rows `collector_run` has for project collector `id`:
        /// `(status, error)`.
        async fn collector_run(h: &Harness, id: &str) -> Option<(String, Option<String>)> {
            let id = id.to_string();
            h.db.read(move |c| {
                use rusqlite::OptionalExtension;
                c.query_row(
                    "SELECT r.outcome, r.error FROM collector_checkpoint p JOIN contribution_run r ON r.run_id = p.last_run_id WHERE p.owner = 'oxplow_custom' AND p.id = ?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap()
        }

        /// Write extension `name` (not the project's own) with `body` after
        /// its manifest header, and the files it names.
        fn write_extension(h: &Harness, name: &str, body: &str) {
            let dir = h.tmp.path().join(".oxplow/extensions").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("extension.yaml"),
                format!("manifest: 2\nname: {name}\nintent:\n  purpose: test\n{body}"),
            )
            .unwrap();
            super::super::test_support::write_tool_parsers(&dir);
        }

        /// The `collector_run` rows of `owner`'s collector `id`.
        async fn runs_of(h: &Harness, owner: &str, id: &str) -> i64 {
            let (owner, id) = (owner.to_string(), id.to_string());
            h.db.read(move |c| {
                c.query_row(
                    "SELECT count(*) FROM collector_run WHERE owner = ?1 AND id = ?2",
                    [&owner, &id],
                    |r| r.get(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap()
        }

        const SHELF: &str = "permissions: [files.read]\ncollectors:\n  - { id: lint, records: analysis, runtime: jaq, entry: clippy.jq, report: { path: clippy.json, format: lines }, on: { run: analysis } }\n";

        /// An extension that isn't the project's reads reports with a
        /// bundled parser, and its read is recorded as its own run.
        #[tokio::test]
        async fn another_extensions_report_collector_reads_a_run_that_wrote_its_report() {
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("clippy.json"), CLIPPY_JSON).unwrap();
            write_extension(&h, "shelf", SHELF);
            let reads = run_reads(&h, RunKind::Analysis).await;
            assert!(reads.analysis().is_some(), "{:?}", reads.unread);
            assert_eq!(runs_of(&h, "shelf", "lint").await, 1);
        }

        /// A report path may come from the extension's own setting: its
        /// default, then a project override.
        #[tokio::test]
        async fn a_report_path_read_from_a_setting_follows_it() {
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("default.json"), CLIPPY_JSON).unwrap();
            write_extension(
                &h,
                "shelf",
                "configuration:\n  version: 1\n  schema:\n    type: object\n    properties:\n      reports:\n        type: object\n        properties:\n          clippy: { type: string, default: \"\" }\npermissions: [files.read]\ncollectors:\n  - { id: lint, records: analysis, runtime: jaq, entry: clippy.jq, report: { path: { setting: /reports/clippy, default: default.json }, format: lines }, on: { run: analysis } }\n",
            );
            let reads = run_reads(&h, RunKind::Analysis).await;
            assert!(
                reads.analysis().is_some(),
                "the default path: {:?}",
                reads.unread
            );
            // The project says where it is.
            std::fs::remove_file(h.tmp.path().join("default.json")).unwrap();
            std::fs::create_dir_all(h.tmp.path().join("out")).unwrap();
            std::fs::write(h.tmp.path().join("out/lint.json"), CLIPPY_JSON).unwrap();
            std::fs::create_dir_all(h.tmp.path().join(".oxplow")).unwrap();
            std::fs::write(
                h.tmp.path().join(".oxplow/project.yaml"),
                "shelf.reports.clippy: out/lint.json\n",
            )
            .unwrap();
            let reads = run_reads(&h, RunKind::Analysis).await;
            assert!(
                reads.analysis().is_some(),
                "the project's path: {:?}",
                reads.unread
            );
        }

        /// Two collectors on one report: the project's own wins; between
        /// two others, the first by extension name. The loser reads nothing.
        #[tokio::test]
        async fn two_report_collectors_on_one_path_read_it_once() {
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("clippy.json"), CLIPPY_JSON).unwrap();
            write_extension(&h, "zeta", SHELF);
            write_extension(&h, "alpha", SHELF);
            let reads = run_reads(&h, RunKind::Analysis).await;
            assert!(reads.analysis().is_some());
            assert_eq!(runs_of(&h, "alpha", "lint").await, 1, "first by name");
            assert_eq!(runs_of(&h, "zeta", "lint").await, 0, "skipped");

            // The project's own extension reads it, and the others sit out.
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("clippy.json"), CLIPPY_JSON).unwrap();
            write_extension(&h, "alpha", SHELF);
            declare(
                &h,
                vec![report_collector(
                    "lint.clippy",
                    "analysis",
                    "oxplow:clippy",
                    "clippy.json",
                    "analysis",
                )],
            );
            run_reads(&h, RunKind::Analysis).await;
            assert_eq!(
                runs_of(&h, "oxplow_custom", "lint.clippy").await,
                1,
                "own wins"
            );
            assert_eq!(runs_of(&h, "alpha", "lint").await, 0, "the other sits out");
        }

        /// One report spelled two ways (`./clippy.json`, `clippy.json`) is
        /// one path: read once. A disabled collector doesn't claim its path,
        /// so the next one reads it (and the disabled one says it is).
        #[tokio::test]
        async fn a_report_path_is_claimed_once_however_it_is_written_and_not_by_a_disabled_collector(
        ) {
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("clippy.json"), CLIPPY_JSON).unwrap();
            write_extension(&h, "alpha", SHELF);
            write_extension(
                &h,
                "zeta",
                &SHELF.replace("path: clippy.json", "path: ./clippy.json"),
            );
            run_reads(&h, RunKind::Analysis).await;
            assert_eq!(runs_of(&h, "alpha", "lint").await, 1, "first by name");
            assert_eq!(runs_of(&h, "zeta", "lint").await, 0, "the same path");

            let h = build(None).await;
            std::fs::write(h.tmp.path().join("clippy.json"), CLIPPY_JSON).unwrap();
            write_extension(&h, "alpha", SHELF);
            write_extension(&h, "zeta", SHELF);
            h.service
                .run_log
                .as_ref()
                .unwrap()
                .health()
                .disable(
                    &crate::collector_runner::contribution_key("alpha", "lint"),
                    "turned off",
                )
                .await
                .unwrap();
            let reads = run_reads(&h, RunKind::Analysis).await;
            assert!(reads.analysis().is_some(), "{:?}", reads.unread);
            assert_eq!(
                runs_of(&h, "zeta", "lint").await,
                1,
                "the next one reads it"
            );
        }

        /// a test run reads its `on_run: test` collectors, an
        /// analyzer run its `on_run: analysis` ones — never the other's.
        #[tokio::test]
        async fn a_run_reads_only_its_on_run_collectors() {
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("tests.xml"), JUNIT_ONE).unwrap();
            std::fs::write(h.tmp.path().join("clippy.json"), CLIPPY_JSON).unwrap();
            declare(
                &h,
                vec![
                    report_collector("tests.junit", "tests", "oxplow:junit", "tests.xml", "test"),
                    report_collector(
                        "lint.clippy",
                        "analysis",
                        "oxplow:clippy",
                        "clippy.json",
                        "analysis",
                    ),
                ],
            );
            let test = run_reads(&h, RunKind::Test).await;
            assert!(test.tests().is_some());
            assert!(test.analysis().is_none());
            assert_eq!(collector_run(&h, "lint.clippy").await, None, "not run");
            let analysis = run_reads(&h, RunKind::Analysis).await;
            assert!(analysis.analysis().is_some());
            assert!(analysis.tests().is_none());
        }

        /// what a report collector read is its run: a
        /// `collector_run` row and a `collector.synced`, like any
        /// collector's — caused by the detected run, once per run.
        #[tokio::test]
        async fn a_report_collector_run_is_recorded() {
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("tests.xml"), JUNIT_ONE).unwrap();
            declare(
                &h,
                vec![report_collector(
                    "tests.junit",
                    "tests",
                    "oxplow:junit",
                    "tests.xml",
                    "test",
                )],
            );
            let cause = RunCause {
                event_id: oxplow_domain::EventId::generate().to_string(),
                seq: 42,
                anchors: Default::default(),
                at: Timestamp::now(),
                started: None,
            };
            for _ in 0..2 {
                h.service
                    .read_run_reports(
                        RunKind::Test,
                        FreshWindow::around(cause.at),
                        crate::collection::RunOrigin::Event(&cause),
                        h.tmp.path(),
                    )
                    .await;
            }
            assert_eq!(
                collector_run(&h, "tests.junit").await,
                Some(("ok".into(), None))
            );
            let recorded = h.db.read(move |c| {
                c.query_row(
                    "SELECT r.extension, r.contribution, r.cause_event_id,
                            r.wall_ms IS NOT NULL, r.cpu_ms IS NULL AND r.peak_bytes IS NULL AND r.ai_calls IS NULL
                     FROM collector_checkpoint p JOIN contribution_run r ON r.run_id = p.last_run_id
                     WHERE p.owner = 'oxplow_custom' AND p.id = 'tests.junit'",
                    [],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?, r.get::<_, bool>(3)?, r.get::<_, bool>(4)?)),
                ).map_err(oxplow_db::map_sql_err)
            }).await.unwrap();
            assert_eq!(
                recorded,
                (
                    "oxplow-custom".into(),
                    "oxplow:oxplow/collector?collector=oxplow_custom/tests.junit".into(),
                    cause.event_id,
                    true,
                    true,
                )
            );
            let synced: Vec<serde_json::Value> =
                h.db.read(|c| {
                    let mut stmt = c
                        .prepare("SELECT payload FROM event_log WHERE type = 'collector.synced'")
                        .map_err(oxplow_db::map_sql_err)?;
                    let rows = stmt
                        .query_map([], |r| r.get::<_, String>(0))
                        .map_err(oxplow_db::map_sql_err)?
                        .map(|r| serde_json::from_str(&r.unwrap()).unwrap())
                        .collect();
                    Ok(rows)
                })
                .await
                .unwrap();
            assert_eq!(synced.len(), 1, "a redelivered run records nothing more");
            assert_eq!(synced[0]["collector"], "oxplow_custom/tests.junit");
            assert_eq!(synced[0]["trigger"], "on");
            assert_eq!(synced[0]["status"], "ok");
        }

        /// a program parser reads the report; its output is
        /// lower-trust than a built-in parser's.
        #[cfg(unix)]
        #[tokio::test]
        async fn an_exec_parser_reads_the_report() {
            use std::os::unix::fs::PermissionsExt;
            let h = build(None).await;
            let dir = h.tmp.path();
            let ext_dir = dir.join(".oxplow/extensions/oxplow-custom");
            std::fs::create_dir_all(ext_dir.join("tools")).unwrap();
            let program = ext_dir.join("tools/parse.sh");
            std::fs::write(
                &program,
                "#!/bin/sh\ncat >/dev/null\necho '{\"suites\":[{\"name\":\"s\",\"cases\":[{\"classname\":\"c\",\"name\":\"t\",\"status\":\"passed\"}]}]}'\n",
            )
            .unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(dir.join("out.txt"), "whatever the tool wrote").unwrap();
            let entry = "- { id: tests.parse, records: tests, runtime: exec, entry: tools/parse.sh, report: { path: out.txt }, on: { run: test } }";
            let value: serde_yaml::Value = serde_yaml::from_str(entry).unwrap();
            let (_, errors) = oxplow_config::collectors::parse_collectors(
                &oxplow_config::collectors::Declarer::own(
                    oxplow_config::collectors::PROJECT_EXTENSION,
                ),
                &value,
                &|_| true,
            );
            assert_eq!(errors, Vec::<String>::new());
            declare(&h, vec![entry.to_string()]);
            let service = h.service.clone();
            let root = h.tmp.path().to_path_buf();
            let read = |service: CollectionService| {
                let root = root.clone();
                async move {
                    service
                        .read_run_reports(
                            RunKind::Test,
                            FreshWindow::ending_now(),
                            crate::collection::RunOrigin::Command { turn: Some(TURN) },
                            &root,
                        )
                        .await
                }
            };

            let reads = read(service).await;
            let (tests, source) = reads.tests().expect("the program parsed");
            assert_eq!(tests.suites[0].cases.len(), 1);
            assert_eq!(
                source, "exec:tests.parse",
                "a program's output is lower-trust"
            );
            assert_eq!(collector_run(&h, "tests.parse").await.unwrap().0, "ok");
        }

        /// a report collector is held to the contribution failure policy
        /// (P7.C2): its third failed parse in a row disables it, and a
        /// disabled one reads nothing until a person enables it.
        #[tokio::test]
        async fn three_failed_parses_disable_the_collector() {
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("tests.xml"), "<testsuites><testcase").unwrap();
            declare(
                &h,
                vec![report_collector(
                    "tests.junit",
                    "tests",
                    "oxplow:junit",
                    "tests.xml",
                    "test",
                )],
            );
            let health = crate::contribution_health::ContributionHealth::new(
                h.db.clone(),
                oxplow_domain::vocabulary::VocabularyHandle::core(),
            );
            let key = crate::collector_runner::contribution_key(
                &oxplow_domain::contribution::extension_namespace(
                    oxplow_config::collectors::PROJECT_EXTENSION,
                ),
                "tests.junit",
            );
            for n in 1..=3 {
                assert_eq!(
                    health.disabled_reason(&key).await.unwrap(),
                    None,
                    "before failure {n}"
                );
                run_reads(&h, RunKind::Test).await;
                assert_eq!(collector_run(&h, "tests.junit").await.unwrap().0, "failed");
            }
            assert!(health.disabled_reason(&key).await.unwrap().is_some());
            // A good report now isn't read: the collector is off.
            std::fs::write(h.tmp.path().join("tests.xml"), JUNIT_ONE).unwrap();
            let off = run_reads(&h, RunKind::Test).await;
            assert!(off.tests().is_none());
            // Its being off is shown on its own: no nudge, no failed capture.
            assert!(off.unread.is_empty(), "{:?}", off.unread);
            assert!(off.coverage_errors.is_empty());
            assert!(matches!(
                h.service
                    .sync_report_collector(
                        &h.thread,
                        oxplow_config::collectors::PROJECT_EXTENSION,
                        "tests.junit",
                        &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
                        Some(TURN)
                    )
                    .await,
                Err(crate::collector_runner::RunCollectorError::Disabled(_))
            ));
        }

        /// `oxplow.collector.sync` runs a collector the project declares.
        #[tokio::test]
        async fn an_undeclared_report_collector_is_not_found() {
            let h = build(None).await;
            assert!(matches!(
                h.service
                    .sync_report_collector(
                        &h.thread,
                        oxplow_config::collectors::PROJECT_EXTENSION,
                        "tests.coverage",
                        &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
                        Some(TURN)
                    )
                    .await,
                Err(crate::collector_runner::RunCollectorError::NotFound)
            ));
        }

        #[tokio::test]
        async fn a_coverage_report_missing_the_changed_lines_has_no_diff() {
            // Report only instruments line 1 (unchanged) → no changed line
            // intersects → NoChangedCoverage.
            let only_line_1 = r#"<?xml version="1.0"?>
<coverage><packages><package name="p"><classes>
  <class name="Foo" filename="src/foo.rs"><lines><line number="1" hits="3"/></lines></class>
</classes></package></packages></coverage>"#;
            let h = build(Some(only_line_1)).await;
            // observe records absolute coverage regardless (Stored)…
            assert!(matches!(
                sync_coverage(&h).await,
                CoverageIngest::Stored { .. }
            ));
            // …but the window's DERIVED diff is empty (line 1 is unchanged), so no
            // diff-coverage observation surfaces for it.
            let rows = h
                .service
                .observations(&h.window(), Some("diff-coverage"))
                .await;
            assert!(
                rows.is_empty(),
                "no changed instrumented lines → no diff observation"
            );
        }

        /// Build a PostToolUse payload for a Bash command.
        fn bash_payload(cmd: &str, exit_code: i64) -> ShellRun<'_> {
            ShellRun {
                command: cmd,
                exit_code: Some(exit_code),
                duration_ms: None,
            }
        }

        /// Run a git subcommand in `dir`, asserting success.
        fn git_in(dir: &std::path::Path, args: &[&str]) {
            let out = std::process::Command::new("git")
                .current_dir(dir)
                .args(args)
                .output()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        /// Commit with a fixed identity (avoids depending on global config).
        fn git_commit(dir: &std::path::Path, message: &str) {
            git_in(
                dir,
                &[
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "user.name=t",
                    "commit",
                    "-q",
                    "-m",
                    message,
                ],
            );
        }

        #[tokio::test]
        async fn on_post_tool_use_nudges_on_report_less_test_run() {
            // A detected test command with no fresh report → nudge returned.
            let h = build(None).await;
            // Configure a test command so the nudge names it.
            {
                let mut cfg = h.service.config.write().unwrap();
                cfg.testing.command = Some("bun run test:collect".into());
            }
            let result = h
                .service
                .on_shell_run(
                    &h.thread,
                    bash_payload("bun test --watch false", 0),
                    crate::collection::RunOrigin::Command { turn: Some(TURN) },
                )
                .await
                .unwrap();
            let nudge = result.expect("nudge returned for report-less run");
            assert!(
                nudge.contains("bun run test:collect"),
                "nudge should name the configured test command; got: {nudge}"
            );
            // A report-LESS run produces no parseable counts, so the substrate
            // records no test sample → the window shows no test-run row
            // for it. The report-less *nudge* is what surfaces the run
            // to the agent; the command-only "ran-record" marker is retired.
            let obs = h.service.observations(&h.window(), Some("test-run")).await;
            assert!(obs.is_empty(), "no substrate row for a report-less run");
            // The fired nudge also records an `oxplow.nudge` event FACT,
            // subject = the nudge kind (the legacy sample is gone, T-E2).
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let measure = facts
                .get_measure("oxplow.nudge")
                .await
                .unwrap()
                .expect("nudge measure seeded by V46");
            let fired = facts.facts_for_measure(measure.id).await.unwrap();
            assert_eq!(fired.len(), 1, "one nudge fact per fired nudge");
            assert_eq!(fired[0].value, 1.0);
            assert_eq!(fired[0].subject_kind.as_deref(), Some("oxplow/nudge"));
            assert_eq!(
                fired[0].subject.as_deref(),
                Some("oxplow:oxplow/nudge?kind=report-less-run")
            );
        }

        #[tokio::test]
        async fn coverage_def_carries_target_thresholds_from_data() {
            // the 50/80 ramp lives on the definition (data), so the
            // renderer colors red/green from it and the nudge fires below target
            // — no hardcoded UI constant.
            let h = build_full(Some(COBERTURA_50PCT), true).await;
            sync_coverage(&h).await;
            // The policy rides the producer SPEC (T-E2: the legacy definition
            // write is gone) — seeded by seed_catalog.
            for spec in crate::test_fixtures::foundation_producer_specs() {
                oxplow_db::SqliteFactStore::new(h.db.clone())
                    .upsert_spec(spec)
                    .await
                    .unwrap();
            }
            let spec = oxplow_db::SqliteFactStore::new(h.db.clone())
                .get_spec("oxplow.coverage.abs_pct")
                .await
                .unwrap()
                .expect("coverage spec seeded");
            assert_eq!(spec.target, Some(80.0), "target in data");
            assert_eq!(spec.fail_at, Some(50.0), "fail floor in data");
            assert_eq!(spec.direction, "higher-better");
        }

        /// The project's own runner writing no report means it never got
        /// to the tests (a compile error, a timeout, a pipe cut short), so
        /// "run the project's runner" has nothing to add — and the one
        /// nudge a request gets stays for a run that needs it.
        #[tokio::test]
        async fn no_nudge_when_the_configured_runner_wrote_no_report() {
            let h = build(None).await;
            {
                let mut cfg = h.service.config.write().unwrap();
                cfg.testing.command = Some("bun run test:collect".into());
                cfg.testing.fast_command = Some("bun run test:fast".into());
                cfg.testing.run_patterns = vec!["test:fast".into()];
            }
            let run = |cmd: &'static str| {
                let svc = h.service.clone();
                let thread = h.thread;
                async move {
                    svc.on_shell_run(
                        &thread,
                        bash_payload(cmd, 101),
                        crate::collection::RunOrigin::Command { turn: Some(TURN) },
                    )
                    .await
                    .unwrap()
                }
            };
            assert_eq!(run("bun run test:fast -p oxplow-app foo").await, None);
            let nudge = run("cargo test -p oxplow-app").await.expect("still nudged");
            assert!(nudge.contains("`bun run test:fast`"), "{nudge}");
            assert!(!nudge.contains("cargo test -p"), "no echo: {nudge}");
        }

        #[tokio::test]
        async fn on_post_tool_use_no_nudge_when_report_produced() {
            // A detected test command that regenerated a fresh JUnit report →
            // no nudge. We read the run's reports directly: this
            // exercises exactly the branch that suppresses the nudge
            // (produced_report is true).
            let h = build(None).await;
            std::fs::write(
                h.tmp.path().join("tests.xml"),
                r#"<testsuites><testsuite name="suite"><testcase classname="c" name="t1"/></testsuite></testsuites>"#,
            )
            .unwrap();
            declare(
                &h,
                vec![report_collector(
                    "r0",
                    "tests",
                    "oxplow:junit",
                    "tests.xml",
                    "test",
                )],
            );
            // Just written, so inside a window ending now.
            let report = run_reads(&h, RunKind::Test)
                .await
                .tests()
                .map(|(r, s)| (r.clone(), s));
            assert!(report.is_some(), "fresh JUnit report should be merged");
            // When produced_report is true, mark_nudged is never called.
            // Directly verify: set the nudge flag manually, confirm it was
            // only set once the test asks for it (i.e. nudge didn't fire).
            let nudged = h
                .service
                .nudges
                .has_fired(oxplow_db::OnceScope::request(1, 1), "report-less-run")
                .await
                .unwrap();
            assert!(
                !nudged,
                "nudge should not have fired when a report was produced"
            );
        }

        #[tokio::test]
        async fn a_run_delivered_after_its_window_fires_no_nudge() {
            // A redelivery (crash before the checkpoint, a retried dead
            // letter, a backlog) of a report-less test run judged now would
            // nudge; judged at its own time it can't be judged at all.
            let h = build(None).await;
            let old =
                Timestamp::from_unix_ms(Timestamp::now().unix_ms() - 2 * REPORT_FRESH_WINDOW_MS);
            let cause = RunCause {
                event_id: "evt-late".into(),
                seq: 0,
                anchors: in_turn(),
                at: old,
                started: None,
            };
            let result = h
                .service
                .on_shell_run(
                    &h.thread,
                    bash_payload("bun test --watch false", 0),
                    crate::collection::RunOrigin::Event(&cause),
                )
                .await
                .unwrap();
            assert_eq!(result, None);
            assert!(!h
                .service
                .nudges
                .has_fired(
                    oxplow_db::OnceScope::request(h.thread.value(), 1),
                    "report-less-run"
                )
                .await
                .unwrap());
        }

        /// The report-less-run nudge is once per request: a second report-less
        /// run in the same request says nothing, and the next request is
        /// nudged again.
        #[tokio::test]
        async fn the_report_less_run_nudge_fires_once_per_request() {
            let h = build(None).await;
            h.service.config.write().unwrap().testing.fast_command =
                Some("bun run test:fast".into());
            let thread = h.thread.value();
            h.service
                .nudges
                .database()
                .transaction(move |tx| {
                    tx.execute_batch(&format!(
                        "INSERT INTO request (id, thread_id) VALUES (71, {thread}), (72, {thread});
                         INSERT INTO agent_turn (id, thread_id, prompt, started_at, request_id) VALUES
                           (701, {thread}, 'p', 'a', 71), (702, {thread}, 'p', 'a', 71),
                           (703, {thread}, 'p', 'a', 72);"
                    ))
                    .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap();
            let run = |turn: i64| {
                let h = &h;
                async move {
                    h.service
                        .on_shell_run(
                            &h.thread,
                            bash_payload("bun test --watch false", 0),
                            crate::collection::RunOrigin::Command { turn: Some(turn) },
                        )
                        .await
                        .unwrap()
                }
            };
            assert!(run(701).await.is_some(), "the first run in request 71");
            assert!(run(702).await.is_none(), "once per request, whichever turn");
            assert!(run(703).await.is_some(), "the next request is nudged again");
        }

        /// A report-less run with no request (a turn that belongs to none)
        /// is nudged once per thread.
        #[tokio::test]
        async fn a_report_less_run_with_no_request_is_nudged_once_per_thread() {
            let h = build(None).await;
            h.service.config.write().unwrap().testing.fast_command =
                Some("bun run test:fast".into());
            let run = || async {
                h.service
                    .on_shell_run(
                        &h.thread,
                        bash_payload("bun test --watch false", 0),
                        crate::collection::RunOrigin::Command { turn: None },
                    )
                    .await
                    .unwrap()
            };
            assert!(run().await.is_some(), "the first run, no request");
            assert!(run().await.is_none(), "once per thread without a request");
        }

        /// when the run's reports weren't read because a collector
        /// failed (or is disabled, or awaits approval), the nudge says so —
        /// not "run the tests again", which the agent just did — and a
        /// coverage collector that didn't run leaves a failed capture.
        #[tokio::test]
        async fn a_run_whose_collector_failed_says_why() {
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("r.xml"), "not junit").unwrap();
            std::fs::write(h.tmp.path().join("cov.xml"), "<coverage").unwrap();
            declare(
                &h,
                vec![
                    report_collector("tests.junit", "tests", "oxplow:junit", "r.xml", "test"),
                    report_collector(
                        "tests.cov",
                        "coverage",
                        "oxplow:cobertura",
                        "cov.xml",
                        "test",
                    ),
                ],
            );
            let msg = h
                .service
                .on_shell_run(
                    &h.thread,
                    bash_payload("bun test", 0),
                    crate::collection::RunOrigin::Command { turn: Some(TURN) },
                )
                .await
                .unwrap()
                .expect("a nudge");
            assert!(msg.contains("tests.junit"), "{msg}");
            assert!(msg.contains("tests.cov"), "{msg}");
            assert!(!msg.contains("produced no report"), "{msg}");
            let failed: i64 =
                h.db.transaction(|tx| {
                    tx.query_row(
                        "SELECT count(*) FROM metric_capture \
                         WHERE producer = 'coverage' AND status = 'failed'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap();
            assert_eq!(failed, 1);
        }

        #[tokio::test]
        async fn on_post_tool_use_nudge_fires_once_in_a_request() {
            // The nudge is at most once per request — second no-report run
            // in the same turn returns None.
            let h = build(None).await;
            h.service.config.write().unwrap().testing.fast_command =
                Some("bun run test:fast".into());
            {
                let mut cfg = h.service.config.write().unwrap();
                cfg.testing.command = Some("bun run test:collect".into());
            }
            let payload = bash_payload("bun test", 0);
            let first = h
                .service
                .on_shell_run(
                    &h.thread,
                    payload,
                    crate::collection::RunOrigin::Command { turn: Some(TURN) },
                )
                .await
                .unwrap();
            assert!(first.is_some(), "first report-less run should nudge");
            let second = h
                .service
                .on_shell_run(
                    &h.thread,
                    payload,
                    crate::collection::RunOrigin::Command { turn: Some(TURN) },
                )
                .await
                .unwrap();
            assert!(
                second.is_none(),
                "second run in same request must not nudge again"
            );
        }

        #[tokio::test]
        async fn report_less_run_persists_one_nudge_and_dedup_doesnt_double_store() {
            // A report-less run persists exactly one `report-less-run` nudge
            // row tagged with kind + message + trigger; the one-shot dedup
            // means a second run in the same request stores nothing more.
            let h = build(None).await;
            {
                let mut cfg = h.service.config.write().unwrap();
                cfg.testing.command = Some("bun run test:collect".into());
            }
            let payload = bash_payload("bun test --watch false", 0);
            h.service
                .on_shell_run(
                    &h.thread,
                    payload,
                    crate::collection::RunOrigin::Command { turn: Some(TURN) },
                )
                .await
                .unwrap()
                .expect("first run nudges");
            let rows = h.nudges.list_for_thread("thr1").await.unwrap();
            assert_eq!(rows.len(), 1, "exactly one nudge persisted");
            assert_eq!(rows[0].kind, "report-less-run");
            assert_eq!(rows[0].audience, oxplow_db::Audience::Person);
            assert!(h
                .nudges
                .take_for_agent(&h.thread.to_string(), usize::MAX)
                .await
                .unwrap()
                .is_empty());
            assert!(rows[0].message.contains("bun run test:collect"));
            assert_eq!(rows[0].trigger.as_deref(), Some("bun test --watch false"));
            assert_eq!(rows[0].request_id.as_deref(), Some("req1"));

            // Dual-written into the durable fact layer: one fact on
            // the `oxplow.nudge` event measure so Sum() reconstructs the fired
            // count (the `agent.nudges.fired` spec).
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let measure = facts
                .get_measure("oxplow.nudge")
                .await
                .unwrap()
                .expect("nudge measure seeded by V46");
            let nudge_facts = facts.facts_for_measure(measure.id).await.unwrap();
            assert_eq!(nudge_facts.len(), 1, "one nudge fact");
            assert_eq!(nudge_facts[0].value, 1.0);
            assert_eq!(
                nudge_facts[0].subject.as_deref(),
                Some("oxplow:oxplow/nudge?kind=report-less-run")
            );

            // Second run is deduped (returns None) and stores nothing more.
            let second = h
                .service
                .on_shell_run(
                    &h.thread,
                    payload,
                    crate::collection::RunOrigin::Command { turn: Some(TURN) },
                )
                .await
                .unwrap();
            assert!(second.is_none(), "second run deduped");
            let rows = h.nudges.list_for_thread("thr1").await.unwrap();
            assert_eq!(rows.len(), 1, "deduped nudge must not double-store");
        }

        #[tokio::test]
        async fn on_post_tool_use_no_nudge_for_non_test_command() {
            // A non-test Bash command → no nudge, no observation.
            let h = build(None).await;
            let result = h
                .service
                .on_shell_run(
                    &h.thread,
                    bash_payload("cargo build", 0),
                    crate::collection::RunOrigin::Command { turn: Some(TURN) },
                )
                .await
                .unwrap();
            assert!(result.is_none());
            let obs = h.service.observations(&h.window(), Some("test-run")).await;
            assert!(obs.is_empty());
        }

        #[tokio::test]
        async fn no_missing_report_notice_without_collection_configuration() {
            let h = build(None).await;
            // No test command and no report collectors by default.
            let result = h
                .service
                .on_shell_run(
                    &h.thread,
                    bash_payload("bun test", 0),
                    crate::collection::RunOrigin::Command { turn: Some(TURN) },
                )
                .await
                .unwrap();
            assert!(result.is_none());
            assert!(h.nudges.list_for_thread("thr1").await.unwrap().is_empty());
        }

        #[tokio::test]
        async fn merged_test_reports_union_suites_from_several_stacks() {
            let h = build(None).await;
            // Two JUnit reports from different stacks, both written now.
            std::fs::write(
                h.tmp.path().join("rust.xml"),
                r#"<testsuites><testsuite name="rust-crate"><testcase classname="c" name="t1"/></testsuite></testsuites>"#,
            )
            .unwrap();
            std::fs::write(
                h.tmp.path().join("front.xml"),
                r#"<testsuites><testsuite name="frontend"><testcase classname="d" name="t2"/></testsuite></testsuites>"#,
            )
            .unwrap();
            // Just written, so inside a window ending now.
            declare(
                &h,
                vec![
                    report_collector("r0", "tests", "oxplow:junit", "rust.xml", "test"),
                    report_collector("r1", "tests", "oxplow:junit", "front.xml", "test"),
                ],
            );
            let reads = run_reads(&h, RunKind::Test).await;
            let (merged, source) = reads.tests().expect("both fresh reports merged");
            let names: Vec<&str> = merged.suites.iter().map(|s| s.name.as_str()).collect();
            assert!(
                names.contains(&"rust-crate") && names.contains(&"frontend"),
                "merged suites from both stacks; got {names:?}"
            );
            // Both stacks use the in-process junit collector → not exec-tagged.
            assert_eq!(source, "post-tool-bash");
        }

        const CLIPPY_JSON: &str = "{\"reason\":\"compiler-message\",\"message\":{\"message\":\"unused\",\"code\":{\"code\":\"unused_variables\"},\"level\":\"warning\",\"spans\":[{\"file_name\":\"src/foo.rs\",\"line_start\":3,\"column_start\":9,\"is_primary\":true}]}}\n{\"reason\":\"compiler-message\",\"message\":{\"message\":\"boom\",\"code\":{\"code\":\"E0308\"},\"level\":\"error\",\"spans\":[{\"file_name\":\"src/bar.rs\",\"line_start\":1,\"column_start\":1,\"is_primary\":true}]}}\n";

        #[tokio::test]
        async fn a_recorded_static_analysis_is_its_turns() {
            let h = build(None).await;
            let report = oxplow_coverage::AnalysisReport {
                findings: vec![
                    oxplow_coverage::AnalysisFinding {
                        path: "src/a.rs".into(),
                        line: Some(1),
                        column: None,
                        severity: oxplow_coverage::Severity::Error,
                        rule: Some("E0308".into()),
                        message: "boom".into(),
                    },
                    oxplow_coverage::AnalysisFinding {
                        path: "src/a.rs".into(),
                        line: Some(2),
                        column: None,
                        severity: oxplow_coverage::Severity::Warning,
                        rule: None,
                        message: "meh".into(),
                    },
                ],
            };
            let id = h
                .service
                .record_static_analysis(
                    &h.thread,
                    "cargo clippy",
                    Some(&report),
                    &["clippy".to_string()],
                    "analysis-report",
                    Some(TURN),
                )
                .await
                .unwrap();
            // the id is the run's real capture.
            let capture = h.service.facts.get_capture(id.unwrap()).await.unwrap();
            assert_eq!(capture.map(|c| c.producer), Some("clippy".to_string()));
            let rows = h
                .service
                .observations(&h.window(), Some("static-analysis"))
                .await;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].provenance, "observed");
            // metric = error+warning count (lower = better).
            assert_eq!(rows[0].metric_value, Some(2.0));
            let payload: serde_json::Value =
                serde_json::from_str(rows[0].payload_json.as_deref().unwrap()).unwrap();
            assert_eq!(payload["errorCount"], 1);
            assert_eq!(payload["warningCount"], 1);
            assert_eq!(payload["analyzer"], "clippy");
            assert_eq!(payload["findings"][0]["rule"], "E0308");
        }

        #[tokio::test]
        async fn record_static_analysis_mirrors_into_metric_substrate() {
            let h = build(None).await;
            let report = oxplow_coverage::AnalysisReport {
                findings: vec![
                    oxplow_coverage::AnalysisFinding {
                        path: "src/a.rs".into(),
                        line: Some(10),
                        column: Some(3),
                        severity: oxplow_coverage::Severity::Error,
                        rule: Some("E0308".into()),
                        message: "boom".into(),
                    },
                    oxplow_coverage::AnalysisFinding {
                        path: "src/a.rs".into(),
                        line: Some(2),
                        column: None,
                        severity: oxplow_coverage::Severity::Warning,
                        rule: None,
                        message: "meh".into(),
                    },
                ],
            };
            h.service
                .record_static_analysis(
                    &h.thread,
                    "cargo clippy",
                    Some(&report),
                    &["clippy".to_string()],
                    "analysis-report",
                    Some(TURN),
                )
                .await
                .unwrap();

            // The analysis CAPTURE carries the verbatim payload in its detail
            // envelope (T-E1/T-E2 — the legacy samples + findings are gone).
            let caps = oxplow_db::SqliteFactStore::new(h.db.clone())
                .captures_in_window_by_trigger(
                    h.thread.value(),
                    "on-report",
                    Timestamp::from_unix_ms(0),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(caps.len(), 1, "one analysis run capture");
            assert_eq!(caps[0].producer, "clippy");
            let envelope: serde_json::Value =
                serde_json::from_str(caps[0].detail_json.as_deref().unwrap()).unwrap();
            assert_eq!(envelope["kind"], "analysis-detail");
            assert_eq!(envelope["payload"]["errorCount"], 1);
            assert_eq!(envelope["payload"]["warningCount"], 1);

            // The durable fact layer: one
            // `oxplow.lint_hit` fact per finding, reported severity/rule/detail
            // in the dedicated columns + the file location on the fact.
            let facts = oxplow_db::SqliteFactStore::new(h.db.clone());
            let measure = facts
                .get_measure("oxplow.lint_hit")
                .await
                .unwrap()
                .expect("lint_hit measure seeded by V43");
            let hits = facts.facts_for_measure(measure.id).await.unwrap();
            assert_eq!(hits.len(), 2, "one fact per lint hit");
            assert!(hits.iter().all(|f| f.value == 1.0), "each hit counts as 1");
            let err_hit = hits
                .iter()
                .find(|f| f.rule.as_deref() == Some("E0308"))
                .expect("the error hit landed as a fact");
            assert_eq!(err_hit.severity.as_deref(), Some("error"));
            // A bulk read leaves the message out; it is asked for by id.
            assert_eq!(err_hit.detail, None);
            let details = facts.fact_details(vec![err_hit.id]).await.unwrap();
            assert_eq!(details.get(&err_hit.id).map(String::as_str), Some("boom"));
            assert_eq!(err_hit.path.as_deref(), Some("src/a.rs"));
            assert_eq!(err_hit.line, Some(10));
            assert_eq!(
                err_hit.subject.as_deref(),
                Some("oxplow:oxplow/file?path=src/a.rs")
            );
        }

        #[tokio::test]
        async fn record_static_analysis_command_only_produces_no_substrate_row() {
            // an analyzer that ran but produced no parseable report has
            // no metric to record, so the substrate has no static-analysis row
            // (the legacy "ran-record" marker is retired — a parseable report is
            // what surfaces analysis now).
            let h = build(None).await;
            let recorded = h
                .service
                .record_static_analysis(
                    &h.thread,
                    "cargo clippy",
                    None,
                    &[],
                    "analysis-report",
                    Some(TURN),
                )
                .await
                .unwrap();
            // nothing was recorded, so there's no run to claim.
            assert_eq!(recorded, None);
            let rows = h
                .service
                .observations(&h.window(), Some("static-analysis"))
                .await;
            assert!(
                rows.is_empty(),
                "no substrate row for a report-less analyzer run"
            );
        }

        #[tokio::test]
        async fn merged_analysis_reports_union_findings() {
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("clippy.json"), CLIPPY_JSON).unwrap();
            // Just written, so inside a window ending now.
            declare(
                &h,
                vec![report_collector(
                    "r0",
                    "analysis",
                    "oxplow:clippy",
                    "clippy.json",
                    "analysis",
                )],
            );
            let reads = run_reads(&h, RunKind::Analysis).await;
            let (merged, source) = reads.analysis().expect("fresh clippy report merged");
            assert_eq!(merged.findings.len(), 2);
            assert_eq!(source, "analysis-report");
            assert_eq!(reads.analyzers, vec!["r0".to_string()]);
        }

        // `eslint -f json`: errors (severity 2) + a warning (severity 1)
        // across two filePaths, plus one null ruleId (parser error → no rule).
        const ESLINT_JSON: &str = r#"[
          { "filePath": "src/a.ts", "messages": [
            { "ruleId": "no-unused-vars", "severity": 2, "line": 3, "column": 7, "message": "x is unused" },
            { "ruleId": "eqeqeq", "severity": 1, "line": 9, "column": 5, "message": "use ===" }
          ] },
          { "filePath": "src/b.ts", "messages": [
            { "ruleId": null, "severity": 2, "line": 1, "column": 1, "message": "Parsing error" }
          ] }
        ]"#;

        #[tokio::test]
        async fn an_eslint_report_stores_static_analysis() {
            // End-to-end TS path: the bundled eslint parser → store, through
            // the real service entry point (not just the golden parser test).
            let h = build(None).await;
            std::fs::write(h.tmp.path().join("eslint.json"), ESLINT_JSON).unwrap();
            declare(
                &h,
                vec![report_collector(
                    "lint.eslint",
                    "analysis",
                    "oxplow:eslint",
                    "eslint.json",
                    "analysis",
                )],
            );
            let outcome = match h
                .service
                .sync_report_collector(
                    &h.thread,
                    oxplow_config::collectors::PROJECT_EXTENSION,
                    "lint.eslint",
                    &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
                    Some(TURN),
                )
                .await
                .unwrap()
            {
                ReportSync::Analysis(a) => a,
                other => panic!("{other:?}"),
            };
            match outcome {
                AnalysisIngest::Stored {
                    error_count,
                    warning_count,
                    info_count,
                    note_count,
                    findings,
                    ..
                } => {
                    assert_eq!(error_count, 2);
                    assert_eq!(warning_count, 1);
                    assert_eq!(info_count, 0);
                    assert_eq!(note_count, 0);
                    assert_eq!(findings, 3);
                }
                other => panic!("expected Stored, got {other:?}"),
            }
            // The observation landed in the turn's window with the expected
            // findings list + counts, provenance observed, analyzer label.
            let rows = h
                .service
                .observations(&h.window(), Some("static-analysis"))
                .await;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].provenance, "observed");
            assert_eq!(rows[0].source, "analysis-report");
            // metric = error+warning count (lower = better).
            assert_eq!(rows[0].metric_value, Some(3.0));
            let payload: serde_json::Value =
                serde_json::from_str(rows[0].payload_json.as_deref().unwrap()).unwrap();
            assert_eq!(payload["errorCount"], 2);
            assert_eq!(payload["warningCount"], 1);
            assert_eq!(payload["analyzer"], "lint.eslint");
            let findings = payload["findings"].as_array().unwrap();
            assert_eq!(findings.len(), 3);
            assert_eq!(findings[0]["path"], "src/a.ts");
            assert_eq!(findings[0]["rule"], "no-unused-vars");
            assert_eq!(findings[0]["severity"], "error");
            // null ruleId → no rule on that finding.
            assert_eq!(findings[2]["path"], "src/b.ts");
            assert!(findings[2]["rule"].is_null());
        }

        #[tokio::test]
        async fn an_analysis_report_stores_with_no_baseline() {
            // Findings are ABSOLUTE (current-file), not diff-relative like
            // coverage — so a window with no start snapshot must still store
            // (pin = None), matching the passive ride-along. Regression guard
            // for the dropped baseline gate.
            let h = build(None).await;
            let no_base = Window {
                start_snapshot_id: None,
                ..h.window()
            };

            std::fs::write(h.tmp.path().join("eslint.json"), ESLINT_JSON).unwrap();
            declare(
                &h,
                vec![report_collector(
                    "lint.eslint",
                    "analysis",
                    "oxplow:eslint",
                    "eslint.json",
                    "analysis",
                )],
            );
            let outcome = match h
                .service
                .sync_report_collector(
                    &h.thread,
                    oxplow_config::collectors::PROJECT_EXTENSION,
                    "lint.eslint",
                    &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
                    Some(TURN),
                )
                .await
                .unwrap()
            {
                ReportSync::Analysis(a) => a,
                other => panic!("{other:?}"),
            };
            match outcome {
                AnalysisIngest::Stored { findings, .. } => assert_eq!(findings, 3),
                other => panic!("expected Stored with no baseline, got {other:?}"),
            }
            // The observation landed, pinned to a take of the code the
            // analyzer ran on — not to the window's (missing) start.
            let rows = h
                .service
                .observations(&no_base, Some("static-analysis"))
                .await;
            assert_eq!(rows.len(), 1);
            let pinned = rows[0].local_snapshot_id.expect("pinned");
            assert_ne!(pinned, h.start_snapshot, "not the window's bracket");
        }

        /// an analysis run delivered after its turn ended is that
        /// turn's — the capture is stamped with the turn its event names.
        #[tokio::test]
        async fn a_late_analysis_is_stamped_with_its_events_turn() {
            let h = build(None).await;
            let report = oxplow_coverage::AnalysisReport {
                findings: vec![oxplow_coverage::AnalysisFinding {
                    path: "src/a.rs".into(),
                    line: Some(1),
                    column: None,
                    severity: oxplow_coverage::Severity::Error,
                    rule: Some("E0308".into()),
                    message: "boom".into(),
                }],
            };
            let cause = RunCause {
                event_id: "evt-late-lint".into(),
                seq: 0,
                anchors: in_turn(),
                at: Timestamp::now(),
                started: None,
            };
            let run = h
                .service
                .record_static_analysis_caused(
                    &h.thread,
                    "eslint .",
                    Some(&report),
                    &["eslint".into()],
                    "analysis-report",
                    RunOrigin::Event(&cause),
                )
                .await
                .unwrap()
                .expect("a capture");
            let stamped: Option<i64> = h
                .service
                .facts
                .database()
                .read(move |c| {
                    c.query_row(
                        "SELECT turn_id FROM metric_capture WHERE id = ?1",
                        [run],
                        |r| r.get(0),
                    )
                    .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap();
            assert_eq!(stamped, Some(TURN));
        }

        /// Each run of an analyzer is its own, also one that found what an
        /// earlier one did: clean, broken, clean again ends clean. One run
        /// delivered twice is one.
        #[tokio::test]
        async fn a_run_that_finds_what_an_earlier_one_did_is_recorded() {
            let h = build(None).await;
            let clean = oxplow_coverage::AnalysisReport { findings: vec![] };
            let analyzers = ["eslint".to_string()];
            let mut runs = Vec::new();
            for event in ["evt-1", "evt-2", "evt-2"] {
                let cause = RunCause {
                    event_id: event.into(),
                    seq: 0,
                    anchors: in_turn(),
                    at: Timestamp::now(),
                    started: None,
                };
                let run = h.service.record_static_analysis_caused(
                    &h.thread,
                    "eslint .",
                    Some(&clean),
                    &analyzers,
                    "analysis-report",
                    RunOrigin::Event(&cause),
                );
                runs.push(run.await.unwrap().expect("a capture"));
            }
            assert_ne!(runs[0], runs[1]);
            assert_eq!(runs[1], runs[2]);
        }

        /// a report path or a parser entry that a symlink takes
        /// outside the checkout is refused before anything is read — a
        /// repo can't point a collector at a file of the person's.
        #[cfg(unix)]
        #[tokio::test]
        async fn a_report_or_parser_outside_the_checkout_is_refused() {
            let h = build(None).await;
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(outside.path().join("secret"), "[]").unwrap();
            std::fs::write(outside.path().join("p.jq"), ".").unwrap();
            std::fs::create_dir_all(h.tmp.path().join("reports")).unwrap();
            std::os::unix::fs::symlink(
                outside.path().join("secret"),
                h.tmp.path().join("reports/x.json"),
            )
            .unwrap();
            std::fs::write(h.tmp.path().join("reports/ok.json"), ESLINT_JSON).unwrap();
            // The parser's entry is the project extension's own file.
            let ext_dir = h.tmp.path().join(".oxplow/extensions/oxplow-custom");
            std::fs::create_dir_all(&ext_dir).unwrap();
            std::os::unix::fs::symlink(outside.path().join("p.jq"), ext_dir.join("p.jq")).unwrap();
            declare(
                &h,
                vec![
                    report_collector(
                        "lint.report",
                        "analysis",
                        "oxplow:eslint",
                        "reports/x.json",
                        "analysis",
                    ),
                    "- { id: lint.entry, records: analysis, runtime: jaq, entry: p.jq, \
                     report: { path: reports/ok.json, format: json }, \
                     on: { run: analysis } }"
                        .to_string(),
                ],
            );
            let err = h
                .service
                .sync_report_collector(
                    &h.thread,
                    oxplow_config::collectors::PROJECT_EXTENSION,
                    "lint.report",
                    &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
                    Some(TURN),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(&err, crate::collector_runner::RunCollectorError::Failed(m) if m.contains("outside the checkout")),
                "{err:?}"
            );
            // A parser entry that a symlink takes outside the extension isn't
            // loaded at all: there is no such collector to run.
            let err = h
                .service
                .sync_report_collector(
                    &h.thread,
                    oxplow_config::collectors::PROJECT_EXTENSION,
                    "lint.entry",
                    &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
                    Some(TURN),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, crate::collector_runner::RunCollectorError::NotFound),
                "{err:?}"
            );
        }

        /// a by-hand run of a collector whose report isn't there
        /// says so; nothing ran, so nothing is recorded.
        #[tokio::test]
        async fn a_missing_report_is_named() {
            let h = build(None).await;
            declare(
                &h,
                vec![report_collector(
                    "lint.eslint",
                    "analysis",
                    "oxplow:eslint",
                    "nope.json",
                    "analysis",
                )],
            );
            let err = h
                .service
                .sync_report_collector(
                    &h.thread,
                    oxplow_config::collectors::PROJECT_EXTENSION,
                    "lint.eslint",
                    &RunContext::core(oxplow_domain::Actor::Human, Mode::External),
                    Some(TURN),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(&err, crate::collector_runner::RunCollectorError::Failed(m) if m.contains("nope.json")),
                "{err:?}"
            );
        }

        #[tokio::test]
        async fn on_post_tool_use_handles_a_report_less_analysis_command() {
            // A clippy command with no fresh report: the hook runs cleanly and
            // (no test patterns) returns no nudge. a report-less analyzer
            // run records no substrate row (a parseable report is what surfaces
            // analysis now).
            let h = build(None).await;
            let result = h
                .service
                .on_shell_run(
                    &h.thread,
                    bash_payload("cargo clippy --workspace --all-targets", 0),
                    crate::collection::RunOrigin::Command { turn: Some(TURN) },
                )
                .await
                .unwrap();
            // No test patterns matched → no test nudge.
            assert!(result.is_none());
            assert!(h
                .service
                .observations(&h.window(), Some("static-analysis"))
                .await
                .is_empty());
            assert!(h
                .service
                .observations(&h.window(), Some("test-run"))
                .await
                .is_empty());
        }
    }
}
