//! Layer-1 **container-parse helpers** — the host-owned, reusable functions a
//! collector's script uses to turn a raw report into a generic JSON value it can
//! reshape. These are the *trustworthy* half of the two-layer model: they are
//! compiled into oxplow, do no I/O, and are shared by every script runtime
//! (jaq / Starlark). A script receives values, never the filesystem — which is
//! what keeps an in-process parse deterministic and `observed`-eligible.
//!
//! All helpers return [`serde_json::Value`] (the lingua franca every runtime
//! adapts to) or a [`HelperError`].
//!
//! ## XML representation
//!
//! [`parse_xml`] produces an **explicit, ordered** tree — deliberately not the
//! lossy `@attr` / `#text` convention — so traversal is predictable and
//! repeated children + mixed content survive:
//!
//! ```json
//! { "tag": "testcase",
//!   "attrs": { "name": "t1", "classname": "m" },
//!   "text": "optional, only when non-empty",
//!   "children": [ { "tag": "failure", "attrs": {}, "children": [] } ] }
//! ```
//!
//! `attrs` and `children` are always present (possibly empty); `text` appears
//! only when the element has non-whitespace text.

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use quick_xml::XmlVersion;
use serde_json::{Map, Number, Value};

/// Errors from a container-parse helper. Each wraps the underlying engine's
/// message; helpers never panic on malformed input.
#[derive(Debug, thiserror::Error)]
pub enum HelperError {
    #[error("xml error: {0}")]
    Xml(String),
    #[error("json error: {0}")]
    Json(String),
    #[error("regex error: {0}")]
    Regex(String),
    #[error("xpath error: {0}")]
    XPath(String),
}

/// Parse JSON text into a value (thin wrapper over `serde_json`).
pub fn parse_json(content: &str) -> Result<Value, HelperError> {
    serde_json::from_str(content).map_err(|e| HelperError::Json(e.to_string()))
}

/// `text` as one line of markdown that renders as itself: whitespace runs
/// (newlines too) become one space, markdown's punctuation is escaped, and
/// a line longer than `limit` characters is cut, with an ellipsis, between
/// escapes rather than inside one. For splicing text someone else wrote
/// (an agent's claim, a decision) into a comment or checklist without it
/// adding headings, links or items.
pub fn md_text(text: &str, limit: usize) -> String {
    const PUNCTUATION: &[char] = &['\\', '`', '*', '_', '[', ']', '<', '>', '#', '|'];
    let mut out = String::new();
    let mut len = 0;
    for (i, word) in text.split_whitespace().enumerate() {
        let space = (i > 0).then_some(' ');
        for c in space.into_iter().chain(word.chars()) {
            let width = if PUNCTUATION.contains(&c) { 2 } else { 1 };
            if len + width > limit {
                out.push('…');
                return out;
            }
            if width == 2 {
                out.push('\\');
            }
            out.push(c);
            len += width;
        }
    }
    out
}

/// Split into an array of line strings (line terminators stripped, `\r\n` and
/// `\n` both handled).
pub fn lines(content: &str) -> Value {
    Value::Array(
        content
            .lines()
            .map(|l| Value::String(l.to_string()))
            .collect(),
    )
}

/// Parse an lcov `.info` body into an array of records. Each record is an
/// object mapping a record key (`SF`, `DA`, `FN`, …) to the **array** of its
/// values, because keys like `DA` repeat within one record:
///
/// ```json
/// [ { "SF": ["src/a.rs"], "DA": ["1,1", "2,0"] } ]
/// ```
///
/// Records are delimited by `end_of_record`; a trailing record without that
/// marker is still emitted.
pub fn lcov_records(content: &str) -> Value {
    let mut records: Vec<Value> = Vec::new();
    let mut cur: Map<String, Value> = Map::new();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line == "end_of_record" {
            if !cur.is_empty() {
                records.push(Value::Object(std::mem::take(&mut cur)));
            }
            continue;
        }
        if let Some((key, val)) = line.split_once(':') {
            let entry = cur
                .entry(key.to_string())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(arr) = entry {
                arr.push(Value::String(val.to_string()));
            }
        }
    }
    if !cur.is_empty() {
        records.push(Value::Object(cur));
    }
    Value::Array(records)
}

/// An lcov report as typed coverage, in one linear pass: what the bundled
/// `lcov` collector runs. It reads exactly as `oxplow-config`'s
/// `parsers/lcov.jq` program does over [`lcov_records`] (a test holds them
/// together) without building a record per file and a JSON value per DA
/// line first, which cost seconds on a 12 MB report:
///
/// - a record is the lines up to `end_of_record` (a trailing one counts);
///   its file is its first `SF`, and a record with none is dropped;
/// - a `DA:<line>,<hits>[,…]` instruments `<line>` and covers it when
///   `<hits>` is above 0; a `DA` whose line isn't a whole number is skipped,
///   and a missing or non-numeric hits count is 0;
/// - `BRF`, `BRH`, `FNF` and `FNH` are each the record's first, 0 when it
///   has none or it isn't a whole number;
/// - a file in two records is both: its lines unioned, its counters added.
pub fn lcov_coverage(content: &str) -> oxplow_coverage::CoverageReport {
    use oxplow_coverage::{CoverageReport, FileCoverage};
    use std::collections::BTreeMap;

    /// A number the way jq's `tonumber?` reads one that must be a count.
    fn count(text: &str) -> Option<u32> {
        let n: f64 = text.parse().ok()?;
        (n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= f64::from(u32::MAX))
            .then_some(n as u32)
    }

    #[derive(Default)]
    struct Record {
        any: bool,
        sf: Option<String>,
        instrumented: Vec<u32>,
        covered: Vec<u32>,
        /// BRF, BRH, FNF, FNH: the first of each seen, as read.
        totals: [Option<Option<u32>>; 4],
    }

    fn finish(rec: Record, files: &mut BTreeMap<String, FileCoverage>) {
        let Some(path) = rec.sf else { return };
        let total = |i: usize| rec.totals[i].flatten().unwrap_or(0);
        // A file in two records is both: lcov means their sum.
        let file = files.entry(path).or_insert_with(FileCoverage::default);
        file.instrumented.extend(rec.instrumented);
        file.covered.extend(rec.covered);
        file.branches_found = file.branches_found.saturating_add(total(0));
        file.branches_hit = file.branches_hit.saturating_add(total(1));
        file.functions_found = file.functions_found.saturating_add(total(2));
        file.functions_hit = file.functions_hit.saturating_add(total(3));
    }

    let mut files = BTreeMap::new();
    let mut cur = Record::default();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line == "end_of_record" {
            if cur.any {
                finish(std::mem::take(&mut cur), &mut files);
            }
            continue;
        }
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        cur.any = true;
        match key {
            "SF" => {
                if cur.sf.is_none() {
                    cur.sf = Some(val.to_string());
                }
            }
            "DA" => {
                let mut parts = val.split(',');
                if let Some(n) = parts.next().and_then(count) {
                    cur.instrumented.push(n);
                    let hits: f64 = parts.next().and_then(|h| h.parse().ok()).unwrap_or(0.0);
                    if hits > 0.0 {
                        cur.covered.push(n);
                    }
                }
            }
            "BRF" | "BRH" | "FNF" | "FNH" => {
                let slot = match key {
                    "BRF" => 0,
                    "BRH" => 1,
                    "FNF" => 2,
                    _ => 3,
                };
                if cur.totals[slot].is_none() {
                    cur.totals[slot] = Some(count(val));
                }
            }
            _ => {}
        }
    }
    if cur.any {
        finish(cur, &mut files);
    }
    CoverageReport {
        files,
        sources: Vec::new(),
    }
}

/// Find every match of `pattern` in `text`. Returns an array of matches; each
/// match is an array whose first element is the full match and whose remaining
/// elements are the capture groups (`null` for groups that didn't participate).
pub fn regex_find(pattern: &str, text: &str) -> Result<Value, HelperError> {
    let re = regex::Regex::new(pattern).map_err(|e| HelperError::Regex(e.to_string()))?;
    let mut out: Vec<Value> = Vec::new();
    for caps in re.captures_iter(text) {
        let row: Vec<Value> = (0..caps.len())
            .map(|i| match caps.get(i) {
                Some(m) => Value::String(m.as_str().to_string()),
                None => Value::Null,
            })
            .collect();
        out.push(Value::Array(row));
    }
    Ok(Value::Array(out))
}

/// Evaluate an XPath expression against XML `content`. A node-set yields an
/// array of each node's string value (handy for `//testcase/@name`-style
/// extraction); boolean/number/string results yield the matching scalar. For
/// full tree traversal prefer [`parse_xml`] + the script's own navigation.
pub fn xpath(content: &str, expr: &str) -> Result<Value, HelperError> {
    let package =
        sxd_document::parser::parse(content).map_err(|e| HelperError::XPath(format!("{e:?}")))?;
    let document = package.as_document();
    let value = sxd_xpath::evaluate_xpath(&document, expr)
        .map_err(|e| HelperError::XPath(e.to_string()))?;
    Ok(match value {
        sxd_xpath::Value::Nodeset(ns) => Value::Array(
            ns.document_order()
                .into_iter()
                .map(|n| Value::String(n.string_value()))
                .collect(),
        ),
        sxd_xpath::Value::Boolean(b) => Value::Bool(b),
        sxd_xpath::Value::Number(n) => Number::from_f64(n)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        sxd_xpath::Value::String(s) => Value::String(s),
    })
}

/// Parse XML into the explicit ordered tree documented at the module level.
pub fn parse_xml(content: &str) -> Result<Value, HelperError> {
    let mut reader = Reader::from_str(content);
    let mut stack: Vec<Frame> = Vec::new();
    let mut root: Option<Value> = None;
    loop {
        match reader
            .read_event()
            .map_err(|e| HelperError::Xml(e.to_string()))?
        {
            Event::Start(e) => stack.push(start_frame(&e)?),
            Event::Empty(e) => {
                let frame = start_frame(&e)?;
                finalize(frame, &mut stack, &mut root);
            }
            // quick-xml 0.39 emits each `&entity;` as a separate GeneralRef
            // event, so plain Text is already literal (no unescape needed).
            // Since quick-xml 0.42 events deref to their (already decoded)
            // `str` content — the same raw, non-EOL-normalized text 0.41's
            // `decode()` returned.
            Event::Text(e) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&e);
                }
            }
            Event::CData(e) => {
                if let Some(top) = stack.last_mut() {
                    // CDATA is verbatim — no entity resolution.
                    top.text.push_str(&e);
                }
            }
            Event::GeneralRef(e) => {
                if let Some(top) = stack.last_mut() {
                    if let Some(ch) = e
                        .resolve_char_ref()
                        .map_err(|er| HelperError::Xml(er.to_string()))?
                    {
                        // Numeric character reference (&#60; / &#x3c;).
                        top.text.push(ch);
                    } else {
                        // Named entity. Resolve the predefined five; preserve
                        // anything else verbatim rather than silently dropping.
                        match &*e {
                            "lt" => top.text.push('<'),
                            "gt" => top.text.push('>'),
                            "amp" => top.text.push('&'),
                            "quot" => top.text.push('"'),
                            "apos" => top.text.push('\''),
                            other => {
                                top.text.push('&');
                                top.text.push_str(other);
                                top.text.push(';');
                            }
                        }
                    }
                }
            }
            Event::End(_) => {
                if let Some(frame) = stack.pop() {
                    finalize(frame, &mut stack, &mut root);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    root.ok_or_else(|| HelperError::Xml("no root element".into()))
}

/// A JUnit report as typed test results, in one streaming pass: what the
/// bundled `junit` collector runs. It reads exactly as `oxplow-config`'s
/// `parsers/junit.jq` program does over [`parse_xml`]'s tree (a test holds
/// them together) without building that tree and a JSON copy of it, which
/// held about twenty times the report's size:
///
/// - every `testsuite` is a suite, in document order (a nested one is its
///   own suite, after its parent), named by its `name`;
/// - a suite's cases are its direct `testcase` children; one anywhere else
///   is not read;
/// - a case is failed when a `failure` or `error` is anywhere under it,
///   else skipped when a `skipped` is, else passed;
/// - a failed case's message is the first such element's `message` and its
///   own text (trimmed), joined by a newline, none when both are empty;
/// - `time` is seconds, kept as whole milliseconds (rounded).
pub fn junit_tests(content: &str) -> Result<oxplow_coverage::TestReport, HelperError> {
    use crate::runtime::{TestCaseJson, TestReportJson, TestStatusJson, TestSuiteJson};

    /// What an open element is.
    enum Open {
        Suite(usize),
        Case(Case),
        /// Inside a case: the first failure or error (collecting its text).
        FirstFailure,
        Other,
    }
    struct Case {
        suite: usize,
        classname: String,
        name: String,
        time_ms: Option<u64>,
        failed: bool,
        skipped: bool,
        message: Option<String>,
        text: String,
    }

    fn attr(e: &BytesStart, key: &str) -> Result<Option<String>, HelperError> {
        for a in e.attributes() {
            let a = a.map_err(|er| HelperError::Xml(er.to_string()))?;
            if a.key.as_ref() == key {
                let v = a
                    .normalized_value(XmlVersion::Implicit1_0)
                    .map_err(|er| HelperError::Xml(er.to_string()))?;
                return Ok(Some(v.into_owned()));
            }
        }
        Ok(None)
    }

    let mut suites: Vec<TestSuiteJson> = Vec::new();
    let mut stack: Vec<Open> = Vec::new();
    let mut reader = Reader::from_str(content);

    // An element opens (`Start`) or opens and closes (`Empty`).
    let open = |e: &BytesStart,
                stack: &mut Vec<Open>,
                suites: &mut Vec<TestSuiteJson>|
     -> Result<(), HelperError> {
        let tag = e.name();
        let tag = tag.as_ref();
        let in_case = stack.iter().rev().find_map(|o| match o {
            Open::Case(_) => Some(()),
            _ => None,
        });
        if in_case.is_some() {
            let kind = match tag {
                "failure" | "error" => Some(true),
                "skipped" => Some(false),
                _ => None,
            };
            let mut first_failure = false;
            if let Some(Open::Case(case)) =
                stack.iter_mut().rev().find(|o| matches!(o, Open::Case(_)))
            {
                match kind {
                    Some(true) => {
                        if !case.failed {
                            case.message = attr(e, "message")?;
                            first_failure = true;
                        }
                        case.failed = true;
                    }
                    Some(false) => case.skipped = true,
                    None => {}
                }
            }
            stack.push(if first_failure {
                Open::FirstFailure
            } else {
                Open::Other
            });
            return Ok(());
        }
        match tag {
            "testsuite" => {
                suites.push(TestSuiteJson {
                    name: attr(e, "name")?.unwrap_or_default(),
                    cases: Vec::new(),
                });
                stack.push(Open::Suite(suites.len() - 1));
            }
            "testcase" => match stack.last() {
                Some(Open::Suite(suite)) => {
                    let time_ms = attr(e, "time")?
                        .and_then(|t| t.trim().parse::<f64>().ok())
                        .map(|s| (s * 1000.0).round())
                        .filter(|ms| ms.is_finite() && *ms >= 0.0)
                        .map(|ms| ms as u64);
                    stack.push(Open::Case(Case {
                        suite: *suite,
                        classname: attr(e, "classname")?.unwrap_or_default(),
                        name: attr(e, "name")?.unwrap_or_default(),
                        time_ms,
                        failed: false,
                        skipped: false,
                        message: None,
                        text: String::new(),
                    }));
                }
                _ => stack.push(Open::Other),
            },
            _ => stack.push(Open::Other),
        }
        Ok(())
    };
    let close = |stack: &mut Vec<Open>, suites: &mut Vec<TestSuiteJson>| {
        if let Some(Open::Case(case)) = stack.pop() {
            let message = case.failed.then(|| {
                let text = case.text.trim();
                [case.message.unwrap_or_default().as_str(), text]
                    .iter()
                    .filter(|part| !part.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join("\n")
            });
            suites[case.suite].cases.push(TestCaseJson {
                classname: case.classname,
                name: case.name,
                status: if case.failed {
                    TestStatusJson::Failed
                } else if case.skipped {
                    TestStatusJson::Skipped
                } else {
                    TestStatusJson::Passed
                },
                time_ms: case.time_ms,
                message: message.filter(|m| !m.is_empty()),
            });
        }
    };
    // The text of the case's first failure: its own, up to what a message
    // keeps (the rest is never read).
    let text_of = |stack: &mut [Open], add: &dyn Fn(&mut String)| {
        if matches!(stack.last(), Some(Open::FirstFailure)) {
            if let Some(Open::Case(case)) =
                stack.iter_mut().rev().find(|o| matches!(o, Open::Case(_)))
            {
                if case.text.len() < crate::runtime::MAX_MESSAGE_BYTES {
                    add(&mut case.text);
                }
            }
        }
    };

    let mut seen_root = false;
    loop {
        match reader
            .read_event()
            .map_err(|e| HelperError::Xml(e.to_string()))?
        {
            Event::Start(e) => {
                seen_root = true;
                open(&e, &mut stack, &mut suites)?;
            }
            Event::Empty(e) => {
                seen_root = true;
                open(&e, &mut stack, &mut suites)?;
                close(&mut stack, &mut suites);
            }
            Event::Text(e) => text_of(&mut stack, &|t| t.push_str(&e)),
            Event::CData(e) => text_of(&mut stack, &|t| t.push_str(&e)),
            Event::GeneralRef(e) => {
                let ch = e
                    .resolve_char_ref()
                    .map_err(|er| HelperError::Xml(er.to_string()))?;
                text_of(&mut stack, &|t| push_reference(t, ch, &e));
            }
            Event::End(_) => close(&mut stack, &mut suites),
            Event::Eof => break,
            _ => {}
        }
    }
    if !seen_root {
        return Err(HelperError::Xml("no root element".into()));
    }
    Ok(TestReportJson { suites }.into())
}

/// A `&…;` reference in text: a numeric one as its character, a predefined
/// name as what it stands for, any other kept as written.
fn push_reference(text: &mut String, resolved: Option<char>, name: &str) {
    if let Some(ch) = resolved {
        text.push(ch);
        return;
    }
    match name {
        "lt" => text.push('<'),
        "gt" => text.push('>'),
        "amp" => text.push('&'),
        "quot" => text.push('"'),
        "apos" => text.push('\''),
        other => {
            text.push('&');
            text.push_str(other);
            text.push(';');
        }
    }
}

/// An element under construction while streaming XML events.
struct Frame {
    tag: String,
    attrs: Map<String, Value>,
    text: String,
    children: Vec<Value>,
}

fn start_frame(e: &BytesStart) -> Result<Frame, HelperError> {
    let tag = e.name().as_ref().to_owned();
    let mut attrs = Map::new();
    for a in e.attributes() {
        let a = a.map_err(|er| HelperError::Xml(er.to_string()))?;
        let key = a.key.as_ref().to_owned();
        // quick-xml 0.41 deprecated `unescape_value()` in favour of the
        // spec-named `normalized_value()`. `Implicit1_0` reproduces the old
        // method exactly — its body was
        // `normalized_value_with(Implicit1_0, 1, resolve_predefined_entity)`,
        // which is what `normalized_value(Implicit1_0)` calls.
        let val = a
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|er| HelperError::Xml(er.to_string()))?
            .into_owned();
        attrs.insert(key, Value::String(val));
    }
    Ok(Frame {
        tag,
        attrs,
        text: String::new(),
        children: Vec::new(),
    })
}

fn finalize(frame: Frame, stack: &mut [Frame], root: &mut Option<Value>) {
    let value = frame_to_value(frame);
    match stack.last_mut() {
        Some(parent) => parent.children.push(value),
        None => *root = Some(value),
    }
}

fn frame_to_value(frame: Frame) -> Value {
    let mut obj = Map::new();
    obj.insert("tag".into(), Value::String(frame.tag));
    obj.insert("attrs".into(), Value::Object(frame.attrs));
    let text = frame.text.trim();
    if !text.is_empty() {
        obj.insert("text".into(), Value::String(text.to_string()));
    }
    obj.insert("children".into(), Value::Array(frame.children));
    Value::Object(obj)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_json_round_trips() {
        let v = parse_json(r#"{"a":1,"b":["x"]}"#).expect("valid json");
        assert_eq!(v["a"], serde_json::json!(1));
        assert_eq!(v["b"][0], serde_json::json!("x"));
        assert!(parse_json("{not json").is_err());
    }

    /// Text spliced into markdown stays one inert line: whitespace runs
    /// (newlines too) become a space, markdown punctuation is escaped, and
    /// a long one is cut at `limit` characters — never mid-escape.
    #[test]
    fn md_text_is_one_inert_line() {
        assert_eq!(
            md_text("a\n# b  [c](d) *e* `f` <g> |h| _i_ \\", 300),
            "a \\# b \\[c\\](d) \\*e\\* \\`f\\` \\<g\\> \\|h\\| \\_i\\_ \\\\"
        );
        assert_eq!(md_text("abcdef", 3), "abc…");
        assert_eq!(md_text("ab*cd", 3), "ab…");
        assert_eq!(md_text("é".repeat(5).as_str(), 4), "éééé…");
        assert_eq!(md_text("short", 300), "short");
    }

    #[test]
    fn lines_splits_and_strips_terminators() {
        let v = lines("a\nb\r\nc");
        assert_eq!(v, serde_json::json!(["a", "b", "c"]));
    }

    #[test]
    fn lcov_records_group_repeated_keys() {
        let body =
            "SF:src/a.rs\nDA:1,1\nDA:2,0\nend_of_record\nSF:src/b.rs\nDA:1,1\nend_of_record\n";
        let v = lcov_records(body);
        let arr = v.as_array().expect("array");
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["SF"], serde_json::json!(["src/a.rs"]));
        assert_eq!(arr[0]["DA"], serde_json::json!(["1,1", "2,0"]));
        assert_eq!(arr[1]["SF"], serde_json::json!(["src/b.rs"]));
    }

    #[test]
    fn lcov_emits_trailing_record_without_marker() {
        let v = lcov_records("SF:x\nDA:1,1");
        assert_eq!(v.as_array().expect("array").len(), 1);
    }

    #[test]
    fn regex_find_returns_full_match_and_groups() {
        let v = regex_find(r"(\d+),(\d+)", "1,2 and 3,4").expect("valid regex");
        assert_eq!(v, serde_json::json!([["1,2", "1", "2"], ["3,4", "3", "4"]]));
        assert!(regex_find("(", "x").is_err());
    }

    #[test]
    fn parse_xml_builds_explicit_ordered_tree() {
        let xml = r#"<testsuite name="s">
            <testcase classname="m" name="t1"/>
            <testcase classname="m" name="t2"><failure/></testcase>
        </testsuite>"#;
        let v = parse_xml(xml).expect("valid xml");
        assert_eq!(v["tag"], serde_json::json!("testsuite"));
        assert_eq!(v["attrs"]["name"], serde_json::json!("s"));
        let kids = v["children"].as_array().expect("children");
        // Two testcases, in document order (repeated children preserved).
        assert_eq!(kids.len(), 2);
        assert_eq!(kids[0]["attrs"]["name"], serde_json::json!("t1"));
        assert_eq!(kids[1]["attrs"]["name"], serde_json::json!("t2"));
        assert_eq!(kids[1]["children"][0]["tag"], serde_json::json!("failure"));
    }

    #[test]
    fn parse_xml_captures_text_and_unescapes_attrs() {
        let v = parse_xml(r#"<n a="x &amp; y">hello &lt;world&gt;</n>"#).expect("valid xml");
        assert_eq!(v["attrs"]["a"], serde_json::json!("x & y"));
        assert_eq!(v["text"], serde_json::json!("hello <world>"));
    }

    #[test]
    fn parse_xml_omits_empty_text_key() {
        let v = parse_xml("<n/>").expect("valid xml");
        assert!(v.get("text").is_none());
        assert_eq!(v["attrs"], serde_json::json!({}));
        assert_eq!(v["children"], serde_json::json!([]));
    }

    #[test]
    fn parse_xml_errors_on_malformed_input() {
        assert!(parse_xml("<a><b></a>").is_err());
    }

    #[test]
    fn xpath_selects_attribute_values_in_document_order() {
        let xml = r#"<r><testcase name="t1"/><testcase name="t2"/></r>"#;
        let v = xpath(xml, "//testcase/@name").expect("valid xpath");
        assert_eq!(v, serde_json::json!(["t1", "t2"]));
    }

    #[test]
    fn xpath_returns_scalars_for_count() {
        let xml = r#"<r><x/><x/><x/></r>"#;
        let v = xpath(xml, "count(//x)").expect("valid xpath");
        assert_eq!(v, serde_json::json!(3.0));
    }
}
