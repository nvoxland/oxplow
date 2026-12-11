//! The keys a fixture may have, checked before it runs. The runner reads a
//! fixture's JSON by key, so one it doesn't know would be ignored, and a
//! misspelled `params` or `loaders` would pass while checking nothing.

use super::runner::{kind_of, KINDS};
use serde_json::Value;

/// The given steps, each by the key that names it, in the order
/// `run_steps` tries them.
pub(super) const GIVEN_STEPS: &[(&str, &str)] = &[
    ("rows", "{ rows: { <entity>: [..] } }"),
    ("project", "{ project: { <setting key>: <value> } }"),
    ("store_sql", "{ store_sql: { extension, sql, params? } }"),
    (
        "files",
        "{ files: { <path>: <text> | { repeat, times } }, root? }",
    ),
    ("remove_files", "{ remove_files: [<path>], root? }"),
    ("rename_files", "{ rename_files: [{ from, to }], root? }"),
    ("observe", "{ observe: { <kind>: {..} } }"),
    ("command", "{ command, input?, as?, confirmed?, bind? }"),
];

/// What `observe:` takes, by kind, in the order the skill lists them: the
/// one statement of it, as `KINDS` is of a `when`.
pub(super) const OBSERVED: &[(&str, &str)] = &[
    ("turn", "{ prompt?, during?: [{ command, input?, as?, confirmed? }], runs?: [{ at?, producer?, branch?, cases?: [{ name, status, suite?, classname? }], asserted_failed? }], tools?: [{ name, kind?, paths?, root?, pre?, command?, detail?, call_id?, duration_ms?, sent?: { to, text, notify_when_idle? }, started_job?, ok?, exit_code?, question?, input?, output?, subagent?: { id, kind? } }], write?: [{ path, body }], answer?, compactions?, context?: { tokens?, window? }, thread?, session?, subagent?: { id, kind? }, peer?, conversation?, job?, open? }"),
    ("event", "{ type, v?, payload?, subject?, anchors? }"),
    ("commit", "{ sha, at?, author?, email?, subject?, body?, parents?, files?: [{ path, status?, additions?, deletions?, blob? }] }"),
    ("change", "{ kind?, target, base?, files?: [{ path, status?, additions?, deletions?, is_test?, staged?, untracked? }], functions?: [{ path, symbol, name?, status?, container?, signature_changed?, body_changed?, start_line?, visibility?, is_test?, length?, params_before?, params_after?, complexity?, complexity_delta? }], analyzed_files? }"),
    ("test_run", "{ turn, at?, producer?, branch?, cases?: [{ name, status, suite?, classname? }], asserted_failed? }"),
    ("analysis", "{ turn, findings?: [{ path, line?, column?, severity?, rule?, message }] }"),
    ("snapshot", "{ trigger?, elapsed_ms?, budget_ms?, revision?, branch?, files?: [{ path, hash?, blob?, body? }] }"),
    ("diagnostics", "{ path, language?, items?: [{ severity, message, source?, code?, line?, col?, end_line?, end_col? }] }"),
    ("symbols", "{ path, language?, items?: [{ name, kind?, id?, container?, signature?, line?, col? }] }"),
    ("facts", "{ measure, producer?, snapshot?, items?: [{ value?, path?, line?, rule?, severity?, detail?, subject?, dims? }] }"),
    ("refs", "{ branches?: [{ name, kind?, remote?, head?, stream?, default?, upstream?, ahead?, behind?, subject?, committed_at? }], tags?: [{ name, sha }], heads?: [{ stream, sha }] }"),
    ("analyze", "{ kind, streamId?, sha?, turnId?, requestId?, base?, head? }"),
    ("run", "{ extension, contribution, kind?, version?, outcome?, error?, input?, days_ago?, wall_ms?, cpu_ms?, peak_bytes?, ai_calls?, scopes?, decisions?, live?, caused_by? }"),
    ("health", "{ namespace, contribution, kind?, disable }"),
    ("token_usage", "{ thread?, session?, agent?, model?, prompt?, input_tokens?, output_tokens?, cache_creation_input_tokens?, cache_read_input_tokens?, message_count?, turn? }"),
    ("hint", "{ hint, evaluated?, thread? }"),
    ("nudge", "{ kind, message?, thread?, audience?, delivered? }"),
    ("conversation", "{ harness, id?, title?, first_prompt?, started_at?, updated_at?, size_bytes?, parent?, unavailable? }"),
    ("visit", "{ page, kind?, label?, thread?, device?, duration_ms? }"),
    ("retention", "{ days }"),
    ("detail_compaction", "{ keep }"),
];

/// A page scenario's steps, as `page_example` tries them.
pub(super) const PAGE_STEPS: &[(&str, &str)] = &[
    ("ui", "{ given?, ui, node?, params? }"),
    ("when", "{ given?, when, expect? }"),
    ("press", "{ given?, press, params?, expect?, bind? }"),
    ("submit", "{ given?, submit, params?, expect?, bind? }"),
    ("expect", "{ given?, expect, params?, bind? }"),
    ("given", "{ given }"),
];

/// A query scenario's steps, as `query_steps` tells them apart: a query has
/// no actions, so it changes what it reads or runs again.
pub(super) const QUERY_STEPS: &[(&str, &str)] = &[
    ("when", "{ given?, when, expect? }"),
    ("given", "{ given }"),
];

/// Every other kind's steps (`scenario`).
pub(super) const STEPS: &[(&str, &str)] =
    &[("given", "{ given }"), ("expect", "{ when?, expect }")];

/// What a component's `ui:` takes, one a step.
const UI_STEPS: &str =
    "{ click, fill, key, drag, press, view_params, given, confirm, form, expect }";

const PRESS: &str = "{ action, node?, row?, input?, option?, drop?, confirmed? }";
const SUBMIT: &str = "{ node, input?, confirmed? }";
const VIEW: &str = "{ stream?, thread?, device? }";
const MODEL: &str = "{ replies }";
const NODE: &str = "{ id, kind?, viz?, actions? }";
const LOADER: &str = "{ rows, columns?, truncated? }";

/// A key nothing reads: where it is, and what to write there.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct UnknownKey {
    pub(super) at: String,
    pub(super) key: String,
    pub(super) fix: String,
}

/// The keys of the objects a grammar line (`{ page: <slug>, params? } |
/// { .. }`, as [`KINDS`] writes them) names, each once with what it says
/// the key holds (empty when it says nothing): an object's own, never what
/// is said in parentheses. A list is read as what it lists.
fn keys_of(grammar: &str) -> Vec<(&str, &str)> {
    let mut keys: Vec<(&str, &str)> = Vec::new();
    let mut open = Vec::new();
    // Where the entry being read starts, inside an outermost object.
    let mut entry = None;
    for (i, c) in grammar.char_indices() {
        let ends = open == ['{'] && matches!(c, ',' | '}');
        if let Some(start) = entry.take_if(|_| ends) {
            let text = grammar[start..i].trim();
            let end = text
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(text.len());
            let (key, rest) = text.split_at(end);
            if !key.is_empty() && !keys.iter().any(|(k, _)| *k == key) {
                let holds = rest.trim_start_matches('?').strip_prefix(':');
                keys.push((key, holds.unwrap_or_default().trim()));
            }
        }
        match c {
            '{' | '(' => open.push(c),
            '}' | ')' => {
                open.pop();
            }
            _ => {}
        }
        if open == ['{'] && matches!(c, '{' | ',') {
            entry = Some(i + 1);
        }
    }
    keys
}

/// The keys of fixture `doc` nothing reads, below its top ones. `provided`
/// says whether a `when` runs a provider's command, whose `expect` is its
/// own result.
pub(super) fn unknown_keys(doc: &Value, provided: &dyn Fn(&Value) -> bool) -> Vec<UnknownKey> {
    let mut found = Unknown {
        keys: Vec::new(),
        provided,
    };
    found.object("view", &doc["view"], &[VIEW]);
    found.object("model", &doc["model"], &[MODEL]);
    found.given("given", &doc["given"]);
    let kind = kind_of(&doc["when"]);
    found.run("", kind, &doc["when"], &doc["expect"]);
    let paged = matches!(kind, Some("page" | "part" | "query"));
    for (index, step) in items(&doc["steps"]) {
        let at = format!("steps[{index}]");
        let shapes = match kind {
            Some("page" | "part") => PAGE_STEPS,
            Some("query") => QUERY_STEPS,
            _ => STEPS,
        };
        let Some((name, shape)) = shapes.iter().find(|(name, _)| step.get(name).is_some()) else {
            continue; // The runner says a step names nothing it can do.
        };
        // It says this one too: a step changes or checks.
        if !(name == &"given" && !paged && step.get("expect").is_some()) {
            found.object(&at, step, &[shape]);
        }
        found.given(&format!("{at}.given"), &step["given"]);
        match *name {
            "ui" => found.ui(&format!("{at}.ui"), &step["ui"]),
            "press" => found.object(&format!("{at}.press"), &step["press"], &[PRESS]),
            "submit" => found.object(&format!("{at}.submit"), &step["submit"], &[SUBMIT]),
            // Its `when` is its own, or goes over the fixture's.
            "when" | "expect" => {
                let own = kind_of(&step["when"]).or(kind);
                found.run(&format!("{at}."), own, &step["when"], &step["expect"]);
            }
            _ => {}
        }
    }
    found.keys
}

fn items(list: &Value) -> impl Iterator<Item = (usize, &Value)> {
    list.as_array().into_iter().flatten().enumerate()
}

struct Unknown<'a> {
    keys: Vec<UnknownKey>,
    provided: &'a dyn Fn(&Value) -> bool,
}

impl Unknown<'_> {
    /// `value`'s keys that no object of `grammars` has.
    fn object(&mut self, at: &str, value: &Value, grammars: &[&str]) {
        let takes: Vec<(&str, &str)> = grammars.iter().flat_map(|g| keys_of(g)).collect();
        for key in value.as_object().into_iter().flat_map(|o| o.keys()) {
            if !takes.iter().any(|(k, _)| k == key) {
                self.keys.push(UnknownKey {
                    at: at.to_string(),
                    key: key.clone(),
                    fix: format!("it takes `{}`", grammars.join(" | ")),
                });
            }
        }
    }

    fn given(&mut self, at: &str, steps: &Value) {
        for (index, step) in items(steps) {
            if let Some((_, shape)) = GIVEN_STEPS
                .iter()
                .find(|(name, _)| step.get(name).is_some())
            {
                self.object(&format!("{at}[{index}]"), step, &[shape]);
            }
            for (kind, body) in step["observe"].as_object().into_iter().flatten() {
                if let Some((_, grammar)) = OBSERVED.iter().find(|(name, _)| name == kind) {
                    self.whole(&format!("{at}[{index}].observe.{kind}"), body, grammar);
                }
            }
        }
    }

    /// As [`Self::object`], and what its keys hold, as deep as `grammar`
    /// says; a list is each of its items.
    fn whole(&mut self, at: &str, value: &Value, grammar: &str) {
        if value.is_array() {
            for (index, item) in items(value) {
                self.whole(&format!("{at}[{index}]"), item, grammar);
            }
            return;
        }
        self.object(at, value, &[grammar]);
        for (key, holds) in keys_of(grammar) {
            if holds.contains('{') {
                self.whole(&format!("{at}.{key}"), &value[key], holds);
            }
        }
    }

    fn ui(&mut self, at: &str, steps: &Value) {
        for (index, step) in items(steps) {
            let at = format!("{at}[{index}]");
            self.object(&at, step, &[UI_STEPS]);
            self.given(&format!("{at}.given"), &step["given"]);
        }
    }

    /// A `when` of `kind` and the `expect` beside it.
    fn run(&mut self, at: &str, kind: Option<&str>, when: &Value, expect: &Value) {
        let Some(kind) = kind.and_then(|key| KINDS.iter().find(|k| k.key == key)) else {
            return; // The runner says a `when` names no kind.
        };
        let first = self.keys.len();
        self.object(&format!("{at}when"), when, &[kind.when]);
        if kind.key == "panel" {
            for found in self.keys[first..].iter_mut().filter(|f| f.key == "params") {
                found.fix = "a panel's params are its scope's and its toggles': `thread: thr1`, \
                             `stream: str1`, `choices: { mode: top }`"
                    .into();
            }
        }
        let at = format!("{at}expect");
        if (self.provided)(when) {
            return;
        }
        let (at, expect) = unwrapped(at, expect);
        self.object(&at, expect, &[kind.expect]);
        match kind.key {
            "page" | "part" => self.parts(&at, expect),
            // Each of its parts is checked as a page's run is.
            "panel" => {
                for part in ["body", "collapsed", "count_page", "badge"] {
                    let at = format!("{at}.{part}");
                    self.object(&at, &expect[part], &[page_expect()]);
                    self.parts(&at, &expect[part]);
                }
            }
            _ => {}
        }
    }

    /// What a page run's `expect` says of its loaders and nodes.
    fn parts(&mut self, at: &str, expect: &Value) {
        for (name, want) in expect["loaders"].as_object().into_iter().flatten() {
            let (at, want) = unwrapped(format!("{at}.loaders.{name}"), want);
            self.object(&at, want, &[LOADER]);
        }
        let (mut at, mut nodes) = unwrapped(format!("{at}.nodes"), &expect["nodes"]);
        if let Some(some) = nodes.get("contains") {
            (at, nodes) = (format!("{at}.contains"), some);
        }
        for (index, want) in items(nodes) {
            let (at, want) = unwrapped(format!("{at}[{index}]"), want);
            self.object(&at, want, &[NODE]);
        }
    }
}

/// `want`, or what its `{ $exact: want }` holds: that is a form of
/// `compare`'s, not a key.
fn unwrapped(at: String, want: &Value) -> (String, &Value) {
    match want.as_object() {
        Some(o) if o.len() == 1 && o.contains_key("$exact") => {
            (format!("{at}.$exact"), &want["$exact"])
        }
        _ => (at, want),
    }
}

fn page_expect() -> &'static str {
    KINDS
        .iter()
        .find(|k| k.key == "page")
        .map_or("{}", |k| k.expect)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn said(doc: Value) -> Vec<String> {
        unknown_keys(&doc, &|_| false)
            .into_iter()
            .map(|u| format!("{}: {}", u.at, u.key))
            .collect()
    }

    #[test]
    fn a_grammar_lines_keys_are_its_objects_own() {
        let names = |g| keys_of(g).into_iter().map(|(k, _)| k).collect::<Vec<_>>();
        assert_eq!(
            names("{ event: { type, v?, payload }, rows? } (a dry run, with `{ answers }`) | { event, files: [{ path, op }] }"),
            ["event", "rows", "files"]
        );
        assert_eq!(
            keys_of("{ a?: [{ b, c? }], text: <string> | null }"),
            [("a", "[{ b, c? }]"), ("text", "<string> | null")]
        );
        for kind in KINDS {
            assert!(names(kind.when).contains(&kind.key), "{}", kind.when);
            assert!(!keys_of(kind.expect).is_empty(), "{}", kind.expect);
        }
    }

    #[test]
    fn a_misspelled_key_is_found_wherever_it_is() {
        assert_eq!(
            said(json!({
                "view": { "thrad": "thr1" },
                "model": { "reply": [] },
                "given": [
                    { "command": "a.b", "inptu": {} },
                    { "files": { "a": "b" }, "command": "a.b" },
                    { "observe": { "turn": { "promt": "x", "tools": [{ "name": "Bash", "pths": [] }] } } },
                ],
                "when": { "page": "p", "parms": {} },
                "expect": { "loader": {}, "loaders": { "a": { "row": 1 } } },
                "steps": [
                    { "expect": { "nods": [] }, "parms": {} },
                    { "press": { "action": "go", "rwo": {} } },
                    { "submit": { "node": "f", "inputs": {} } },
                    { "when": { "sql": "SELECT 1", "param": [] }, "expect": { "rows": 1 } },
                    { "ui": [{ "clik": "#a" }], "nod": "x" },
                    { "given": [{ "rows": {}, "confirm": true }] },
                ],
            })),
            [
                "view: thrad",
                "model: reply",
                "given[0]: inptu",
                "given[1]: command",
                "given[2].observe.turn: promt",
                "given[2].observe.turn.tools[0]: pths",
                "when: parms",
                "expect: loader",
                "expect.loaders.a: row",
                "steps[0]: parms",
                "steps[0].expect: nods",
                "steps[1].press: rwo",
                "steps[2].submit: inputs",
                "steps[3].when: param",
                "steps[4]: nod",
                "steps[4].ui[0]: clik",
                "steps[5].given[0]: confirm",
            ]
        );
        assert_eq!(
            said(json!({
                "when": { "panel": "work", "thred": 1 },
                "expect": { "body": { "loaders": { "a": { "cols": 1 } }, "nods": 1 } },
            })),
            [
                "when: thred",
                "expect.body: nods",
                "expect.body.loaders.a: cols"
            ]
        );
    }

    /// What the runner reads is never refused: a collector's whole input,
    /// the rows a page runs over, and a compare form wherever one may be.
    #[test]
    fn a_key_the_runner_reads_is_never_refused() {
        for doc in [
            json!({ "when": { "collector": "c", "files": {}, "report": {}, "event": {} }, "expect": { "facts": [] } }),
            json!({ "when": { "page": "p", "rows": { "thing": [] } }, "expect": { "loaders": {
                "a": { "$exact": { "rows": 1 } } }, "nodes": [{ "$exact": { "id": "n" } }] } }),
            json!({ "when": { "page": "p" }, "expect": { "nodes": { "contains": [{ "id": "n" }] } } }),
            json!({ "when": { "query": "q" }, "expect": { "rows": 1, "truncated": true } }),
            json!({ "when": { "sql": "SELECT 1" }, "expect": { "rows": 1, "truncated": false } }),
        ] {
            assert_eq!(said(doc), [""; 0]);
        }
    }

    /// A query's steps change or run, as `query_steps` does: an `expect`
    /// beside a `given` would be compared with nothing.
    #[test]
    fn a_query_step_takes_what_a_query_runs() {
        let steps = json!([
            { "given": [], "expect": { "rows": 1 } },
            { "given": [], "when": { "query": "q" }, "expect": { "rows": 1 } },
        ]);
        assert_eq!(
            said(json!({ "when": { "query": "q" }, "expect": { "rows": 1 }, "steps": steps })),
            ["steps[0]: expect"]
        );
    }

    /// A `{ contains: [..] }` list's items are checked as the list's are.
    #[test]
    fn a_node_under_contains_is_checked() {
        assert_eq!(
            said(
                json!({ "when": { "page": "p" }, "expect": { "nodes": { "contains": [{ "idd": "n" }] } } })
            ),
            ["expect.nodes.contains[0]: idd"]
        );
    }

    /// A logged event is the fixture's own: when, where from and why are
    /// the run's to say.
    #[test]
    fn an_observed_event_takes_what_is_read() {
        assert_eq!(
            said(json!({ "given": [{ "observe": { "event": { "type": "a.b", "cause": "x" } } }] })),
            ["given[0].observe.event: cause"]
        );
    }

    #[test]
    fn a_providers_commands_expect_is_its_own_result() {
        let doc = json!({ "when": { "command": "fake.read", "input": {}, "in": 1 }, "expect": { "body": "x" } });
        let at = |provided: bool| -> Vec<String> {
            unknown_keys(&doc, &|_| provided)
                .into_iter()
                .map(|u| u.key)
                .collect()
        };
        assert_eq!(at(true), ["in"]);
        assert_eq!(at(false), ["in", "body"]);
    }

    #[test]
    fn a_step_over_another_kinds_when_takes_that_kinds_keys() {
        let doc = |steps: Value| json!({ "when": { "event_type": "a.b", "payload": {} }, "expect": { "valid": true }, "steps": steps });
        assert!(said(doc(json!([
            { "when": { "payload": { "x": 1 } }, "expect": { "valid": false } },
            { "when": { "sql": "SELECT 1", "params": [] }, "expect": { "rows": 1 } },
            { "given": [{ "command": "a.b", "bind": "t" }] },
            { "expect": { "$exact": {} } },
        ])))
        .is_empty());
        assert_eq!(
            said(doc(
                json!([{ "when": { "paylod": {} }, "expect": { "valid": true } }])
            )),
            ["steps[0].when: paylod"]
        );
    }
}
