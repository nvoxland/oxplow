//! The keys a fixture may have, checked before it runs. The runner reads a
//! fixture's JSON by key, so one it doesn't know would be ignored, and a
//! misspelled `params` or `loaders` would pass while checking nothing.

use super::runner::{kind_of, KINDS};
use serde_json::Value;

/// The given steps, each by the key that names it, in the order
/// `run_steps` tries them.
const GIVEN_STEPS: &[(&str, &str)] = &[
    ("rows", "{ rows }"),
    ("project", "{ project }"),
    ("store_sql", "{ store_sql }"),
    ("files", "{ files, root? }"),
    ("remove_files", "{ remove_files, root? }"),
    ("rename_files", "{ rename_files, root? }"),
    ("observe", "{ observe }"),
    ("command", "{ command, input?, as?, confirmed?, bind? }"),
];

/// A page scenario's steps, as `page_example` tries them.
const PAGE_STEPS: &[(&str, &str)] = &[
    ("ui", "{ given?, ui, node?, params? }"),
    ("when", "{ given?, when, expect? }"),
    ("press", "{ given?, press, params?, expect?, bind? }"),
    ("submit", "{ given?, submit, params?, expect?, bind? }"),
    ("expect", "{ given?, expect, params?, bind? }"),
    ("given", "{ given }"),
];

/// Every other kind's steps (`scenario`).
const STEPS: &[(&str, &str)] = &[("given", "{ given }"), ("expect", "{ when?, expect }")];

/// What a component's `ui:` takes, one a step.
const UI_STEPS: &str =
    "{ click, fill, key, drag, press, view_params, given, confirm, form, expect }";

const PRESS: &str = "{ action, node?, row?, input?, option?, confirmed? }";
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
/// { .. }`, as [`KINDS`] writes them) names, each once: an object's own,
/// never what a key holds or what is said in parentheses.
fn keys_of(grammar: &str) -> Vec<&str> {
    let mut keys = Vec::new();
    let mut open = Vec::new();
    let mut at_key = false;
    for (i, c) in grammar.char_indices() {
        match c {
            '{' | '(' | '[' => {
                open.push(c);
                at_key = open == ['{'];
            }
            '}' | ')' | ']' => {
                open.pop();
            }
            ',' => at_key = open == ['{'],
            c if at_key && !c.is_whitespace() => {
                at_key = false;
                let rest = &grammar[i..];
                let end = rest
                    .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .unwrap_or(rest.len());
                if end > 0 && !keys.contains(&&rest[..end]) {
                    keys.push(&rest[..end]);
                }
            }
            _ => {}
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
        let shapes = if paged { PAGE_STEPS } else { STEPS };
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
        let takes: Vec<&str> = grammars.iter().flat_map(|g| keys_of(g)).collect();
        for key in value.as_object().into_iter().flat_map(|o| o.keys()) {
            if !takes.contains(&key.as_str()) {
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
        // `$any`, `{ $exact: v }` and `{ contains: [..] }` are forms, not keys.
        let form = |o: &serde_json::Map<String, Value>| {
            o.len() == 1 && o.keys().all(|k| k.starts_with('$') || k == "contains")
        };
        if expect.as_object().is_some_and(form) {
            return;
        }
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
            self.object(&format!("{at}.loaders.{name}"), want, &[LOADER]);
        }
        for (index, want) in items(&expect["nodes"]) {
            self.object(&format!("{at}.nodes[{index}]"), want, &[NODE]);
        }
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
        assert_eq!(
            keys_of("{ event: { type, v?, payload }, rows? } (a dry run, with `{ answers }`) | { event, files: [{ path, op }] }"),
            ["event", "rows", "files"]
        );
        assert_eq!(keys_of("{ text: <string> | null }"), ["text"]);
        for kind in KINDS {
            assert!(keys_of(kind.when).contains(&kind.key), "{}", kind.when);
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
