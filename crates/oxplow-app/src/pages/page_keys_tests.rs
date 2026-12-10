//! `references/page-keys.md` of the `oxplow-extension` skill: every key of
//! a page file, with its type and its doc, made from the structs the page
//! parser reads. The committed file is what agents get; this holds it to
//! the code. `OXPLOW_UPDATE_PAGE_KEYS=1` writes it.

use std::collections::{BTreeMap, VecDeque};

use schemars::{schema_for, JsonSchema};
use serde_json::Value;

use super::schema::{
    ComponentFile, EmbedFile, NodeKeys, PageFile, SwitchFile, VizFile, KIND_KEYS, NODE_KEYS,
};
use super::schema::{PageKind, NODE_KINDS};

const FILE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../oxplow-agent-text/assets/skills/oxplow-extension/references/page-keys.md"
);

/// A doc comment as prose: one line, Rust's link brackets taken off.
fn prose(doc: &str) -> String {
    doc.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("[`", "`")
        .replace("`]", "`")
}

/// The reference being made: the types still to write, each once.
#[derive(Default)]
struct Reference {
    definitions: BTreeMap<String, Value>,
    queue: VecDeque<String>,
    listed: std::collections::BTreeSet<String>,
}

impl Reference {
    fn schema<T: JsonSchema>(&mut self) -> Value {
        let schema = serde_json::to_value(schema_for!(T)).unwrap();
        for at in ["definitions", "$defs"] {
            for (name, def) in schema
                .get(at)
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                self.definitions.insert(name.clone(), def.clone());
            }
        }
        schema
    }

    /// What a value of `schema` is, in a few words; a type with keys of its
    /// own is named, and gets its section.
    fn kind(&mut self, schema: &Value) -> String {
        if let Some(name) = schema["$ref"].as_str().and_then(|r| r.rsplit('/').next()) {
            let def = self.definitions.get(name).cloned().unwrap_or_default();
            if def.get("properties").is_some() {
                if self.listed.insert(name.to_string()) {
                    self.queue.push_back(name.to_string());
                }
                return format!("[{name}](#{})", name.to_lowercase());
            }
            return self.kind(&def);
        }
        if let Some(one) = schema.get("allOf").and_then(Value::as_array) {
            return self.kind(&one[0]);
        }
        for any in ["anyOf", "oneOf"] {
            if let Some(list) = schema.get(any).and_then(Value::as_array) {
                let mut kinds: Vec<String> = Vec::new();
                for one in list.iter().filter(|s| s["type"] != "null") {
                    let kind = self.kind(one);
                    if !kinds.contains(&kind) {
                        kinds.push(kind);
                    }
                }
                return kinds.join(" or ");
            }
        }
        if let Some(values) = schema.get("enum").and_then(Value::as_array) {
            return values
                .iter()
                .filter(|v| !v.is_null())
                .map(|v| {
                    format!(
                        "`{}`",
                        v.as_str().map_or_else(|| v.to_string(), str::to_string)
                    )
                })
                .collect::<Vec<_>>()
                .join(" or ");
        }
        if let Some(value) = schema.get("const") {
            return format!("`{}`", value.as_str().unwrap_or_default());
        }
        let types: Vec<&str> = match &schema["type"] {
            Value::String(one) => vec![one],
            Value::Array(many) => many
                .iter()
                .filter_map(Value::as_str)
                .filter(|t| *t != "null")
                .collect(),
            _ => vec![],
        };
        match types.as_slice() {
            ["string"] => "text".into(),
            ["boolean"] => "true or false".into(),
            ["integer"] | ["number"] => "number".into(),
            ["array"] => format!("list of {}", self.kind(&schema["items"])),
            ["object"] => match (schema.get("properties"), schema.get("additionalProperties")) {
                (Some(Value::Object(own)), _) => {
                    let keys: Vec<String> = own
                        .iter()
                        .map(|(k, v)| format!("{k}: {}", self.kind(v)))
                        .collect();
                    format!("`{{ {} }}`", keys.join(", ").replace('`', ""))
                }
                (_, Some(of)) if of.is_object() => format!("map of name to {}", self.kind(of)),
                _ => "map".into(),
            },
            _ => "any value".into(),
        }
    }

    /// The documented values of a key that takes one of several words.
    fn values(&self, schema: &Value) -> Vec<(String, String)> {
        let schema = schema["allOf"].get(0).unwrap_or(schema);
        if let Some(name) = schema["$ref"].as_str().and_then(|r| r.rsplit('/').next()) {
            return self
                .definitions
                .get(name)
                .map(|def| self.values(def))
                .unwrap_or_default();
        }
        if let Some(one) = schema["anyOf"].as_array().and_then(|l| l.first()) {
            return self.values(one);
        }
        schema["oneOf"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|one| {
                let value = one["enum"][0].as_str().or(one["const"].as_str())?;
                Some((value.to_string(), prose(one["description"].as_str()?)))
            })
            .collect()
    }

    /// `schema`'s keys, a line each, and a line per documented value.
    fn keys(&mut self, schema: &Value, note: &dyn Fn(&str) -> String) -> String {
        let required: Vec<&str> = schema["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let mut out = String::new();
        for (key, of) in schema["properties"].as_object().into_iter().flatten() {
            let kind = self.kind(of);
            let must = if required.contains(&key.as_str()) {
                ", required"
            } else {
                ""
            };
            let doc = of["description"].as_str().map(prose).unwrap_or_default();
            let sep = if doc.is_empty() { "" } else { " — " };
            out.push_str(&format!(
                "- `{key}` ({kind}{must}){sep}{doc}{}\n",
                note(key)
            ));
            for (value, doc) in self.values(of) {
                out.push_str(&format!("  - `{value}`: {doc}\n"));
            }
        }
        out
    }
}

fn page_keys() -> String {
    let mut r = Reference::default();
    let mut out = String::from(
        "# Every key of a page file\n\n\
         Made from oxplow's page parser. A key that isn't here is refused. How to use\n\
         them is in `references/page-format.md`, `references/loaders.md` and\n\
         `references/view-nodes.md`; this says what each takes.\n\n\
         ## The file\n\n\
         A page (`pages/`), a part (`parts/`) or a query (`queries/`).\n\n",
    );
    // It has its own section, below.
    r.listed.insert("NodeKeys".into());
    let page = r.schema::<PageFile>();
    out.push_str(&r.keys(&page, &|key| {
        KIND_KEYS
            .iter()
            .find(|(name, _, _)| *name == key)
            .map(|(_, _, takes)| {
                let who: Vec<&str> = PageKind::ALL
                    .iter()
                    .zip(takes)
                    .filter(|(_, takes)| **takes)
                    .map(|(kind, _)| kind.article())
                    .collect();
                format!(" Only on {}.", who.join(" or "))
            })
            .unwrap_or_default()
    }));
    // The node and what each kind of node holds.
    let node = r.schema::<NodeKeys>();
    out.push_str(&format!(
        "\n## NodeKeys\n\nA node of `view` or `rail`: one of {NODE_KINDS} says which, and every node also takes:\n\n{}",
        r.keys(&node, &|_| String::new())
    ));
    out.push_str(
        "\n`stack` and `grid` hold a list of nodes, `slot` the slot's name, `markdown` the\n\
         text, `action_point` the point's name (with `context`, what it is run about).\n",
    );
    let viz = r.schema::<VizFile>();
    out.push_str(&format!(
        "\n### A `viz` node\n\n- `from` (text) — The loader its rows come from.\n{}",
        r.keys(&viz, &|_| String::new())
    ));
    for (name, schema) in [
        ("embed", r.schema::<EmbedFile>()),
        ("switch", r.schema::<SwitchFile>()),
        ("component", r.schema::<ComponentFile>()),
    ] {
        out.push_str(&format!(
            "\n### `{name}:`\n\n{}",
            r.keys(&schema, &|_| String::new())
        ));
    }
    while let Some(name) = r.queue.pop_front() {
        let def = r.definitions[&name].clone();
        let doc = def["description"].as_str().map(prose).unwrap_or_default();
        let doc = if doc.is_empty() {
            doc
        } else {
            format!("{doc}\n\n")
        };
        out.push_str(&format!(
            "\n## {name}\n\n{doc}{}",
            r.keys(&def, &|_| String::new())
        ));
    }
    out
}

/// The keys every node takes are the ones its struct reads.
#[test]
fn the_node_keys_are_the_structs_fields() {
    let schema = serde_json::to_value(schema_for!(NodeKeys)).unwrap();
    let mut fields: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    let mut listed: Vec<&str> = NODE_KEYS.to_vec();
    fields.sort();
    listed.sort();
    assert_eq!(fields, listed);
}

/// The committed reference says what the parser takes now, and says it of
/// every key.
#[test]
fn the_page_keys_reference_is_what_the_parser_takes() {
    let made = page_keys();
    if std::env::var_os("OXPLOW_UPDATE_PAGE_KEYS").is_some() {
        std::fs::write(FILE, &made).unwrap();
    }
    let undocumented: Vec<&str> = made
        .lines()
        .filter(|l| l.starts_with("- `") && !l.contains(" — "))
        .collect();
    assert_eq!(undocumented, Vec::<&str>::new(), "keys with no doc comment");
    let committed = std::fs::read_to_string(FILE).unwrap_or_default();
    assert!(
        committed == made,
        "references/page-keys.md is out of date: run this test with OXPLOW_UPDATE_PAGE_KEYS=1"
    );
}
