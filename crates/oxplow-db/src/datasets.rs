//! Datasets (P4.2, `.context/semantic-layer.md` "Datasets"). A published view
//! is a dataset: one `SELECT` in a file, reading only through
//! `ref('<dataset>')` and `source('<table>')`, compiled to a view at every
//! open. The compiler resolves the references (an unknown one is an error
//! at `file:line`), orders the datasets so each is created after what it
//! reads (a cycle is an error), creates the views, and records them — the
//! `dataset`, `dataset_input` and `dataset_contract` tables the `v_dataset*` views
//! read. It holds each dataset to two promises:
//!
//! - **Lineage:** what SQLite reports the view reading (the recording
//!   authorizer, `semantic_layer::ReadSession`) is exactly what it
//!   declares with `ref()` and `source()`.
//! - **Contract:** the view's columns are the ones declared, and the
//!   columns a version once promised don't change under it — a changed
//!   contract needs a new version.
//!
//! Declared tests (`not_null`, `unique`, `accepted_values`,
//! `relationships`, `sql`) run on demand ([`run_tests`]) and record their
//! result in `dataset_test`.
//!
//! A dataset declared `materialize: on_change` (P7.B1/B2) is checked like
//! any other — its SELECT against lineage and contract — and then
//! published as a view over its own table, [`materialized_table`] (the
//! contract's columns and types), which the asset runner refills when an
//! input changes. Its table persists across opens; a changed contract
//! recreates it empty, and the first recompute fills it.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use oxplow_domain::{AiContext, DomainError};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::database::{map_sql_err, ts_to_string};
use crate::semantic_layer::TempView;
use crate::sql_tokens::{calls, line_col, string_literal};

/// The core datasets, embedded from `crates/oxplow-db/datasets/` by the build
/// script.
mod core_files {
    include!(concat!(env!("OUT_DIR"), "/core_datasets.rs"));
}

/// The owner of the core datasets.
pub const CORE: &str = "core";

/// One dataset as its owner declares it (an entry of `datasets.yaml`, or
/// of an extension's `datasets:`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DatasetDecl {
    pub name: String,
    pub version: u32,
    pub description: String,
    /// The contract: the view's fields (its columns), in order.
    pub fields: Vec<DatasetField>,
    /// Field groups expanded by the core manifest loader, for diagnostics.
    #[serde(skip)]
    #[schemars(skip)]
    #[specta(skip)]
    pub field_groups: Vec<String>,
    /// How its fields point into other datasets:
    /// `[{ from: <field>, to: <dataset>.<field> }]`. Declared, checked and
    /// published (`v_dataset.relationships`); not part of the contract.
    #[serde(default)]
    pub relationships: Vec<RelationshipDecl>,
    /// The fields whose values name one row: declared fields,
    /// part of the contract. A key implies its test (never null, never
    /// repeated), and a materialized dataset's table takes it as its
    /// primary key.
    #[serde(default)]
    pub key: Vec<String>,
    #[serde(default)]
    pub tests: Vec<TestDecl>,
    /// Earlier versions kept published beside this one after a breaking
    /// change, each as `<view>_v<version>` until its date.
    #[serde(default)]
    pub deprecated: Vec<Deprecated>,
    /// How it is computed: absent, on read (a view); `on_change`, stored
    /// and recomputed when one of its inputs changes; `{ every: 1h }`,
    /// stored and recomputed on that clock.
    #[serde(default)]
    pub materialize: Option<Materialize>,
    /// Guidance for an agent reading the dataset. Not part of the contract.
    #[serde(default)]
    pub ai_context: Option<AiContext>,
    /// Other extensions' datasets may add rows to it (`adds_to:`): its
    /// view is its own rows `UNION ALL` theirs, each with these fields.
    #[serde(default)]
    pub open: bool,
    /// The open dataset this one adds its rows to, named as a `ref()`
    /// names one (`<namespace>/<name>`). Its fields must have the open
    /// dataset's names, in order; it still publishes as its own view too. Naming one that
    /// isn't published (its extension is off) joins nothing.
    #[serde(default)]
    pub adds_to: Option<String>,
}

/// A dataset's freshness policy beyond the default (computed on read):
/// `on_change`, or `{ every: 1h }`.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(untagged)]
pub enum Materialize {
    /// A named policy: `on_change`.
    Named(MaterializePolicy),
    /// Stored and recomputed, whole, on a clock — `{ every: 1h }` (the
    /// collectors' grammar: minutes `15m` or hours `2h`) — whatever its
    /// inputs do: for SQL that reads the time (`'now'`), whose answer
    /// moves without a write.
    Every { every: String },
    /// Stored, and kept by appending the rows past its watermark —
    /// `{ incremental: <column> }`, a declared INTEGER that only grows —
    /// refilled whole when an input saw a rewrite.
    Incremental { incremental: String },
}

/// The named materialization policies.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MaterializePolicy {
    /// Stored in its table and recomputed, whole, when an input changes.
    OnChange,
}

impl Materialize {
    /// `materialize: on_change`.
    pub const ON_CHANGE: Materialize = Materialize::Named(MaterializePolicy::OnChange);

    /// What `dataset.materialize` records: `on_change`, or `every 1h`.
    pub fn recorded(&self) -> String {
        match self {
            Materialize::Named(MaterializePolicy::OnChange) => "on_change".into(),
            Materialize::Every { every } => format!("every {}", every.trim()),
            Materialize::Incremental { incremental } => {
                format!("incremental {}", incremental.trim())
            }
        }
    }

    /// The watermark column of an incremental dataset.
    pub fn incremental(&self) -> Option<&str> {
        match self {
            Materialize::Incremental { incremental } => Some(incremental.trim()),
            _ => None,
        }
    }

    /// The clock of an `every:` policy: `15m`, `2h`.
    pub fn every(&self) -> Option<std::time::Duration> {
        match self {
            Materialize::Every { every } => oxplow_domain::time::parse_every(every),
            _ => None,
        }
    }
}

/// The policy `dataset.materialize` recorded (`on_change`, `every 1h`).
pub fn recorded_materialize(text: &str) -> Option<Materialize> {
    if let Some(every) = text.strip_prefix("every ") {
        return Some(Materialize::Every {
            every: every.to_string(),
        });
    }
    if let Some(column) = text.strip_prefix("incremental ") {
        return Some(Materialize::Incremental {
            incremental: column.to_string(),
        });
    }
    (text == "on_change").then_some(Materialize::ON_CHANGE)
}

/// The table a materialized dataset's view reads: `m_<view>`.
pub fn materialized_table(view: &str) -> String {
    format!("m_{view}")
}

/// Whether `table` is a materialized dataset's table — never a `source()`:
/// a dataset reads another (or itself) through `ref()`.
fn is_materialized_table(table: &str) -> bool {
    table.starts_with("m_v_")
}

/// An earlier version kept after a breaking change: its SQL (in `file`,
/// beside the dataset's) still keeps the contract that version published,
/// until `until` (`YYYY-MM-DD`).
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct Deprecated {
    pub version: u32,
    pub file: String,
    pub until: String,
}

/// What a kept earlier version is a version of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct Twin {
    /// The dataset's name.
    pub of: String,
    pub until: String,
}

/// One promised field: a column of the dataset's view.
///
/// Equality is the contract's: `ai_context` is guidance for an agent, not
/// a promise, so two columns that differ only in it are equal and editing it
/// never needs a version bump.
#[derive(Debug, Clone, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DatasetField {
    pub name: String,
    /// The declared type SQLite reports for the view's column
    /// (`PRAGMA table_info`); empty for a computed column.
    #[serde(rename = "type", default)]
    pub sql_type: String,
    pub doc: String,
    /// Guidance for an agent reading the column. Not part of the contract:
    /// left out of `dataset_contract` and the golden, stored on the dataset.
    #[serde(default)]
    pub ai_context: Option<AiContext>,
}

impl PartialEq for DatasetField {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.sql_type == other.sql_type && self.doc == other.doc
    }
}

/// `columns` as the contract records them (the golden and
/// `dataset_contract`): name, type and doc, without their `ai_context`.
fn contract_columns(columns: &[DatasetField]) -> serde_json::Value {
    columns
        .iter()
        .map(|c| serde_json::json!({ "name": c.name, "type": c.sql_type, "doc": c.doc }))
        .collect()
}

/// The columns' `ai_context` blocks as one JSON object keyed by column
/// name (the `dataset.column_ai_context_json` column); `None` when no column
/// has one.
fn column_ai_context_json(columns: &[DatasetField]) -> Option<String> {
    let map: serde_json::Map<String, serde_json::Value> = columns
        .iter()
        .filter_map(|c| Some((c.name.clone(), c.ai_context.as_ref()?.to_value())))
        .collect();
    (!map.is_empty()).then(|| serde_json::Value::Object(map).to_string())
}

/// One declared test, written as a one-key map: `{ not_null: id }`,
/// `{ unique: id }`, `{ accepted_values: { column, values } }`,
/// `{ relationships: { column, to, field } }` or `{ sql: "SELECT …" }` (a
/// query returning the failing rows).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestDecl {
    #[serde(default)]
    pub not_null: Option<String>,
    #[serde(default)]
    pub unique: Option<String>,
    #[serde(default)]
    pub accepted_values: Option<AcceptedValues>,
    #[serde(default)]
    pub relationships: Option<Relationship>,
    #[serde(default)]
    pub sql: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AcceptedValues {
    pub column: String,
    pub values: Vec<String>,
}

/// One declared relationship: this dataset's field `from` holds values of
/// `to`, another dataset's field (`<dataset>.<field>`, the dataset named
/// as a `ref()` names it).
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct RelationshipDecl {
    pub from: String,
    pub to: String,
}

impl RelationshipDecl {
    /// `to` split into its dataset and field (at the last `.`), when it
    /// has both.
    pub fn target(&self) -> Option<(&str, &str)> {
        let (dataset, field) = self.to.rsplit_once('.')?;
        (!dataset.is_empty() && !field.is_empty()).then_some((dataset, field))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Relationship {
    pub column: String,
    /// The dataset the column points into.
    pub to: String,
    pub field: String,
}

/// A dataset's declaration and its SQL file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
pub struct DatasetSource {
    pub decl: DatasetDecl,
    /// Where the SQL came from, for error locations (`datasets/task.sql`).
    pub file: String,
    pub sql: String,
    /// For a kept earlier version (named `<name>_v<version>`): what it's a
    /// version of. Its columns are filled from the contract that version
    /// published when it compiles.
    pub twin: Option<Twin>,
}

fn invalid(msg: impl Into<String>) -> DomainError {
    DomainError::Invalid(msg.into())
}

/// The core datasets: `datasets.yaml` joined with each `<name>.sql`. Every
/// declared dataset needs its file and every file its declaration.
pub fn core_sources() -> Result<Vec<DatasetSource>, DomainError> {
    let files: HashMap<&str, &str> = core_files::FILES.iter().copied().collect();
    let yaml = files
        .get("datasets.yaml")
        .ok_or_else(|| invalid("datasets/datasets.yaml is missing"))?;
    sources_from(
        yaml,
        "datasets",
        |name| files.get(name).map(|s| s.to_string()),
        || {
            files
                .keys()
                .filter_map(|f| f.strip_suffix(".sql"))
                .map(str::to_string)
                .collect()
        },
    )
}

/// How the declared contracts differ from the pinned ones — the golden
/// `dataset_contracts.json`, `{ "<name>": { "<version>": [columns] } }`,
/// every version each core dataset has published. A dataset's columns at a
/// pinned version must equal the pin (a changed doc included: a
/// database that recorded the version refuses to open otherwise); a
/// version the golden lacks is new and needs blessing. One line per
/// dataset that drifts.
pub fn contract_drift(golden: &serde_json::Value, decls: &[DatasetDecl]) -> Vec<String> {
    let mut out = Vec::new();
    for d in decls {
        match golden
            .get(&d.name)
            .and_then(|m| m.get(d.version.to_string()))
        {
            Some(pinned) => {
                let was: Result<Contract, _> = serde_json::from_value(pinned.clone());
                let change = match was {
                    Ok(was) => was.change_to(&d.fields, &d.key),
                    Err(e) => Some(format!("the pin no longer reads ({e})")),
                };
                if let Some(change) = change {
                    out.push(format!(
                        "{} v{}'s contract changed ({change}){}; bump its `version` in datasets.yaml",
                        d.name, d.version, field_group_context(d)
                    ));
                }
            }
            None => out.push(format!(
                "{} v{} isn't pinned yet; bless the golden with OXPLOW_BLESS=1",
                d.name, d.version
            )),
        }
    }
    out
}

/// `golden` with every declared dataset's current contract pinned at its
/// version when that version isn't pinned yet — a pinned version is
/// published and never rewritten, so a change to one still drifts (bump
/// its version). Earlier versions are kept: the file is the publication
/// history (what `OXPLOW_BLESS=1` writes).
pub fn pin_contracts(golden: &serde_json::Value, decls: &[DatasetDecl]) -> serde_json::Value {
    let mut golden = golden.as_object().cloned().unwrap_or_default();
    for d in decls {
        let versions = golden
            .entry(d.name.clone())
            .or_insert_with(|| serde_json::Value::Object(Default::default()));
        if let Some(map) = versions.as_object_mut() {
            map.entry(d.version.to_string())
                .or_insert_with(|| contract_json(d));
        }
    }
    serde_json::Value::Object(golden)
}

/// What a dataset version promises: its columns and its key (the golden's
/// and `dataset_contract`'s shape).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contract {
    pub columns: Vec<DatasetField>,
    #[serde(default)]
    pub key: Vec<String>,
}

impl Contract {
    /// The first difference from this contract to `columns` / `key`, in
    /// words; `None` when they are the same promise. The one comparison
    /// of a published contract with a declared one: startup
    /// (`check_contract`), the golden test (`contract_drift`) and the
    /// published-pin guard (`rewritten_pins`) all use it, so none of them
    /// can accept what another refuses.
    pub fn change_to(&self, columns: &[DatasetField], key: &[String]) -> Option<String> {
        if self.columns != columns {
            Some(contract_change(&self.columns, columns))
        } else if self.key != key {
            Some(format!("its key became [{}]", key.join(", ")))
        } else {
            None
        }
    }
}

/// The pinned contracts of `published` (the golden as last committed) that
/// `golden` rewrote or dropped. A pinned version is published: databases
/// recorded it and refuse to open when it changes, so the only way to
/// change a contract is a new `version`. One line per version.
pub fn rewritten_pins(published: &serde_json::Value, golden: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(names) = published.as_object() else {
        return out;
    };
    for (name, versions) in names {
        let Some(versions) = versions.as_object() else {
            continue;
        };
        for (version, was) in versions {
            let was: Contract = serde_json::from_value(was.clone()).unwrap_or_default();
            let now = golden.get(name).and_then(|m| m.get(version));
            let change = match now {
                None => Some("it was removed".to_string()),
                Some(now) => match serde_json::from_value::<Contract>(now.clone()) {
                    Ok(now) => was.change_to(&now.columns, &now.key),
                    Err(e) => Some(format!("it no longer reads ({e})")),
                },
            };
            if let Some(change) = change {
                out.push(format!(
                    "{name} v{version} is already published and its pinned contract changed ({change}); \
                     restore it and bump `version` in datasets.yaml instead"
                ));
            }
        }
    }
    out
}

fn contract_json(d: &DatasetDecl) -> serde_json::Value {
    serde_json::json!({ "columns": contract_columns(&d.fields), "key": d.key })
}

/// The 1-based line of each declaration `name: <dataset>` in `text`, the first
/// when a name repeats.
fn decl_lines(text: &str) -> HashMap<&str, usize> {
    let mut lines = HashMap::new();
    for (i, line) in text.lines().enumerate() {
        let rest = line.trim_start().trim_start_matches("- ").trim_start();
        if let Some(value) = rest.strip_prefix("name:") {
            let name = value.trim().trim_matches(|c| c == '"' || c == '\'');
            lines.entry(name).or_insert(i + 1);
        }
    }
    lines
}

/// An `every:` clock is one the grammar reads; an incremental dataset's
/// watermark is its key — one INTEGER column, unique per row (a row id, a
/// seq). Appending takes the rows past the table's highest watermark, so a
/// value two rows shared would let the second slip under it unseen; a
/// unique one can't.
fn check_materialize(decl: &DatasetDecl, at: &str) -> Result<(), DomainError> {
    match &decl.materialize {
        Some(m @ Materialize::Every { every }) if m.every().is_none() => Err(invalid(format!(
            "{at}: `{}` materializes `every: {every}`, which isn't a duration; use minutes (`15m`) or hours (`2h`)",
            decl.name
        ))),
        Some(Materialize::Incremental { incremental }) => {
            if decl.key.is_empty() {
                return Err(invalid(format!(
                    "{at}: `{}` is incremental but declares no key — the key is what keeps an appended row from repeating; declare `key:`",
                    decl.name
                )));
            }
            let integer = decl.fields.iter().any(|c| {
                c.name == incremental.trim() && c.sql_type.eq_ignore_ascii_case("INTEGER")
            });
            if !integer {
                return Err(invalid(format!(
                    "{at}: `{}`'s watermark `{}` must be an INTEGER column it declares",
                    decl.name,
                    incremental.trim()
                )));
            }
            if decl.key.as_slice() != [incremental.trim()] {
                return Err(invalid(format!(
                    "{at}: `{}`'s watermark `{}` must be its key (`key: [{}]`) — a value unique per row, like a row id or seq; rows sharing a watermark would be skipped",
                    decl.name,
                    incremental.trim(),
                    incremental.trim()
                )));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// An incremental dataset's SQL keeps a row once it has appeared and never
/// rewrites one — a filter and projection over inner joins of append-only
/// inputs: no grouping, de-duplication, window, cap, set operation, outer
/// join, subquery (`EXISTS`, `IN (SELECT …)`, a scalar one — a row already
/// appended would change when a later row lands on another input),
/// randomness or reading of the clock (`file:line` of the first, pointing
/// at `on_change`).
fn check_incremental_sql(decl: &DatasetDecl, sql: &str, file: &str) -> Result<(), DomainError> {
    if decl
        .materialize
        .as_ref()
        .and_then(Materialize::incremental)
        .is_none()
    {
        return Ok(());
    }
    const AGGREGATES: [&str; 12] = [
        "count",
        "sum",
        "avg",
        "total",
        "min",
        "max",
        "group_concat",
        "string_agg",
        "json_group_array",
        "json_group_object",
        "random",
        "randomblob",
    ];
    const CLOCK: [&str; 6] = [
        "date",
        "time",
        "datetime",
        "julianday",
        "strftime",
        "unixepoch",
    ];
    let tokens = crate::sql_tokens::tokenize(sql)?;
    let sig: Vec<_> = crate::sql_tokens::significant(&tokens).collect();
    let mut selects = 0;
    for (i, t) in sig.iter().enumerate() {
        let next = sig.get(i + 1);
        let called = next.is_some_and(|n| n.is_punct('('));
        if t.is_word("select") {
            selects += 1;
        }
        let outer = ["left", "right", "full"].iter().any(|w| t.is_word(w))
            && sig[i + 1..].iter().take(2).any(|n| n.is_word("join"));
        let what = if t.is_word("group") && next.is_some_and(|n| n.is_word("by")) {
            Some("GROUP BY".to_string())
        } else if outer {
            Some(format!("{} JOIN", t.text.to_ascii_uppercase()))
        } else if t.is_word("exists") || (t.is_word("select") && selects > 1) {
            Some("a subquery".to_string())
        } else if ["distinct", "over", "limit", "union", "intersect", "except"]
            .iter()
            .any(|w| t.is_word(w))
        {
            Some(t.text.to_ascii_uppercase())
        } else if called && AGGREGATES.iter().chain(CLOCK.iter()).any(|w| t.is_word(w)) {
            Some(format!("{}(", t.text.to_ascii_lowercase()))
        } else if ["current_date", "current_time", "current_timestamp"]
            .iter()
            .any(|w| t.is_word(w))
            || (t.kind == crate::sql_tokens::TokenKind::Str && t.text.eq_ignore_ascii_case("'now'"))
        {
            Some(format!("the clock (`{}`)", t.text))
        } else {
            None
        };
        if let Some(what) = what {
            let (line, _) = line_col(sql, t.start);
            return Err(invalid(format!(
                "{file}:{line}: `{}` is incremental, but its SQL uses {what} — appending rows past a watermark can't keep that right; use `materialize: on_change`",
                decl.name
            )));
        }
    }
    Ok(())
}

/// A key names declared columns, each once.
fn check_key(decl: &DatasetDecl, at: &str) -> Result<(), DomainError> {
    let mut seen = BTreeSet::new();
    for k in &decl.key {
        if !decl.fields.iter().any(|c| &c.name == k) {
            return Err(invalid(format!(
                "{at}: `{}`'s key names `{k}`, which isn't one of its columns",
                decl.name
            )));
        }
        if !seen.insert(k) {
            return Err(invalid(format!(
                "{at}: `{}`'s key names `{k}` twice",
                decl.name
            )));
        }
    }
    Ok(())
}

/// A relationship runs from one of the dataset's declared fields to
/// `<dataset>.<field>`. Whether that dataset and field exist is settled
/// when the datasets compile ([`relationships_json`]).
fn check_relationships(decl: &DatasetDecl, at: &str) -> Result<(), DomainError> {
    for r in &decl.relationships {
        if !decl.fields.iter().any(|f| f.name == r.from) {
            return Err(invalid(format!(
                "{at}: `{}`'s relationship from `{}` names no field it declares",
                decl.name, r.from
            )));
        }
        if r.target().is_none() {
            return Err(invalid(format!(
                "{at}: `{}`'s relationship to `{}` isn't `<dataset>.<field>`",
                decl.name, r.to
            )));
        }
    }
    Ok(())
}

/// A dataset's relationships resolved, as `v_dataset.relationships`
/// publishes them — `[{ from, to, to_view, to_field }]`, `None` when none
/// resolves — and the problems with the rest. `view_of` resolves a
/// dataset name the way a `ref()` does; a target naming no dataset, or no
/// field of one, is a problem and isn't published.
fn relationships_json(
    conn: &Connection,
    decl: &DatasetDecl,
    view_of: &dyn Fn(&str) -> Option<String>,
) -> (Option<String>, Vec<String>) {
    let mut out = Vec::with_capacity(decl.relationships.len());
    let mut problems = Vec::new();
    for r in &decl.relationships {
        let Some((dataset, field)) = r.target() else {
            problems.push(format!(
                "`{}`'s relationship to `{}` isn't `<dataset>.<field>`",
                decl.name, r.to
            ));
            continue;
        };
        let Some(view) = view_of(dataset) else {
            problems.push(format!(
                "`{}`'s relationship to `{}`: `{dataset}` names no dataset",
                decl.name, r.to
            ));
            continue;
        };
        let has = match view_columns(conn, &view) {
            Ok(cols) => cols.iter().any(|(name, _)| name == field),
            Err(e) => {
                problems.push(format!("`{}`'s relationship to `{}`: {e}", decl.name, r.to));
                continue;
            }
        };
        if !has {
            problems.push(format!(
                "`{}`'s relationship to `{}`: `{view}` has no field `{field}`",
                decl.name, r.to
            ));
            continue;
        }
        out.push(serde_json::json!({
            "from": r.from, "to": r.to, "to_view": view, "to_field": field,
        }));
    }
    let json = (!out.is_empty()).then(|| serde_json::Value::Array(out).to_string());
    (json, problems)
}

/// Record a published dataset's resolved relationships.
fn record_relationships(conn: &Connection, view: &str, json: &str) -> Result<(), DomainError> {
    conn.execute(
        "UPDATE dataset SET relationships_json = ?2 WHERE view = ?1",
        params![view, json],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CoreDatasetManifest {
    #[serde(default)]
    field_groups: BTreeMap<String, Vec<DatasetField>>,
    datasets: Vec<serde_yaml::Mapping>,
}

/// Join a `datasets.yaml` with its SQL files (`file(name)` reads
/// `<name>.sql`; `sql_files()` lists the stems present).
pub fn sources_from(
    yaml: &str,
    dir: &str,
    file: impl Fn(&str) -> Option<String>,
    sql_files: impl Fn() -> Vec<String>,
) -> Result<Vec<DatasetSource>, DomainError> {
    let declared_in = format!("{dir}/datasets.yaml");
    let manifest: CoreDatasetManifest =
        serde_yaml::from_str(yaml).map_err(|e| invalid(format!("{declared_in}: {e}")))?;
    let lines = decl_lines(yaml);
    let mut decls = Vec::with_capacity(manifest.datasets.len());
    for mut entry in manifest.datasets {
        let at = match entry
            .get("name")
            .and_then(serde_yaml::Value::as_str)
            .and_then(|name| lines.get(name))
        {
            Some(line) => format!("{declared_in}:{line}"),
            None => declared_in.clone(),
        };
        let groups: Vec<String> = entry
            .remove("groups")
            .map(serde_yaml::from_value)
            .transpose()
            .map_err(|e| invalid(format!("{at}: groups: {e}")))?
            .unwrap_or_default();
        if !groups.is_empty() {
            entry
                .entry(serde_yaml::Value::String("fields".into()))
                .or_insert_with(|| serde_yaml::Value::Sequence(Vec::new()));
        }
        let mut decl: DatasetDecl = serde_yaml::from_value(serde_yaml::Value::Mapping(entry))
            .map_err(|e| invalid(format!("{at}: {e}")))?;
        decl.field_groups = groups;
        expand_field_groups(&mut decl, &manifest.field_groups, &at)?;
        check_key(&decl, &at)?;
        check_relationships(&decl, &at)?;
        check_materialize(&decl, &at)?;
        decls.push(decl);
    }
    join_sources(decls, dir, &declared_in, file, sql_files)
}

fn expand_field_groups(
    decl: &mut DatasetDecl,
    groups: &BTreeMap<String, Vec<DatasetField>>,
    at: &str,
) -> Result<(), DomainError> {
    if decl.field_groups.is_empty() {
        return Ok(());
    }
    let mut owners = BTreeMap::new();
    let mut combined = Vec::new();
    for group in &decl.field_groups {
        let fields = groups.get(group).ok_or_else(|| {
            invalid(format!(
                "{at}: `{}` uses unknown field group `{group}`",
                decl.name
            ))
        })?;
        for field in fields {
            if let Some(previous) = owners.insert(&field.name, group) {
                return Err(invalid(format!(
                    "{at}: `{}` declares field `{}` more than once in field groups `{previous}` and `{group}`",
                    decl.name, field.name,
                )));
            }
            combined.push(field.clone());
        }
    }
    for field in &decl.fields {
        if let Some(group) = owners.get(&field.name) {
            return Err(invalid(format!(
                "{at}: `{}` declares field `{}` in both field group `{group}` and its own fields",
                decl.name, field.name,
            )));
        }
    }
    combined.append(&mut decl.fields);
    decl.fields = combined;
    Ok(())
}

fn field_group_context(decl: &DatasetDecl) -> String {
    if decl.field_groups.is_empty() {
        String::new()
    } else {
        format!(
            " in dataset using field groups [{}]",
            decl.field_groups.join(", ")
        )
    }
}

/// Join declarations (from `declared_in`) with their `<name>.sql` files in
/// `dir`: every declared dataset needs its file and every file its
/// declaration.
pub fn join_sources(
    decls: Vec<DatasetDecl>,
    dir: &str,
    declared_in: &str,
    file: impl Fn(&str) -> Option<String>,
    sql_files: impl Fn() -> Vec<String>,
) -> Result<Vec<DatasetSource>, DomainError> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(decls.len());
    for decl in decls {
        check_key(&decl, declared_in)?;
        check_relationships(&decl, declared_in)?;
        check_materialize(&decl, declared_in)?;
        if !seen.insert(decl.name.clone()) {
            return Err(invalid(format!(
                "{declared_in}: dataset `{}` is declared twice",
                decl.name
            )));
        }
        let path = format!("{}.sql", decl.name);
        let sql = file(&path).ok_or_else(|| {
            invalid(format!(
                "{declared_in} declares `{}` but {dir}/{path} is missing",
                decl.name
            ))
        })?;
        for d in &decl.deprecated {
            if d.version >= decl.version {
                return Err(invalid(format!(
                    "{declared_in}: `{}` keeps version {} under deprecated, but it is at version {}",
                    decl.name, d.version, decl.version
                )));
            }
            let twin_sql = file(&d.file).ok_or_else(|| {
                invalid(format!(
                    "{declared_in} keeps `{}` v{} in {dir}/{}, which is missing",
                    decl.name, d.version, d.file
                ))
            })?;
            seen.insert(d.file.trim_end_matches(".sql").to_string());
            out.push(DatasetSource {
                decl: DatasetDecl {
                    name: format!("{}_v{}", decl.name, d.version),
                    version: d.version,
                    description: format!(
                        "{} (version {} of `{}`, kept until {}.)",
                        decl.description.trim_end_matches('.'),
                        d.version,
                        decl.name,
                        d.until
                    ),
                    fields: Vec::new(),
                    field_groups: Vec::new(),
                    relationships: Vec::new(),
                    key: Vec::new(),
                    tests: Vec::new(),
                    materialize: None,
                    ai_context: None,
                    open: false,
                    adds_to: None,
                    deprecated: Vec::new(),
                },
                file: format!("{dir}/{}", d.file),
                sql: twin_sql,
                twin: Some(Twin {
                    of: decl.name.clone(),
                    until: d.until.clone(),
                }),
            });
        }
        check_incremental_sql(&decl, &sql, &format!("{dir}/{path}"))?;
        out.push(DatasetSource {
            decl,
            file: format!("{dir}/{path}"),
            sql,
            twin: None,
        });
    }
    for stem in sql_files() {
        if !seen.contains(&stem) {
            return Err(invalid(format!(
                "{dir}/{stem}.sql has no entry in {declared_in}"
            )));
        }
    }
    Ok(out)
}

/// The view a core dataset publishes.
pub fn core_view(name: &str) -> String {
    format!("v_{name}")
}

/// A dataset resolved against the database: its view, its SQL with the
/// references replaced, and what it declared it reads.
#[derive(Debug, Clone)]
struct Resolved<'a> {
    source: &'a DatasetSource,
    view: String,
    sql: String,
    /// Views of the datasets it `ref()`s.
    refs: BTreeSet<String>,
    /// Tables it `source()`s.
    sources: BTreeSet<String>,
    /// Where it first wrote a `ref()`, for a cycle's error.
    first_ref_at: Option<String>,
}

fn at(src: &DatasetSource, offset: usize) -> String {
    let (line, col) = line_col(&src.sql, offset);
    format!("{}:{line}:{col}", src.file)
}

/// The one quoted-name argument of a `ref()` / `source()` call.
fn only_name(
    src: &DatasetSource,
    call: &crate::sql_tokens::Call,
    what: &str,
) -> Result<String, DomainError> {
    match call.args.as_slice() {
        [arg] => string_literal(arg).ok_or_else(|| {
            invalid(format!(
                "{}: {what}() takes one quoted name, e.g. {what}('task')",
                at(src, call.start)
            ))
        }),
        _ => Err(invalid(format!(
            "{}: {what}() takes one quoted name",
            at(src, call.start)
        ))),
    }
}

/// `"name"` — a quoted identifier.
fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A host-owned public dataset binding used in extension SQL. The tokenizer
/// excludes comments, string literals and qualified function names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReference {
    pub binding: String,
    pub start: usize,
    pub end: usize,
    pub line: usize,
}

pub fn import_references(sql: &str) -> Result<Vec<ImportReference>, DomainError> {
    calls(sql, "import_ref")?
        .into_iter()
        .map(|call| {
            let (line, column) = line_col(sql, call.start);
            let binding = match call.args.as_slice() {
                [arg] => string_literal(arg),
                _ => None,
            }
            .ok_or_else(|| {
                invalid(format!(
                    "{line}:{column}: import_ref() takes one quoted local import binding"
                ))
            })?;
            Ok(ImportReference {
                binding,
                start: call.start,
                end: call.end,
                line,
            })
        })
        .collect()
}

/// An extension's own configuration read in its SQL: `config('/pointer')`
/// is replaced, where the SQL is compiled or run, by the literal value at
/// that JSON pointer in the owning extension's effective configuration
/// (`defaults < project < personal`). The owner is fixed by where the SQL
/// is declared, so an extension reads only its own; core SQL reads none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigRead {
    pub pointer: String,
    pub start: usize,
    pub end: usize,
}

/// Every `config('/pointer')` in `sql`.
pub fn config_reads(sql: &str) -> Result<Vec<ConfigRead>, DomainError> {
    calls(sql, "config")?
        .into_iter()
        .map(|call| {
            let pointer = match call.args.as_slice() {
                [arg] => string_literal(arg),
                _ => None,
            }
            .filter(|p| p.starts_with('/'))
            .ok_or_else(|| {
                let (line, column) = line_col(sql, call.start);
                invalid(format!(
                    "{line}:{column}: config() takes one quoted JSON pointer, e.g. config('/coChange/minShared')"
                ))
            })?;
            Ok(ConfigRead {
                pointer,
                start: call.start,
                end: call.end,
            })
        })
        .collect()
}

/// The SQL literal for the value at `pointer` in `config`, or why there is
/// none: no configuration declared, or no such key. An object or an array
/// is its JSON text, quoted, for `json_each` / `json_extract`.
pub fn config_literal(config: Option<&serde_json::Value>, pointer: &str) -> Result<String, String> {
    use serde_json::Value;
    let Some(config) = config else {
        return Err(
            "config() reads the extension's own configuration, which it doesn't declare \
             (`configuration:` in extension.yaml)"
                .into(),
        );
    };
    match config.pointer(pointer) {
        None => Err(format!(
            "config('{pointer}') names no key of the extension's configuration"
        )),
        Some(Value::Null) => Ok("NULL".into()),
        Some(Value::Bool(b)) => Ok(if *b { "1" } else { "0" }.into()),
        Some(Value::Number(n)) => Ok(n.to_string()),
        Some(Value::String(text)) => Ok(format!("'{}'", text.replace('\'', "''"))),
        Some(json) => Ok(format!("'{}'", json.to_string().replace('\'', "''"))),
    }
}

/// `sql` with each `config('/pointer')` replaced by its literal in `config`.
pub fn substitute_config(
    sql: &str,
    config: Option<&serde_json::Value>,
) -> Result<String, DomainError> {
    let mut out = sql.to_string();
    for read in config_reads(sql)?.into_iter().rev() {
        let (line, column) = line_col(sql, read.start);
        let literal = config_literal(config, &read.pointer)
            .map_err(|why| invalid(format!("{line}:{column}: {why}")))?;
        out.replace_range(read.start..read.end, &literal);
    }
    Ok(out)
}

fn resolve<'a>(
    conn: &Connection,
    sources: &'a [DatasetSource],
    view_of: &dyn Fn(&str) -> String,
) -> Result<Vec<Resolved<'a>>, DomainError> {
    let names: BTreeSet<&str> = sources.iter().map(|s| s.decl.name.as_str()).collect();
    let tables = stored_tables(conn)?;
    let ref_view = |target: &str| names.contains(target).then(|| view_of(target));
    let source_ok = |table: &str| {
        if tables.contains(table) {
            Ok(())
        } else {
            Err("names no table".to_string())
        }
    };
    sources
        .iter()
        .map(|src| resolve_one(src, view_of(&src.decl.name), &ref_view, &source_ok, None))
        .collect()
}

/// Resolve one dataset's `ref()`s (through `ref_view`: a name → its view,
/// `None` when it names nothing) and `source()`s (`source_ok` says why a
/// table can't be read, if it can't).
fn resolve_one<'a>(
    src: &'a DatasetSource,
    view: String,
    ref_view: &dyn Fn(&str) -> Option<String>,
    source_ok: &dyn Fn(&str) -> Result<(), String>,
    config: Option<&serde_json::Value>,
) -> Result<Resolved<'a>, DomainError> {
    crate::sql_tokens::check_single_read(&src.sql)
        .map_err(|e| invalid(format!("{}: {e}", src.file)))?;
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for read in config_reads(&src.sql).map_err(|e| invalid(format!("{}: {e}", src.file)))? {
        let literal = config_literal(config, &read.pointer)
            .map_err(|why| invalid(format!("{}: {why}", at(src, read.start))))?;
        edits.push((read.start, read.end, literal));
    }
    let mut refs = BTreeSet::new();
    let mut first_ref_at = None;
    for call in calls(&src.sql, "ref").map_err(|e| invalid(format!("{}: {e}", src.file)))? {
        let target = only_name(src, &call, "ref")?;
        let Some(to) = ref_view(&target) else {
            return Err(invalid(format!(
                "{}: ref('{target}') names no dataset",
                at(src, call.start)
            )));
        };
        edits.push((call.start, call.end, quote(&to)));
        refs.insert(to);
        first_ref_at.get_or_insert_with(|| at(src, call.start));
    }
    let mut read_tables = BTreeSet::new();
    for call in calls(&src.sql, "source").map_err(|e| invalid(format!("{}: {e}", src.file)))? {
        let table = only_name(src, &call, "source")?;
        if is_materialized_table(&table) {
            return Err(invalid(format!(
                "{}: source('{table}') is a materialized dataset's table; read the dataset through \
                 ref() (a dataset may not read itself)",
                at(src, call.start)
            )));
        }
        source_ok(&table)
            .map_err(|why| invalid(format!("{}: source('{table}') {why}", at(src, call.start))))?;
        edits.push((call.start, call.end, quote(&table)));
        read_tables.insert(table);
    }
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    let mut sql = src.sql.clone();
    for (start, end, with) in edits {
        sql.replace_range(start..end, &with);
    }
    Ok(Resolved {
        source: src,
        view,
        sql: sql.trim().trim_end_matches(';').trim_end().to_string(),
        refs,
        sources: read_tables,
        first_ref_at,
    })
}

fn stored_tables(conn: &Connection) -> Result<BTreeSet<String>, DomainError> {
    let mut st = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .map_err(map_sql_err)?;
    let names = st
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(map_sql_err)?
        .collect::<rusqlite::Result<BTreeSet<_>>>()
        .map_err(map_sql_err)?;
    Ok(names)
}

/// The datasets in an order where each comes after every dataset it reads.
fn ordered(datasets: Vec<Resolved<'_>>) -> Result<Vec<Resolved<'_>>, DomainError> {
    let mut pending = datasets;
    let mut done: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::with_capacity(pending.len());
    while !pending.is_empty() {
        let (ready, waiting): (Vec<_>, Vec<_>) = pending
            .into_iter()
            .partition(|m| m.refs.iter().all(|r| done.contains(r)));
        if ready.is_empty() {
            let cycle: Vec<String> = waiting
                .iter()
                .map(|m| {
                    format!(
                        "{} ({})",
                        m.source.decl.name,
                        m.first_ref_at.clone().unwrap_or_default()
                    )
                })
                .collect();
            return Err(invalid(format!(
                "datasets read each other in a cycle: {}",
                cycle.join(", ")
            )));
        }
        done.extend(ready.iter().map(|m| m.view.clone()));
        out.extend(ready);
        pending = waiting;
    }
    Ok(out)
}

/// The view's columns as SQLite reports them: `(name, declared type)`.
pub fn view_columns(conn: &Connection, view: &str) -> Result<Vec<(String, String)>, DomainError> {
    let mut st = conn
        .prepare(&format!("PRAGMA table_info({})", quote(view)))
        .map_err(map_sql_err)?;
    let cols = st
        .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
        .map_err(map_sql_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(map_sql_err)?;
    Ok(cols)
}

/// Drop every compiled dataset's view (before the migrations run). An
/// extension's entity views stay: they are made when its sources sync,
/// not at open. A database from before the registry has none recorded.
pub fn drop_all(conn: &Connection) -> Result<(), DomainError> {
    let has_registry: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'dataset')",
            [],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;
    if !has_registry {
        return Ok(());
    }
    // Before V109 every registered dataset was compiled.
    let has_kind: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('dataset') WHERE name = 'kind')",
            [],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;
    let views: Vec<String> = {
        let mut st = conn
            .prepare(if has_kind {
                "SELECT view FROM dataset WHERE kind = 'sql'"
            } else {
                "SELECT view FROM dataset"
            })
            .map_err(map_sql_err)?;
        let rows = st
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(map_sql_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_sql_err)?;
        rows
    };
    for view in views {
        conn.execute_batch(&format!("DROP VIEW IF EXISTS {}", quote(&view)))
            .map_err(map_sql_err)?;
    }
    // Extensions' datasets are recompiled after the open
    // (`compile_extensions`); until then the registry lists none of them.
    if has_kind {
        conn.execute(
            "DELETE FROM dataset WHERE kind = 'sql' AND owner <> ?1",
            [CORE],
        )
        .map_err(map_sql_err)?;
    }
    Ok(())
}

/// Whether a source compiles: a kept earlier version is kept only until
/// its date, and only if its version published.
enum Kept {
    Yes(Box<DatasetSource>),
    /// Why not.
    No(String),
}

/// A source ready to compile: a kept earlier version gets the columns its
/// version published (`dataset_contract`).
fn fill_twin(
    conn: &Connection,
    src: &DatasetSource,
    view_of: &dyn Fn(&str) -> String,
    today: &str,
) -> Result<Kept, DomainError> {
    let Some(twin) = &src.twin else {
        return Ok(Kept::Yes(Box::new(src.clone())));
    };
    if twin.until.as_str() < today {
        return Ok(Kept::No(format!(
            "{}: `{}` v{} was kept until {}; remove it from `deprecated`",
            src.file, twin.of, src.decl.version, twin.until
        )));
    }
    let stored = stored_contract(conn, &view_of(&twin.of), src.decl.version)?;
    let contract = match stored {
        Some(c) => c,
        None => {
            return Ok(Kept::No(format!(
                "{}: no published contract for `{}` v{} to keep",
                src.file, twin.of, src.decl.version
            )))
        }
    };
    let mut filled = src.clone();
    filled.decl.fields = contract.columns;
    filled.decl.key = contract.key;
    Ok(Kept::Yes(Box::new(filled)))
}

pub(crate) fn today() -> String {
    oxplow_domain::Timestamp::now()
        .to_text()
        .chars()
        .take(10)
        .collect()
}

/// Compile the core datasets on `conn` (after migrations, at every open).
pub fn compile_core(conn: &mut Connection) -> Result<(), DomainError> {
    let sources = core_sources()?;
    compile(conn, CORE, &sources, &core_view)
}

/// Compile `owner`'s datasets in one transaction: drop the views it had,
/// create the new ones in order, check each one's lineage and contract,
/// and record them. Nothing changes if any dataset fails.
pub fn compile(
    conn: &mut Connection,
    owner: &str,
    sources: &[DatasetSource],
    view_of: &dyn Fn(&str) -> String,
) -> Result<(), DomainError> {
    // Each dataset's reads are checked under the recording authorizer
    // (`ReadSession`), which a connection opened by hand hasn't had yet.
    crate::authorizer::install(conn).map_err(map_sql_err)?;
    let tx = conn.transaction().map_err(map_sql_err)?;
    // A core twin past its date (or never published) is simply not kept.
    let today = today();
    let mut kept = Vec::with_capacity(sources.len());
    for s in sources {
        if let Kept::Yes(s) = fill_twin(&tx, s, view_of, &today)? {
            kept.push(*s);
        }
    }
    let sources = kept;
    let datasets = ordered(resolve(&tx, &sources, view_of)?)?;
    let previous: Vec<String> = {
        let mut st = tx
            .prepare("SELECT view FROM dataset WHERE owner = ?1 AND kind = 'sql'")
            .map_err(map_sql_err)?;
        let rows = st
            .query_map([owner], |r| r.get::<_, String>(0))
            .map_err(map_sql_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_sql_err)?;
        rows
    };
    for view in previous.iter().chain(datasets.iter().map(|m| &m.view)) {
        tx.execute_batch(&format!("DROP VIEW IF EXISTS {}", quote(view)))
            .map_err(map_sql_err)?;
    }
    tx.execute(
        "DELETE FROM dataset WHERE owner = ?1 AND kind = 'sql'",
        [owner],
    )
    .map_err(map_sql_err)?;
    let now = ts_to_string(oxplow_domain::Timestamp::now());
    for m in &datasets {
        publish(&tx, m, owner, &now, Pass::Publish)?;
    }
    // Every dataset is published now: a relationship may point at any.
    let published: BTreeSet<String> = datasets.iter().map(|m| m.view.clone()).collect();
    let target = |name: &str| Some(view_of(name)).filter(|v| published.contains(v));
    for m in &datasets {
        let (json, problems) = relationships_json(&tx, &m.source.decl, &target);
        if !problems.is_empty() {
            return Err(invalid(format!(
                "{}: {}",
                m.source.file,
                problems.join("; ")
            )));
        }
        if let Some(json) = json {
            record_relationships(&tx, &m.view, &json)?;
        }
    }
    tx.commit().map_err(map_sql_err)
}

/// Create one resolved dataset's view, check its lineage and contract, and
/// record it.
fn publish(
    conn: &Connection,
    m: &Resolved<'_>,
    owner: &str,
    now: &str,
    mode: Pass,
) -> Result<(), DomainError> {
    let decl = &m.source.decl;
    let create = match mode {
        Pass::Publish => "CREATE VIEW",
        Pass::Check => "CREATE TEMP VIEW",
    };
    conn.execute_batch(&format!("{create} {} AS {}", quote(&m.view), m.sql))
        .map_err(|e| invalid(format!("{}: {e}", m.source.file)))?;
    check_lineage(conn, m)?;
    check_contract(conn, m, now, mode == Pass::Publish)?;
    if mode == Pass::Check {
        return Ok(());
    }
    if decl.materialize.is_some() {
        // The SELECT checked out: publish the view over its table instead.
        conn.execute_batch(&format!("DROP VIEW {}", quote(&m.view)))
            .map_err(map_sql_err)?;
        materialize_table(conn, &m.view, &decl.fields, &decl.key)?;
        let columns: Vec<String> = decl.fields.iter().map(|c| quote(&c.name)).collect();
        conn.execute_batch(&format!(
            "CREATE VIEW {} AS SELECT {} FROM {}",
            quote(&m.view),
            columns.join(", "),
            quote(&materialized_table(&m.view))
        ))
        .map_err(map_sql_err)?;
    }
    conn.execute(
        "INSERT INTO dataset (view, name, owner, version, description, sql, compiled_at, materialize,
                            ai_context_json, column_ai_context_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            m.view,
            decl.name,
            owner,
            decl.version,
            decl.description,
            m.sql,
            now,
            decl.materialize.as_ref().map(Materialize::recorded),
            AiContext::to_column(&decl.ai_context),
            column_ai_context_json(&decl.fields)
        ],
    )
    .map_err(map_sql_err)?;
    for (input, kind) in m
        .refs
        .iter()
        .map(|r| (r, "ref"))
        .chain(m.sources.iter().map(|s| (s, "source")))
    {
        conn.execute(
            "INSERT INTO dataset_input (view, input, kind) VALUES (?1, ?2, ?3)",
            params![m.view, input, kind],
        )
        .map_err(map_sql_err)?;
    }
    Ok(())
}

/// The table a materialized dataset's view reads, with the contract's
/// columns and types: kept when it already has them (its rows are the
/// last recompute's), else recreated empty for the first recompute to
/// fill. Not STRICT: a computed (untyped) contract column stays untyped,
/// as the view reports it.
fn materialize_table(
    conn: &Connection,
    view: &str,
    columns: &[DatasetField],
    key: &[String],
) -> Result<(), DomainError> {
    let table = materialized_table(view);
    // Each column with its place in the primary key (0 when not in it).
    let wanted: Vec<(String, String, i64)> = columns
        .iter()
        .map(|c| {
            let pk = key
                .iter()
                .position(|k| k == &c.name)
                .map_or(0, |i| i as i64 + 1);
            (c.name.clone(), c.sql_type.clone(), pk)
        })
        .collect();
    let have: Vec<(String, String, i64)> = conn
        .prepare("SELECT name, type, pk FROM pragma_table_info(?1) ORDER BY cid")
        .and_then(|mut st| {
            st.query_map([&table], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect()
        })
        .map_err(map_sql_err)?;
    if have == wanted {
        return Ok(());
    }
    let mut defs: Vec<String> = columns
        .iter()
        .map(|c| {
            format!("{} {}", quote(&c.name), c.sql_type)
                .trim()
                .to_string()
        })
        .collect();
    if !key.is_empty() {
        let cols: Vec<String> = key.iter().map(|k| quote(k)).collect();
        defs.push(format!("PRIMARY KEY ({})", cols.join(", ")));
    }
    conn.execute_batch(&format!(
        "DROP TABLE IF EXISTS {t}; CREATE TABLE {t} ({});",
        defs.join(", "),
        t = quote(&table)
    ))
    .map_err(map_sql_err)?;
    crate::table_generations::note_write_tx(conn, &table)?;
    // Its last recompute is gone with its rows: the next is its first
    // build, whatever its clock says.
    conn.execute("DELETE FROM asset_state WHERE asset = ?1", [view])
        .map_err(map_sql_err)?;
    Ok(())
}

/// Drop the tables of materialized datasets that are no longer published
/// (run once every dataset is registered: after the extensions' pass).
fn drop_orphaned_tables(conn: &Connection) -> Result<(), DomainError> {
    let orphans: Vec<String> = {
        let mut st = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'm\\_v\\_%' ESCAPE '\\'
                   AND substr(name, 3) NOT IN (SELECT view FROM dataset WHERE materialize IS NOT NULL)",
            )
            .map_err(map_sql_err)?;
        let rows = st
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(map_sql_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_sql_err)?;
        rows
    };
    for table in orphans {
        conn.execute_batch(&format!("DROP TABLE {}", quote(&table)))
            .map_err(map_sql_err)?;
    }
    Ok(())
}

/// Everything SQLite reports the view reading is declared — a `ref()` or
/// `source()` — so lineage is complete. The other way round needs no
/// check: each declared input is one of those calls in the SQL itself,
/// substituted into it, so it's read by construction (and SQLite can't
/// always say so: a dataset made only of CTEs reports its reads under the
/// CTEs' names, never its view's).
fn check_lineage(conn: &Connection, m: &Resolved<'_>) -> Result<(), DomainError> {
    let session = crate::semantic_layer::ReadSession::open(
        conn,
        crate::semantic_layer::Access::Record,
        &m.sql,
    )?;
    conn.prepare(&m.sql)
        .map_err(|e| invalid(format!("{}: {e}", m.source.file)))?;
    let (views, tables) = session.direct_inputs();
    drop(session);
    let undeclared: Vec<String> = views
        .difference(&m.refs)
        .chain(tables.difference(&m.sources))
        .cloned()
        .collect();
    if undeclared.is_empty() {
        return Ok(());
    }
    Err(invalid(format!(
        "{}: reads {} without ref()/source()",
        m.source.file,
        undeclared.join(", ")
    )))
}

/// The view's columns are the declared ones, and a contract recorded for
/// this version is unchanged; with `record`, a first contract is recorded.
fn check_contract(
    conn: &Connection,
    m: &Resolved<'_>,
    now: &str,
    record: bool,
) -> Result<(), DomainError> {
    let decl = &m.source.decl;
    let mut actual = view_columns(conn, &m.view)?;
    let declared: Vec<(String, String)> = decl
        .fields
        .iter()
        .map(|c| (c.name.clone(), c.sql_type.clone()))
        .collect();
    if decl.open {
        // A union's column types are its arms' (untyped fields, `open_problems`).
        for (_, t) in actual.iter_mut() {
            t.clear();
        }
    }
    if actual != declared {
        return Err(invalid(format!(
            "{}: the view's columns {} differ from its declared contract {}",
            m.source.file,
            show(&actual),
            show(&declared)
        )));
    }
    match stored_contract(conn, &m.view, decl.version)? {
        None if !record => Ok(()),
        None => {
            let columns = serde_json::to_string(&contract_columns(&decl.fields))
                .map_err(|e| invalid(e.to_string()))?;
            let key = serde_json::to_string(&decl.key).map_err(|e| invalid(e.to_string()))?;
            conn.execute(
                "INSERT INTO dataset_contract (view, version, columns_json, key_json, recorded_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![m.view, decl.version, columns, key, now],
            )
            .map_err(map_sql_err)?;
            Ok(())
        }
        Some(before) => match before.change_to(&decl.fields, &decl.key) {
            Some(change) => Err(invalid(format!(
                "{}: {} v{}'s contract changed ({change}){}; bump its version",
                m.source.file,
                decl.name,
                decl.version,
                field_group_context(decl)
            ))),
            None => Ok(()),
        },
    }
}

/// The contract `(view, version)` recorded, if it published.
fn stored_contract(
    conn: &Connection,
    view: &str,
    version: u32,
) -> Result<Option<Contract>, DomainError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT columns_json, key_json FROM dataset_contract WHERE view = ?1 AND version = ?2",
            params![view, version],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(map_sql_err)?;
    row.map(|(columns, key)| {
        Ok(Contract {
            columns: serde_json::from_str(&columns).map_err(|e| invalid(e.to_string()))?,
            key: serde_json::from_str(&key).map_err(|e| invalid(e.to_string()))?,
        })
    })
    .transpose()
}

fn show(cols: &[(String, String)]) -> String {
    let parts: Vec<String> = cols
        .iter()
        .map(|(n, t)| {
            if t.is_empty() {
                n.clone()
            } else {
                format!("{n} {t}")
            }
        })
        .collect();
    format!("[{}]", parts.join(", "))
}

/// The first difference between two contracts, in words.
pub fn contract_change(before: &[DatasetField], after: &[DatasetField]) -> String {
    for (i, a) in after.iter().enumerate() {
        match before.get(i) {
            None => return format!("column `{}` added", a.name),
            Some(b) if b.name != a.name => {
                return format!("column `{}` became `{}`", b.name, a.name)
            }
            Some(b) if b.sql_type != a.sql_type => {
                return format!(
                    "column `{}` changed type from `{}` to `{}`",
                    a.name, b.sql_type, a.sql_type
                )
            }
            Some(b) if b.doc != a.doc => return format!("column `{}`'s doc changed", a.name),
            _ => {}
        }
    }
    match before.get(after.len()) {
        Some(b) => format!("column `{}` removed", b.name),
        None => "no column changed".into(),
    }
}

/// Rows to write into tables, in order: `(table, [row])`, each row a JSON
/// object of column → value.
pub type FixtureRows = Vec<(String, Vec<serde_json::Map<String, serde_json::Value>>)>;

/// Whether an incremental dataset kept by appending holds what a full refill
/// would (P8.B5): `before` written, the dataset built whole, `after` written,
/// the rows past its watermark appended — then compared with the SELECT's
/// rows now. `None` when they match; else what differs, or why the
/// append failed. Run it in a rehearsal:
/// it writes the rows and a temp table.
pub fn incremental_matches_full(
    tx: &Connection,
    view: &str,
    decl: &DatasetDecl,
    before: &FixtureRows,
    after: &FixtureRows,
) -> Result<Option<String>, DomainError> {
    let Some(watermark) = decl.materialize.as_ref().and_then(Materialize::incremental) else {
        return Ok(None);
    };
    // As compiled; a dataset that didn't compile has no row (and `check`
    // reported why).
    let sql: Option<String> = tx
        .query_row("SELECT sql FROM dataset WHERE view = ?1", [view], |r| {
            r.get(0)
        })
        .optional()
        .map_err(map_sql_err)?;
    let Some(sql) = sql else {
        return Ok(None);
    };
    let sql = sql.as_str();
    // The fixture's rows are the tables' rows: what a running oxplow already
    // wrote there (a deployment's own events, in a throwaway) would collide
    // with them or join the dataset. This is a rehearsal; none of it stays.
    for (table, _) in before.iter().chain(after) {
        tx.execute(&format!("DELETE FROM {}", quote(table)), [])
            .map_err(map_sql_err)?;
    }
    write_fixture_rows(tx, before)?;
    let mut defs: Vec<String> = decl
        .fields
        .iter()
        .map(|c| {
            format!("{} {}", quote(&c.name), c.sql_type)
                .trim()
                .to_string()
        })
        .collect();
    let key: Vec<String> = decl.key.iter().map(|k| quote(k)).collect();
    defs.push(format!("PRIMARY KEY ({})", key.join(", ")));
    tx.execute_batch(&format!(
        "DROP TABLE IF EXISTS temp.incremental_held;
         CREATE TEMP TABLE incremental_held ({});
         INSERT INTO temp.incremental_held SELECT * FROM ({sql});",
        defs.join(", ")
    ))
    .map_err(map_sql_err)?;
    write_fixture_rows(tx, after)?;
    let mark: Option<i64> = tx
        .query_row(
            &format!(
                "SELECT max({}) FROM temp.incremental_held",
                quote(watermark)
            ),
            [],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;
    let appended = tx.execute(
        &format!(
            "INSERT INTO temp.incremental_held SELECT * FROM ({sql})
             WHERE ?1 IS NULL OR {} > ?1",
            quote(watermark)
        ),
        [mark],
    );
    if let Err(e) = appended {
        // With the watermark the key, only SQL that emits one key
        // twice hits it — and at run time that's a failure every time.
        return Ok(Some(format!(
            "fails to append the rows past `{watermark}`: {e} — its SQL emits one key more than once"
        )));
    }
    let count = |q: String| -> Result<i64, DomainError> {
        tx.query_row(&format!("SELECT count(*) FROM ({q})"), [], |r| r.get(0))
            .map_err(map_sql_err)
    };
    let missed = count(format!(
        "SELECT * FROM ({sql}) EXCEPT SELECT * FROM temp.incremental_held"
    ))?;
    let extra = count(format!(
        "SELECT * FROM temp.incremental_held EXCEPT SELECT * FROM ({sql})"
    ))?;
    Ok((missed > 0 || extra > 0).then(|| {
        format!(
            "after appending the rows past `{watermark}` it misses {missed} row(s) a full refill holds and keeps {extra} it doesn't"
        )
    }))
}

/// Write `rows` into their tables.
fn write_fixture_rows(tx: &Connection, rows: &FixtureRows) -> Result<(), DomainError> {
    for (table, rows) in rows {
        for row in rows {
            let cols: Vec<String> = row.keys().map(|k| quote(k)).collect();
            let marks: Vec<String> = (1..=row.len()).map(|i| format!("?{i}")).collect();
            let values: Vec<rusqlite::types::Value> = row.values().map(sql_value).collect();
            tx.execute(
                &format!(
                    "INSERT INTO {} ({}) VALUES ({})",
                    quote(table),
                    cols.join(", "),
                    marks.join(", ")
                ),
                rusqlite::params_from_iter(values),
            )
            .map_err(|e| invalid(format!("a fixture row for `{table}`: {e}")))?;
        }
    }
    Ok(())
}

fn sql_value(v: &serde_json::Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as V;
    match v {
        serde_json::Value::Null => V::Null,
        serde_json::Value::Bool(b) => V::Integer(i64::from(*b)),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => V::Integer(i),
            None => V::Real(n.as_f64().unwrap_or_default()),
        },
        serde_json::Value::String(s) => V::Text(s.clone()),
        other => V::Text(other.to_string()),
    }
}

/// One declared test's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestResult {
    pub view: String,
    pub test: String,
    /// `passed`, `failed` (rows broke it) or `error` (it didn't run).
    pub state: &'static str,
    pub detail: Option<String>,
}

/// Run the declared tests of `sources` and record each result in
/// `dataset_test`.
pub fn run_tests(
    conn: &Connection,
    sources: &[DatasetSource],
    view_of: &dyn Fn(&str) -> String,
) -> Result<Vec<TestResult>, DomainError> {
    let now = ts_to_string(oxplow_domain::Timestamp::now());
    let mut out = Vec::new();
    for src in sources {
        let view = view_of(&src.decl.name);
        conn.execute("DELETE FROM dataset_test WHERE view = ?1", [&view])
            .map_err(map_sql_err)?;
        let key = (!src.decl.key.is_empty()).then(|| key_test(&src.decl.key, &view));
        let declared = src.decl.tests.iter().map(|t| {
            test_sql(t, &view, view_of).map_err(|e| invalid(format!("{}: {e}", src.file)))
        });
        for test in key.into_iter().map(Ok).chain(declared) {
            let (name, failing) = test?;
            let result = conn.query_row(&format!("SELECT count(*) FROM ({failing})"), [], |r| {
                r.get::<_, i64>(0)
            });
            let (state, detail) = match result {
                Ok(0) => ("passed", None),
                Ok(n) => ("failed", Some(format!("{n} row(s) break it"))),
                Err(e) => ("error", Some(e.to_string())),
            };
            conn.execute(
                "INSERT INTO dataset_test (view, test, state, detail, ran_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![view, name, state, detail, now],
            )
            .map_err(map_sql_err)?;
            out.push(TestResult {
                view: view.clone(),
                test: name,
                state,
                detail,
            });
        }
    }
    Ok(out)
}

/// The test a key implies: its columns are never null, and no two rows
/// share them.
fn key_test(key: &[String], view: &str) -> (String, String) {
    let cols: Vec<String> = key.iter().map(|c| quote(c)).collect();
    let nulls: Vec<String> = cols.iter().map(|c| format!("{c} IS NULL")).collect();
    (
        format!("key({})", key.join(", ")),
        format!(
            "SELECT 1 FROM {v} WHERE {} UNION ALL SELECT 1 FROM {v} GROUP BY {} HAVING count(*) > 1",
            nulls.join(" OR "),
            cols.join(", "),
            v = quote(view)
        ),
    )
}

/// A test's name and the query returning the rows that break it.
fn test_sql(
    t: &TestDecl,
    view: &str,
    view_of: &dyn Fn(&str) -> String,
) -> Result<(String, String), DomainError> {
    let v = quote(view);
    let lit = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let kinds = [
        t.not_null.is_some(),
        t.unique.is_some(),
        t.accepted_values.is_some(),
        t.relationships.is_some(),
        t.sql.is_some(),
    ];
    if kinds.iter().filter(|b| **b).count() != 1 {
        return Err(invalid(
            "a test is one of not_null, unique, accepted_values, relationships or sql",
        ));
    }
    Ok(if let Some(c) = &t.not_null {
        (
            format!("not_null({c})"),
            format!("SELECT 1 FROM {v} WHERE {} IS NULL", quote(c)),
        )
    } else if let Some(c) = &t.unique {
        (
            format!("unique({c})"),
            format!(
                "SELECT {c} FROM {v} WHERE {c} IS NOT NULL GROUP BY {c} HAVING count(*) > 1",
                c = quote(c)
            ),
        )
    } else if let Some(a) = &t.accepted_values {
        let values: Vec<String> = a.values.iter().map(|x| lit(x)).collect();
        (
            format!("accepted_values({})", a.column),
            format!(
                "SELECT 1 FROM {v} WHERE {c} IS NOT NULL AND {c} NOT IN ({})",
                values.join(", "),
                c = quote(&a.column)
            ),
        )
    } else if let Some(r) = &t.relationships {
        (
            format!("relationships({} -> {}.{})", r.column, r.to, r.field),
            format!(
                "SELECT 1 FROM {v} a WHERE a.{c} IS NOT NULL
                   AND NOT EXISTS (SELECT 1 FROM {to} b WHERE b.{f} = a.{c})",
                c = quote(&r.column),
                to = quote(&view_of(&r.to)),
                f = quote(&r.field)
            ),
        )
    } else {
        let q = t.sql.clone().unwrap_or_default();
        (format!("sql({})", q.trim()), q)
    })
}

/// One extension's datasets, as its manifest declares them.
#[derive(Debug, Clone)]
pub struct ExtensionDatasets {
    pub extension: String,
    /// Its manifest's `namespace:`, which names its datasets
    /// (`v_<namespace>_<name>`): extensions sharing one share its names.
    pub namespace: String,
    pub sources: Vec<DatasetSource>,
    /// The extension's effective configuration (`defaults < project <
    /// personal`) that its datasets' `config('/pointer')` reads are compiled
    /// against; `None` when it declares none.
    pub config: Option<serde_json::Value>,
    /// The views of its entities a collector that reads repo files writes:
    /// they, and every dataset over them, are file-derived.
    pub file_entities: BTreeSet<String>,
    /// The views it exports: another extension may read one that is
    /// file-derived.
    pub shares: BTreeSet<String>,
}

/// Why another extension can't read `view`: its rows came from repo files
/// read under `owner`'s grant, and `owner` doesn't export it.
pub fn file_derived_refusal(view: &str, owner: &str) -> String {
    format!(
        "`{view}` holds rows from repo files read under extension `{owner}`'s `files.read`; \
         another extension can't read it unless `{owner}` exports it"
    )
}

/// Source-located candidate diagnostics, grouped by owning extension.
pub type ExtensionDatasetErrors = BTreeMap<String, Vec<String>>;

/// The view an extension's dataset (or entity) publishes:
/// `v_<namespace>_<name>`, dashes as underscores. The namespace is the
/// manifest's `namespace:`, not the extension's name, so a dataset keeps
/// its name whichever extension in the namespace declares it.
pub fn extension_view(namespace: &str, name: &str) -> String {
    format!(
        "v_{}_{}",
        oxplow_domain::contribution::extension_namespace(namespace),
        name
    )
}

/// The view a `ref()` (or a relationship's target) names, read from a
/// dataset in `namespace`: `<namespace>/<name>` is that namespace's
/// dataset, a bare name its own namespace's, else core's.
fn ref_target(
    namespace: &str,
    target: &str,
    owners: &HashMap<String, String>,
    core: &HashMap<String, String>,
) -> Option<String> {
    let known = |v: String| owners.contains_key(&v).then_some(v);
    match target.split_once('/') {
        Some((ns, name)) => known(extension_view(ns, name)),
        None => known(extension_view(namespace, target)).or_else(|| core.get(target).cloned()),
    }
}

/// Compile every enabled extension's datasets in one pass (P4.9), after the
/// core datasets: returns each extension's errors, empty when all of its
/// datasets compiled. A dataset that fails — and every dataset reading it —
/// is left out and reported; the others are published. In `tx`, which
/// takes the write lock up front (`Database::transaction`): a pass that
/// read first and wrote after another connection's commit failed.
pub fn compile_extensions(
    tx: &rusqlite::Transaction<'_>,
    extensions: &[ExtensionDatasets],
) -> Result<BTreeMap<String, Vec<String>>, DomainError> {
    // The last pass's views go first: the set is recompiled whole.
    let previous: Vec<String> = {
        let mut st = tx
            .prepare("SELECT view FROM dataset WHERE kind = 'sql' AND owner <> ?1")
            .map_err(map_sql_err)?;
        let rows = st
            .query_map([CORE], |r| r.get::<_, String>(0))
            .map_err(map_sql_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_sql_err)?;
        rows
    };
    for view in &previous {
        tx.execute_batch(&format!("DROP VIEW IF EXISTS {}", quote(view)))
            .map_err(map_sql_err)?;
    }
    tx.execute(
        "DELETE FROM dataset WHERE kind = 'sql' AND owner <> ?1",
        [CORE],
    )
    .map_err(map_sql_err)?;
    let errors = pass(tx, extensions, &[], Pass::Publish)?.errors;
    // Every dataset is registered now (core's compiled at the open): a
    // materialized table no published dataset reads goes.
    drop_orphaned_tables(tx)?;
    Ok(errors)
}

/// Replace the complete extension SQL dataset set only when the pass has no
/// diagnostics. A failed candidate rolls back its own savepoint, including
/// contracts, test records and materialized-table cleanup. No outer commit is
/// made. A coordinator should propagate rejection to abort its other DB writes.
pub fn replace_extensions(
    tx: &rusqlite::Transaction<'_>,
    extensions: &[ExtensionDatasets],
) -> Result<(), crate::TxError<ExtensionDatasetErrors>> {
    tx.execute_batch("SAVEPOINT candidate_extension_datasets")
        .map_err(map_sql_err)?;
    let result = compile_extensions(tx, extensions);
    match result {
        Ok(mut errors) => {
            errors.retain(|_, messages| !messages.is_empty());
            if errors.is_empty() {
                tx.execute_batch("RELEASE candidate_extension_datasets")
                    .map_err(map_sql_err)?;
                Ok(())
            } else {
                tx.execute_batch(
                    "ROLLBACK TO candidate_extension_datasets; RELEASE candidate_extension_datasets",
                )
                .map_err(map_sql_err)?;
                Err(crate::TxError::Aborted(errors))
            }
        }
        Err(error) => {
            tx.execute_batch(
                "ROLLBACK TO candidate_extension_datasets; RELEASE candidate_extension_datasets",
            )
            .map_err(map_sql_err)?;
            Err(crate::TxError::Storage(error))
        }
    }
}

/// A declared entity a check stands in for before its collector ever
/// ran (P7.C6): an empty view with its declared columns, which a dataset's
/// `ref()` and a page can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityStub {
    /// The extension that declares it.
    pub owner: String,
    /// Its namespace, which names its table and view.
    pub namespace: String,
    pub name: String,
    /// `v_<namespace>_<entity>`.
    pub view: String,
    pub columns: Vec<(String, crate::collector_store::StoredType)>,
}

/// What a check pass found: each extension's errors, and the temp views
/// it compiled — the entity stand-ins and the datasets, in the order they
/// were created — for the check's queries to read (`SqlQuery::temp_views`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckedDatasets {
    pub errors: BTreeMap<String, Vec<String>>,
    pub views: Vec<TempView>,
}

/// Check the extensions' datasets without publishing anything — what
/// `oxplow extension check` runs, on a read-only database: the same
/// resolution, lineage and contract checks as [`compile_extensions`] (a
/// changed contract at a published version fails), against temp views.
/// An entity in `stubs` with no view yet gets an empty one first. Run it
/// inside a transaction that's rolled back (`Database::read`).
pub fn check_extensions(
    conn: &Connection,
    extensions: &[ExtensionDatasets],
    stubs: &[EntityStub],
) -> Result<CheckedDatasets, DomainError> {
    pass(conn, extensions, stubs, Pass::Check)
}

/// What a pass over the extensions' datasets does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// Create the views, record them and their contracts, run their tests.
    Publish,
    /// Create temp views to prove they compile; record nothing.
    Check,
}

/// One pass over the extensions' datasets (see [`compile_extensions`]).
fn pass(
    tx: &Connection,
    extensions: &[ExtensionDatasets],
    stubs: &[EntityStub],
    mode: Pass,
) -> Result<CheckedDatasets, DomainError> {
    let mut errors: BTreeMap<String, Vec<String>> = extensions
        .iter()
        .map(|e| (e.extension.clone(), Vec::new()))
        .collect();
    // Kept earlier versions take the columns they published, or aren't kept.
    let today = today();
    let mut ready = Vec::with_capacity(extensions.len());
    for e in extensions {
        let view_of = |name: &str| extension_view(&e.namespace, name);
        let mut sources = Vec::with_capacity(e.sources.len());
        for s in &e.sources {
            match fill_twin(tx, s, &view_of, &today)? {
                Kept::Yes(s) => sources.push(*s),
                Kept::No(why) => push(&mut errors, &e.extension, why),
            }
        }
        ready.push(ExtensionDatasets {
            extension: e.extension.clone(),
            namespace: e.namespace.clone(),
            sources,
            config: e.config.clone(),
            file_entities: e.file_entities.clone(),
            shares: e.shares.clone(),
        });
    }
    let extensions = &ready;
    // What a ref() can name: core datasets, extensions' entities, and the
    // datasets declared in this pass (never the last pass's, which this one
    // replaces).
    let registered: Vec<(String, String, String)> = {
        let mut st = tx
            .prepare("SELECT owner, name, view FROM dataset WHERE kind = 'entity' OR owner = ?1")
            .map_err(map_sql_err)?;
        let rows = st
            .query_map([CORE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(map_sql_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_sql_err)?;
        rows
    };
    // Every view a ref() can name, with its owner. A view is
    // `v_<namespace>_<name>`, so a ref computes it (`ref_target`).
    let mut owners: HashMap<String, String> = registered
        .iter()
        .map(|(o, _, v)| (v.clone(), o.clone()))
        .collect();
    let core: HashMap<String, String> = registered
        .iter()
        .filter(|(o, _, _)| o == CORE)
        .map(|(_, n, v)| (n.clone(), v.clone()))
        .collect();
    let existing: BTreeSet<String> = registered.into_iter().map(|(_, _, v)| v).collect();
    // What a check created, for its queries to recreate.
    let mut views: Vec<TempView> = Vec::new();
    for stub in stubs.iter().filter(|_| mode == Pass::Check) {
        if owners.contains_key(&stub.view) {
            continue; // it has synced: its view is real
        }
        // Here, a typed empty table under the view, as a synced entity has
        // (so a dataset's lineage and contract check as they will); for the
        // check's queries, which only read its columns, an empty SELECT.
        let table = format!(
            "ext__{}__{}",
            oxplow_domain::contribution::extension_namespace(&stub.namespace),
            oxplow_domain::contribution::extension_namespace(&stub.name)
        );
        let typed: Vec<String> = stub
            .columns
            .iter()
            .map(|(name, t)| format!("{} {}", quote(name), t.sql()))
            .collect();
        let names: Vec<String> = stub.columns.iter().map(|(name, _)| quote(name)).collect();
        tx.execute_batch(&format!(
            "CREATE TEMP TABLE {table} ({typed});
             CREATE TEMP VIEW {view} AS SELECT {names} FROM temp.{table};",
            table = quote(&table),
            typed = typed.join(", "),
            view = quote(&stub.view),
            names = names.join(", "),
        ))
        .map_err(map_sql_err)?;
        let empty: Vec<String> = stub
            .columns
            .iter()
            .map(|(name, t)| format!("CAST(NULL AS {}) AS {}", t.sql(), quote(name)))
            .collect();
        views.push(TempView {
            name: stub.view.clone(),
            sql: format!("SELECT {} WHERE 0", empty.join(", ")),
        });
        owners.insert(stub.view.clone(), stub.owner.clone());
    }
    let mut declared: BTreeMap<String, String> = BTreeMap::new();
    for e in extensions {
        for src in &e.sources {
            let view = extension_view(&e.namespace, &src.decl.name);
            if let Some(owner) = owners.get(&view) {
                push(
                    &mut errors,
                    &e.extension,
                    format!(
                        "{}: `{view}` already belongs to `{owner}`; rename the dataset",
                        src.file
                    ),
                );
                continue;
            }
            // Two extensions' one view was settled at load
            // (`extensions::descriptors::check_catalog`).
            declared.insert(view.clone(), e.extension.clone());
        }
        for src in &e.sources {
            owners
                .entry(extension_view(&e.namespace, &src.decl.name))
                .or_insert_with(|| e.extension.clone());
        }
    }
    let tables = stored_tables(tx)?;
    let mut resolved: Vec<(String, Resolved<'_>)> = Vec::new();
    for e in extensions {
        let own_prefix = format!(
            "ext__{}__",
            oxplow_domain::contribution::extension_namespace(&e.namespace)
        );
        let ref_view = |target: &str| ref_target(&e.namespace, target, &owners, &core);
        let source_ok = |table: &str| {
            if !table.starts_with(&own_prefix) {
                Err(format!(
                    "is not this extension's: an extension dataset reads only its own namespace's tables \
                     (`{own_prefix}*`); read oxplow's data through ref()"
                ))
            } else if !tables.contains(table) {
                Err("names no table (has its source synced?)".to_string())
            } else {
                Ok(())
            }
        };
        for src in &e.sources {
            let view = extension_view(&e.namespace, &src.decl.name);
            if declared.get(&view) != Some(&e.extension) || existing.contains(&view) {
                continue; // reported above
            }
            let problems = open_problems(&src.decl);
            if !problems.is_empty() {
                for p in problems {
                    push(&mut errors, &e.extension, format!("{}: {p}", src.file));
                }
                continue;
            }
            match resolve_one(src, view, &ref_view, &source_ok, e.config.as_ref()) {
                Ok(m) => resolved.push((e.extension.clone(), m)),
                Err(err) => push(&mut errors, &e.extension, err.to_string()),
            }
        }
    }
    // Open datasets: each contributor (`adds_to:`) becomes an input of the
    // dataset it adds to, unioned in when that publishes.
    let unions = wire_open_datasets(&mut resolved, extensions, &owners, &core, &mut errors);
    let fields_of: HashMap<String, Vec<String>> = resolved
        .iter()
        .map(|(_, m)| {
            (
                m.view.clone(),
                m.source
                    .decl
                    .fields
                    .iter()
                    .map(|f| f.name.clone())
                    .collect(),
            )
        })
        .collect();
    // Publish in dependency order; a dataset reading one that didn't compile
    // doesn't either.
    let now = ts_to_string(oxplow_domain::Timestamp::now());
    let in_pass: BTreeSet<String> = resolved.iter().map(|(_, m)| m.view.clone()).collect();
    let mut failed: BTreeSet<String> = declared
        .keys()
        .filter(|v| !in_pass.contains(*v))
        .cloned()
        .collect();
    let mut done: BTreeSet<String> = BTreeSet::new();
    let mut published: Vec<(String, &DatasetSource)> = Vec::new();
    // The file-derived views, each with its owner: the file entities, then
    // each dataset that reads one (what it unions from a contributor
    // aside: adding to another's open dataset is publishing).
    let mut file_derived: HashMap<String, String> = extensions
        .iter()
        .flat_map(|e| {
            e.file_entities
                .iter()
                .map(|v| (v.clone(), e.extension.clone()))
        })
        .collect();
    let shared: BTreeSet<&String> = extensions.iter().flat_map(|e| &e.shares).collect();
    let mut pending = resolved;
    while !pending.is_empty() {
        let mut progressed = false;
        let mut waiting = Vec::new();
        for (ext, mut m) in pending {
            // What it unions is optional: a contributor that failed is left out.
            let joins = unions.get(&m.view);
            let joined = |r: &String| joins.is_some_and(|j| j.contains(r));
            if let Some(bad) = m.refs.iter().find(|r| failed.contains(*r) && !joined(r)) {
                push(
                    &mut errors,
                    &ext,
                    format!("{}: reads `{bad}`, which didn't compile", m.source.file),
                );
                failed.insert(m.view.clone());
                progressed = true;
            } else if m.refs.iter().all(|r| {
                !in_pass.contains(r) || done.contains(r) || (joined(r) && failed.contains(r))
            }) {
                // Its inputs are settled: whether one is another's file rows.
                let problem = m.refs.iter().filter(|r| !joined(r)).find_map(|r| {
                    let owner = file_derived.get(r)?;
                    (owner != &ext && !shared.contains(r)).then(|| file_derived_refusal(r, owner))
                });
                if let Some(problem) = problem {
                    push(&mut errors, &ext, format!("{}: {problem}", m.source.file));
                    failed.insert(m.view.clone());
                    progressed = true;
                    continue;
                }
                if let Some(joins) = joins {
                    union_contributors(&mut m, joins, &done, &fields_of);
                }
                tx.execute_batch("SAVEPOINT extension_dataset")
                    .map_err(map_sql_err)?;
                match publish(tx, &m, &ext, &now, mode) {
                    Ok(()) => {
                        tx.execute_batch("RELEASE extension_dataset")
                            .map_err(map_sql_err)?;
                        if mode == Pass::Check {
                            views.push(TempView {
                                name: m.view.clone(),
                                sql: m.sql.clone(),
                            });
                        }
                        done.insert(m.view.clone());
                        let from_files = m
                            .refs
                            .iter()
                            .any(|r| !joined(r) && file_derived.contains_key(r));
                        if from_files {
                            file_derived.insert(m.view.clone(), ext.clone());
                        }
                        if mode == Pass::Publish {
                            tx.execute(
                                "UPDATE dataset SET file_origin = ?2, shared = ?3 WHERE view = ?1",
                                rusqlite::params![
                                    m.view,
                                    from_files.then_some(&ext),
                                    shared.contains(&m.view)
                                ],
                            )
                            .map_err(map_sql_err)?;
                        }
                        published.push((ext.clone(), m.source));
                    }
                    Err(err) => {
                        tx.execute_batch(
                            "ROLLBACK TO extension_dataset; RELEASE extension_dataset",
                        )
                        .map_err(map_sql_err)?;
                        push(&mut errors, &ext, err.to_string());
                        failed.insert(m.view.clone());
                    }
                }
                progressed = true;
            } else {
                waiting.push((ext, m));
            }
        }
        if !progressed {
            for (ext, m) in &waiting {
                push(
                    &mut errors,
                    ext,
                    format!(
                        "{}: datasets read each other in a cycle ({})",
                        m.source.file,
                        m.first_ref_at.clone().unwrap_or_default()
                    ),
                );
            }
            break;
        }
        pending = waiting;
    }
    // Relationships, once everything that published has: a target is
    // named the way a ref() names it. A bad one is the extension's error;
    // the dataset stays published.
    let namespace_of: HashMap<&str, &str> = extensions
        .iter()
        .map(|e| (e.extension.as_str(), e.namespace.as_str()))
        .collect();
    for (ext, src) in &published {
        let ns = namespace_of.get(ext.as_str()).copied().unwrap_or_default();
        let target = |name: &str| ref_target(ns, name, &owners, &core);
        let (json, problems) = relationships_json(tx, &src.decl, &target);
        for p in problems {
            push(&mut errors, ext, format!("{}: {p}", src.file));
        }
        if let (Some(json), Pass::Publish) = (json, mode) {
            record_relationships(tx, &extension_view(ns, &src.decl.name), &json)?;
        }
    }
    // Declared tests, on what published: a failure is the extension's
    // health, and the view stays. (A check proves the SQL; running the
    // tests is `extension test`'s.)
    for e in extensions.iter().filter(|_| mode == Pass::Publish) {
        let mine: Vec<DatasetSource> = published
            .iter()
            .filter(|(ext, _)| ext == &e.extension)
            .map(|(_, src)| (*src).clone())
            .collect();
        if mine.is_empty() {
            continue;
        }
        let view_of = |name: &str| {
            ref_target(&e.namespace, name, &owners, &core)
                .unwrap_or_else(|| extension_view(&e.namespace, name))
        };
        let file_of: HashMap<String, String> = mine
            .iter()
            .map(|src| {
                (
                    extension_view(&e.namespace, &src.decl.name),
                    src.file.clone(),
                )
            })
            .collect();
        for r in run_tests(tx, &mine, &view_of)? {
            let file = file_of.get(&r.view).cloned().unwrap_or_default();
            let detail = r.detail.unwrap_or_default();
            let problem = match r.state {
                "failed" => format!("{file}: test {} failed: {detail}", r.test),
                "error" => format!("{file}: test {} didn't run: {detail}", r.test),
                _ => continue,
            };
            push(&mut errors, &e.extension, problem);
        }
    }
    Ok(CheckedDatasets { errors, views })
}

/// Connect each contributor (`adds_to:`) to the open dataset it names: the
/// open dataset reads it (so it publishes after it, and its lineage names
/// it), and the returned map lists each open view's contributors.
///
/// What is the contributor's own error (its extension's, never the
/// owner's), and joins nothing: a field the open dataset doesn't have, a
/// target that isn't open, a target its namespace doesn't declare, and a
/// contributor that reads the open dataset (a cycle). A target in a
/// namespace no extension in the pass has (its owner is off), or an open
/// dataset that didn't resolve, joins nothing silently.
fn wire_open_datasets(
    resolved: &mut [(String, Resolved<'_>)],
    extensions: &[ExtensionDatasets],
    owners: &HashMap<String, String>,
    core: &HashMap<String, String>,
    errors: &mut BTreeMap<String, Vec<String>>,
) -> HashMap<String, Vec<String>> {
    // Every open dataset declared in the pass, resolved or not, and what
    // each namespace declares: a contributor's error depends on the
    // declaration, not on whether the owner compiled.
    let mut open: HashMap<String, Vec<String>> = HashMap::new();
    let mut declared: BTreeSet<String> = BTreeSet::new();
    let namespaces: BTreeSet<String> = extensions
        .iter()
        .map(|e| oxplow_domain::contribution::extension_namespace(&e.namespace))
        .collect();
    let mut namespace_of: HashMap<&str, &str> = HashMap::new();
    for e in extensions {
        namespace_of.insert(&e.extension, &e.namespace);
        for src in &e.sources {
            let view = extension_view(&e.namespace, &src.decl.name);
            declared.insert(view.clone());
            if src.decl.open {
                open.insert(
                    view,
                    src.decl.fields.iter().map(|f| f.name.clone()).collect(),
                );
            }
        }
    }
    // Who reads whom, to refuse a contributor that reads the list it adds to.
    let mut reads: HashMap<String, BTreeSet<String>> = resolved
        .iter()
        .map(|(_, m)| (m.view.clone(), m.refs.clone()))
        .collect();
    let reaches = |reads: &HashMap<String, BTreeSet<String>>, from: &str, to: &str| {
        let mut stack = vec![from.to_string()];
        let mut seen = BTreeSet::new();
        while let Some(v) = stack.pop() {
            if v == to {
                return true;
            }
            if seen.insert(v.clone()) {
                stack.extend(reads.get(&v).into_iter().flatten().cloned());
            }
        }
        false
    };
    let mut unions: HashMap<String, Vec<String>> = HashMap::new();
    for (ext, m) in resolved.iter() {
        let Some(target) = m.source.decl.adds_to.as_deref().map(str::trim) else {
            continue;
        };
        let file = &m.source.file;
        let ns = namespace_of.get(ext.as_str()).copied().unwrap_or_default();
        let view = ref_target(ns, target, owners, core).or_else(|| {
            // An open dataset that didn't resolve isn't in `owners`.
            let (target_ns, name) = target.split_once('/').unwrap_or((ns, target));
            let view = extension_view(target_ns, name);
            declared.contains(&view).then_some(view)
        });
        let Some(view) = view else {
            let target_ns = target.split_once('/').map_or(ns, |(n, _)| n);
            if namespaces.contains(&oxplow_domain::contribution::extension_namespace(target_ns)) {
                push(
                    errors,
                    ext,
                    format!("{file}: adds to `{target}`, which names no dataset"),
                );
            }
            continue; // its owner isn't on: nothing to add to
        };
        let Some(wanted) = open.get(&view) else {
            push(
                errors,
                ext,
                format!(
                    "{file}: adds to `{view}`, which isn't open (its owner declares `open: true` to take rows)"
                ),
            );
            continue;
        };
        let extra: Vec<&str> = m
            .source
            .decl
            .fields
            .iter()
            .map(|f| f.name.as_str())
            .filter(|n| !wanted.iter().any(|w| w == n))
            .collect();
        if !extra.is_empty() {
            push(
                errors,
                ext,
                format!(
                    "{file}: adds to `{view}`, but `{view}` has no field {} (its fields are {})",
                    extra
                        .iter()
                        .map(|n| format!("`{n}`"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    wanted.join(", ")
                ),
            );
            continue;
        }
        if reaches(&reads, &m.view, &view) {
            push(
                errors,
                ext,
                format!("{file}: adds to `{view}` and reads it too, so it would read its own rows"),
            );
            continue;
        }
        if !resolved_has(&reads, &view) {
            continue; // the open dataset didn't resolve: its owner says why
        }
        reads
            .entry(view.clone())
            .or_default()
            .insert(m.view.clone());
        unions.entry(view).or_default().push(m.view.clone());
    }
    for (_, m) in resolved.iter_mut() {
        if let Some(joins) = unions.get_mut(&m.view) {
            joins.sort();
            m.refs.extend(joins.iter().cloned());
        }
    }
    unions
}

fn resolved_has(reads: &HashMap<String, BTreeSet<String>>, view: &str) -> bool {
    reads.contains_key(view)
}

/// What an open dataset's declaration may not say: rows it doesn't own
/// would be checked against it. A key, tests and an incremental watermark
/// hold for its own rows only; typed fields can't hold for a union (a
/// compound SELECT types each column from whoever adds to it).
fn open_problems(decl: &DatasetDecl) -> Vec<String> {
    let mut out = Vec::new();
    if !decl.open {
        return out;
    }
    if !decl.key.is_empty() {
        out.push("an open dataset takes no `key:` (other extensions' rows are in it)".into());
    }
    if !decl.tests.is_empty() {
        out.push("an open dataset takes no `tests:` (other extensions' rows are in it)".into());
    }
    if decl
        .materialize
        .as_ref()
        .and_then(Materialize::incremental)
        .is_some()
    {
        out.push("an open dataset can't be `materialize: { incremental }`".into());
    }
    if decl.adds_to.is_some() {
        out.push("an open dataset adds to no other one".into());
    }
    let typed: Vec<&str> = decl
        .fields
        .iter()
        .filter(|f| !f.sql_type.trim().is_empty())
        .map(|f| f.name.as_str())
        .collect();
    if !typed.is_empty() {
        out.push(format!(
            "an open dataset's fields are untyped (`type: \"\"`): the union's column types depend on who adds to it ({})",
            typed.join(", ")
        ));
    }
    out
}

/// Make an open dataset's SQL its own rows `UNION ALL` each contributor's
/// that published (`done`), each column by name (a field a contributor
/// lacks is NULL); a contributor that failed leaves its lineage. Plain
/// columns, so a `WHERE` on the union reaches each arm's indexes.
fn union_contributors(
    m: &mut Resolved<'_>,
    joins: &[String],
    done: &BTreeSet<String>,
    fields_of: &HashMap<String, Vec<String>>,
) {
    let fields: Vec<&str> = m
        .source
        .decl
        .fields
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    let own = fields
        .iter()
        .map(|f| quote(f))
        .collect::<Vec<_>>()
        .join(", ");
    // The newline ends a `--` comment the owner's SQL may end with.
    let mut sql = format!("SELECT {own} FROM ({}\n)", m.sql);
    for view in joins {
        if !done.contains(view) {
            m.refs.remove(view);
            continue;
        }
        let have = fields_of.get(view);
        let cols = fields
            .iter()
            .map(|f| {
                if have.is_some_and(|h| h.iter().any(|x| x == f)) {
                    quote(f)
                } else {
                    format!("NULL AS {}", quote(f))
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        sql.push_str(&format!(" UNION ALL SELECT {cols} FROM {}", quote(view)));
    }
    m.sql = sql;
}

fn push(errors: &mut BTreeMap<String, Vec<String>>, extension: &str, message: String) {
    errors
        .entry(extension.to_string())
        .or_default()
        .push(message);
}

#[cfg(test)]
mod tests {
    /// `config('/pointer')` becomes the literal of the owner's value: a
    /// number as it is, a string quoted, a boolean 1/0, an object or array
    /// its JSON text quoted (read it with `json_each`); a missing key and a
    /// call with no configuration are errors that name it.
    #[test]
    fn config_reads_become_the_owners_literals() {
        let config = serde_json::json!({
            "a": { "n": 3, "x": 0.5, "s": "it's", "on": true, "off": false },
            "list": [{ "k": "it's" }]
        });
        let sub = |sql: &str, config: Option<&serde_json::Value>| substitute_config(sql, config);
        assert_eq!(
            sub(
                "SELECT config('/a/n'), config('/a/x'), config('/a/s'), config('/a/on'), config('/a/off')",
                Some(&config)
            )
            .unwrap(),
            "SELECT 3, 0.5, 'it''s', 1, 0"
        );
        // A call in a string or comment is not a call.
        assert_eq!(
            sub("SELECT 'config(''/a/n'')' -- config('/a/n')", Some(&config)).unwrap(),
            "SELECT 'config(''/a/n'')' -- config('/a/n')"
        );
        let err = |sql: &str, config: Option<&serde_json::Value>| {
            sub(sql, config).unwrap_err().to_string()
        };
        assert!(err("SELECT config('/nope')", Some(&config)).contains("names no key"));
        assert_eq!(
            sub("SELECT config('/list')", Some(&config)).unwrap(),
            r#"SELECT '[{"k":"it''s"}]'"#
        );
        assert!(err("SELECT config('/a/n')", None).contains("doesn't declare"));
        assert!(err("SELECT config(1)", Some(&config)).contains("quoted JSON pointer"));
        assert!(err("SELECT config('a/n')", Some(&config)).contains("quoted JSON pointer"));
    }

    use super::*;

    /// The op error datasets read the event log, which every agent event
    /// writes: stored and recomputed on change, so the Alerts page and its
    /// badge hear only an op error, not each agent event.
    #[test]
    fn the_op_error_datasets_are_stored_and_recomputed_on_change() {
        let sources = core_sources().unwrap();
        for name in ["op_error", "op_error_output"] {
            let decl = &sources
                .iter()
                .find(|s| s.decl.name == name)
                .unwrap_or_else(|| panic!("{name} is a core dataset"))
                .decl;
            assert!(
                matches!(
                    decl.materialize,
                    Some(Materialize::Named(MaterializePolicy::OnChange))
                ),
                "{name}: {:?}",
                decl.materialize
            );
        }
    }

    fn fresh() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::database::migrate_and_compile(&mut conn).unwrap();
        conn
    }

    fn source(name: &str, sql: &str, columns: &[&str]) -> DatasetSource {
        DatasetSource {
            decl: DatasetDecl {
                name: name.into(),
                version: 1,
                description: format!("{name}."),
                field_groups: Vec::new(),
                fields: columns
                    .iter()
                    .map(|c| {
                        let (n, t) = c.split_once(' ').unwrap_or((c, ""));
                        DatasetField {
                            name: n.into(),
                            sql_type: t.into(),
                            doc: format!("{n}."),
                            ai_context: None,
                        }
                    })
                    .collect(),
                relationships: vec![],
                key: vec![],
                tests: vec![],
                deprecated: vec![],
                materialize: None,
                ai_context: None,
                open: false,
                adds_to: None,
            },
            file: format!("datasets/{name}.sql"),
            sql: sql.into(),
            twin: None,
        }
    }

    fn view(name: &str) -> String {
        format!("v_t_{name}")
    }

    /// P4.2: a core dataset compiles to its view with its documented
    /// columns, and the registry records it and its input.
    #[test]
    fn the_core_datasets_compile_and_are_recorded() {
        let conn = fresh();
        let names: Vec<String> = view_columns(&conn, "v_stream")
            .unwrap()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(
            names,
            [
                "id",
                "kind",
                "title",
                "branch",
                "worktree_path",
                "created_at",
                "updated_at",
                "archived_at",
                "uri",
                "prompt",
                "head_sha"
            ]
        );
        let (owner, version): (String, i64) = conn
            .query_row(
                "SELECT owner, version FROM dataset WHERE view = 'v_stream'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((owner.as_str(), version), ("core", 6));
        let mut inputs: Vec<(String, String)> = conn
            .prepare("SELECT input, kind FROM dataset_input WHERE view = 'v_stream'")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        inputs.sort();
        assert_eq!(
            inputs,
            [
                ("stream_head".to_string(), "source".to_string()),
                ("streams".to_string(), "source".to_string())
            ]
        );
    }

    /// Guidance for an agent is not a promise: editing a column's
    /// `ai_context` at a published version is no contract change, and the
    /// edit reaches `v_field`.
    #[test]
    fn a_columns_ai_context_is_published_and_editing_it_needs_no_bump() {
        let mut conn = fresh();
        let ctx = |text: &str| {
            Some(AiContext {
                instructions: Some(text.into()),
                ..AiContext::default()
            })
        };
        let mut m = source("a", "SELECT id FROM source('streams')", &["id INTEGER"]);
        m.decl.ai_context = ctx("about the dataset");
        m.decl.fields[0].ai_context = ctx("about the column");
        compile(&mut conn, "t", std::slice::from_ref(&m), &view).unwrap();
        let read = |conn: &Connection| -> (Option<String>, Option<String>) {
            let dataset = conn
                .query_row(
                    "SELECT ai_context FROM v_dataset WHERE view = 'v_t_a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let column = conn
                .query_row(
                    "SELECT ai_context FROM v_field WHERE view = 'v_t_a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            (dataset, column)
        };
        let (dataset, column) = read(&conn);
        assert!(dataset.unwrap().contains("about the dataset"));
        assert!(column.unwrap().contains("about the column"));
        // The contract recorded holds no guidance.
        let recorded: String = conn
            .query_row(
                "SELECT columns_json FROM dataset_contract WHERE view = 'v_t_a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!recorded.contains("ai_context"), "{recorded}");
        // Reworded at the same version: accepted, and published anew.
        m.decl.fields[0].ai_context = ctx("reworded");
        compile(&mut conn, "t", std::slice::from_ref(&m), &view).unwrap();
        assert!(read(&conn).1.unwrap().contains("reworded"));
        // A dataset without any reads NULL.
        let mut bare = source("b", "SELECT id FROM source('streams')", &["id INTEGER"]);
        bare.decl.ai_context = None;
        compile(&mut conn, "t", &[m, bare], &view).unwrap();
        let none: Option<String> = conn
            .query_row(
                "SELECT ai_context FROM v_field WHERE view = 'v_t_b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(none, None);
    }

    #[test]
    fn refs_are_resolved_in_order_and_recorded() {
        let mut conn = fresh();
        let datasets = [
            source("b", "SELECT id FROM ref('a') WHERE id > 0", &["id INTEGER"]),
            source("a", "SELECT id FROM source('streams')", &["id INTEGER"]),
        ];
        compile(&mut conn, "t", &datasets, &view).unwrap();
        let inputs: Vec<(String, String)> = conn
            .prepare("SELECT input, kind FROM dataset_input WHERE view = 'v_t_b'")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(inputs, vec![("v_t_a".to_string(), "ref".to_string())]);
        // A count over a dataset reads it too (SQLite reports only the base
        // table for that).
        compile(
            &mut conn,
            "t",
            &[
                source("a", "SELECT id FROM source('streams')", &["id INTEGER"]),
                source("c", "SELECT count(*) AS n FROM ref('a')", &["n"]),
            ],
            &view,
        )
        .unwrap();
    }

    #[test]
    fn an_unknown_ref_or_source_and_a_cycle_fail_at_their_line() {
        let mut conn = fresh();
        let err = compile(
            &mut conn,
            "t",
            &[source("a", "SELECT id\nFROM ref('nope')", &["id"])],
            &view,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("datasets/a.sql:2:6: ref('nope') names no dataset"),
            "{err}"
        );
        let err = compile(
            &mut conn,
            "t",
            &[source("a", "SELECT id FROM source('no_table')", &["id"])],
            &view,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("datasets/a.sql:1:16: source('no_table') names no table"),
            "{err}"
        );
        let err = compile(
            &mut conn,
            "t",
            &[
                source("a", "SELECT id FROM ref('b')", &["id"]),
                source("b", "SELECT id FROM\n  ref('a')", &["id"]),
            ],
            &view,
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("cycle"), "{msg}");
        assert!(msg.contains("datasets/b.sql:2:3"), "{msg}");
    }

    #[test]
    fn a_read_the_dataset_didnt_declare_fails() {
        let mut conn = fresh();
        let err = compile(
            &mut conn,
            "t",
            &[source(
                "a",
                "SELECT s.id FROM source('streams') s JOIN threads t ON t.stream_id = s.id",
                &["id INTEGER"],
            )],
            &view,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("datasets/a.sql: reads threads without ref()/source()"),
            "{err}"
        );
    }

    /// A dataset over a dataset that itself reads datasets passes lineage:
    /// the inner views' reads are theirs, not the dataset's.
    #[test]
    fn a_dataset_over_nested_views_passes_lineage() {
        let mut conn = fresh();
        let datasets = [
            source("a", "SELECT id FROM source('streams')", &["id INTEGER"]),
            source("b", "SELECT id FROM ref('a')", &["id INTEGER"]),
            source("c", "SELECT id FROM ref('b') WHERE id > 0", &["id INTEGER"]),
            source(
                "d",
                "SELECT x.id FROM ref('c') x JOIN ref('b') y ON y.id = x.id",
                &["id INTEGER"],
            ),
            source("e", "SELECT count(*) AS n FROM ref('d')", &["n"]),
        ];
        compile(&mut conn, "t", &datasets, &view).unwrap();
    }

    /// A top-level UNION / UNION ALL over `ref()`s and `source()`s passes
    /// lineage, and records every input.
    #[test]
    fn a_top_level_union_over_refs_passes_lineage() {
        let mut conn = fresh();
        let datasets = [
            source("a", "SELECT id FROM source('streams')", &["id INTEGER"]),
            source("b", "SELECT id FROM ref('a')", &["id INTEGER"]),
            source(
                "u",
                "SELECT id FROM ref('a') UNION ALL SELECT id FROM ref('b') UNION SELECT id FROM source('streams')",
                &["id INTEGER"],
            ),
            source(
                "w",
                "SELECT id FROM ref('u') UNION SELECT id FROM ref('b')",
                &["id INTEGER"],
            ),
        ];
        compile(&mut conn, "t", &datasets, &view).unwrap();
    }

    /// A raw table read stays refused beside nested views and in a UNION arm.
    #[test]
    fn a_raw_read_is_refused_beside_nested_views_and_unions() {
        for sql in [
            "SELECT id FROM ref('b') UNION ALL SELECT id FROM threads",
            "SELECT id FROM threads UNION ALL SELECT id FROM ref('b')",
            "SELECT b.id FROM ref('b') b JOIN threads t ON t.id = b.id",
        ] {
            let mut conn = fresh();
            let datasets = [
                source("a", "SELECT id FROM source('streams')", &["id INTEGER"]),
                source("b", "SELECT id FROM ref('a')", &["id INTEGER"]),
                source("c", sql, &["id INTEGER"]),
            ];
            let err = compile(&mut conn, "t", &datasets, &view).unwrap_err();
            assert!(
                err.to_string()
                    .contains("datasets/c.sql: reads threads without ref()/source()"),
                "{sql}: {err}"
            );
        }
    }

    /// A check of an extension already published compiles its datasets to
    /// temp views that shadow the published ones, and the authorizer reports
    /// their reads as `temp.<view>`: a dataset over datasets that read
    /// datasets — a top-level UNION among them — passes lineage there as it
    /// does published, and a raw table read still fails.
    #[test]
    fn nested_and_union_datasets_pass_lineage_in_a_check_too() {
        let published_good = |good: &[DatasetSource]| {
            let mut conn = fresh();
            assert_eq!(
                publish(&mut conn, &[ext("t", good.to_vec())]).unwrap()["t"].len(),
                0
            );
            conn
        };
        let good = [
            source("a", "SELECT CAST(id AS INTEGER) AS id FROM ref('thread')", &["id INT"]),
            source("b", "SELECT CAST(id AS INTEGER) AS id FROM ref('a')", &["id INT"]),
            source("c", "SELECT CAST(id AS INTEGER) AS id FROM ref('b') WHERE id > 0", &["id INT"]),
            source(
                "u",
                "SELECT CAST(id AS INTEGER) AS id FROM ref('c') UNION ALL SELECT CAST(id AS INTEGER) FROM ref('b') UNION SELECT CAST(id AS INTEGER) FROM ref('thread')",
                &["id NUM"],
            ),
            source(
                "n",
                "SELECT CAST(count(*) AS INTEGER) AS id FROM ref('u')",
                &["id INT"],
            ),
        ];
        let conn = published_good(&good);
        let checked = check_extensions(&conn, &[ext("t", good.to_vec())], &[]).unwrap();
        assert_eq!(checked.errors["t"], Vec::<String>::new());
        let mut bad = good.to_vec();
        bad.push(source(
            "raw",
            "SELECT CAST(id AS INTEGER) AS id FROM ref('c') UNION ALL SELECT CAST(id AS INTEGER) FROM threads",
            &["id INT"],
        ));
        let conn = published_good(&good);
        let checked = check_extensions(&conn, &[ext("t", bad)], &[]).unwrap();
        let errors = checked.errors["t"].join("\n");
        assert!(
            errors.contains("datasets/raw.sql: reads threads without ref()/source()"),
            "{errors}"
        );
        assert_eq!(checked.errors["t"].len(), 1, "{errors}");
    }

    /// A check stands in for a model's views before the model has been
    /// published (or after a failed activation rolled it back): datasets
    /// over them resolve, nested ones included, and the one real failure is
    /// the only error.
    #[test]
    fn a_check_stands_in_for_a_models_views() {
        use crate::collector_store::StoredType;
        let conn = fresh();
        let stub = |view: &str| EntityStub {
            owner: "t".into(),
            namespace: "t".into(),
            name: view.into(),
            view: view.into(),
            columns: vec![
                ("uri".into(), StoredType::Text),
                ("title".into(), StoredType::Text),
            ],
        };
        let stubs = [stub("v_t_book"), stub("v_t_book_field")];
        let checked = check_extensions(
            &conn,
            &[ext(
                "t",
                vec![
                    source("a", "SELECT CAST(uri AS TEXT) AS uri FROM ref('book')", &["uri TEXT"]),
                    source("b", "SELECT CAST(uri AS TEXT) AS uri FROM ref('book_field') UNION ALL SELECT uri FROM ref('a')", &["uri TEXT"]),
                    source("bad", "SELECT CAST(id AS INTEGER) AS id FROM threads", &["id INT"]),
                    source("c", "SELECT CAST(uri AS TEXT) AS uri FROM ref('b')", &["uri TEXT"]),
                ],
            )],
            &stubs,
        )
        .unwrap();
        let t = &checked.errors["t"];
        assert!(t[0].contains("datasets/bad.sql: reads threads"), "{t:?}");
        assert_eq!(t.len(), 1, "{t:?}");
    }

    /// Rows from repo files stay their extension's: another extension's
    /// dataset can't ref an entity a file-reading collector wrote, or a
    /// dataset over one, unless the owner shares it. What the owner shares
    /// covers what it reads: the entity under it stays unshared.
    #[test]
    fn a_file_derived_dataset_is_refused_to_another_extension_unless_shared() {
        use crate::collector_store::StoredType;
        let conn = fresh();
        let stubs = [EntityStub {
            owner: "y".into(),
            namespace: "y".into(),
            name: "hits".into(),
            view: "v_y_hits".into(),
            columns: vec![("name".into(), StoredType::Text)],
        }];
        let text = &["name TEXT"];
        let mut y = ext(
            "y",
            vec![
                source(
                    "names",
                    "SELECT CAST(name AS TEXT) AS name FROM ref('hits')",
                    text,
                ),
                source("plain", "SELECT CAST('a' AS TEXT) AS name", text),
                source("pub", "SELECT name FROM ref('names')", text),
            ],
        );
        y.file_entities = ["v_y_hits".to_string()].into();
        y.shares = ["v_y_pub".to_string()].into();
        let x = ext(
            "x",
            vec![
                source("borrow", "SELECT name FROM ref('y/names')", text),
                source("entity", "SELECT name FROM ref('y/hits')", text),
                source("ok", "SELECT name FROM ref('y/plain')", text),
                source("via", "SELECT name FROM ref('y/pub')", text),
                source("onward", "SELECT name FROM ref('borrow')", text),
            ],
        );
        let tx = conn.unchecked_transaction().unwrap();
        let errors = check_extensions(&tx, &[y, x], &stubs).unwrap().errors;
        tx.rollback().unwrap();
        assert!(errors["y"].is_empty(), "its own: {:?}", errors["y"]);
        let x_errs = errors["x"].join("\n");
        assert!(
            x_errs.contains("borrow.sql: `v_y_names` holds rows from repo files")
                && x_errs.contains("`y`'s `files.read`"),
            "{x_errs}"
        );
        assert!(x_errs.contains("entity.sql: `v_y_hits`"), "{x_errs}");
        assert!(
            !x_errs.contains("ok.sql") && !x_errs.contains("via.sql"),
            "{x_errs}"
        );
        assert_eq!(errors["x"].len(), 3, "{x_errs}");
    }

    /// One dataset's failure is its own: the others publish, and the first
    /// error names the dataset that failed, not one reading it.
    #[test]
    fn one_failing_dataset_leaves_the_others_published_and_is_named_first() {
        let mut conn = fresh();
        let errors = publish(
            &mut conn,
            &[ext(
                "t",
                vec![
                    source(
                        "ok1",
                        "SELECT CAST(id AS INTEGER) AS id FROM ref('thread')",
                        &["id INT"],
                    ),
                    source(
                        "bad",
                        "SELECT CAST(id AS INTEGER) AS id FROM threads",
                        &["id INT"],
                    ),
                    source("after", "SELECT id FROM ref('bad')", &["id INT"]),
                    source("ok2", "SELECT id FROM ref('ok1')", &["id INT"]),
                ],
            )],
        )
        .unwrap();
        let t = &errors["t"];
        assert!(t[0].contains("datasets/bad.sql: reads threads"), "{t:?}");
        assert!(
            t[1].contains("reads `v_t_bad`, which didn't compile"),
            "{t:?}"
        );
        assert_eq!(t.len(), 2, "{t:?}");
        let names: Vec<String> = published(&conn).into_iter().map(|p| p.0).collect();
        assert_eq!(names, vec!["v_t_ok1", "v_t_ok2"]);
    }

    #[test]
    fn a_contract_changed_at_the_same_version_fails_naming_the_column() {
        let mut conn = fresh();
        let one = |sql: &str, cols: &[&str]| source("a", sql, cols);
        compile(
            &mut conn,
            "t",
            &[one("SELECT id FROM source('streams')", &["id INTEGER"])],
            &view,
        )
        .unwrap();
        // The declared columns must match the view…
        let err = compile(
            &mut conn,
            "t",
            &[one(
                "SELECT id, title FROM source('streams')",
                &["id INTEGER"],
            )],
            &view,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("differ from its declared contract"),
            "{err}"
        );
        // …and a new column at the same version is a changed contract.
        let wider = one(
            "SELECT id, title FROM source('streams')",
            &["id INTEGER", "title TEXT"],
        );
        let err = compile(&mut conn, "t", std::slice::from_ref(&wider), &view).unwrap_err();
        assert!(
            err.to_string()
                .contains("a v1's contract changed (column `title` added); bump its version"),
            "{err}"
        );
        // The failed compile changed nothing: the old view is still there.
        assert_eq!(view_columns(&conn, "v_t_a").unwrap().len(), 1);
        let mut bumped = wider;
        bumped.decl.version = 2;
        compile(&mut conn, "t", &[bumped], &view).unwrap();
    }

    /// A reworded column doc at the same version is a changed contract
    /// (P7 did that to `ai_result`, `claim` and `decision`, and
    /// only a database that had recorded the version noticed).
    #[test]
    fn a_contract_changed_at_a_pinned_version_drifts() {
        let decl: DatasetDecl = serde_yaml::from_str(
            "name: a\nversion: 1\ndescription: d\nfields:\n  - { name: id, type: INTEGER, doc: \"Row id.\" }\n",
        )
        .unwrap();
        let golden = pin_contracts(&serde_json::json!({}), std::slice::from_ref(&decl));
        assert_eq!(
            contract_drift(&golden, std::slice::from_ref(&decl)),
            Vec::<String>::new()
        );
        let mut reworded = decl.clone();
        reworded.fields[0].doc = "The row's id.".into();
        assert_eq!(
            contract_drift(&golden, std::slice::from_ref(&reworded)),
            vec![
                "a v1's contract changed (column `id`'s doc changed); bump its `version` in datasets.yaml"
                    .to_string()
            ]
        );
        let mut bumped = reworded;
        bumped.version = 2;
        assert_eq!(
            contract_drift(&golden, std::slice::from_ref(&bumped)),
            vec!["a v2 isn't pinned yet; bless the golden with OXPLOW_BLESS=1".to_string()]
        );
        let pinned = pin_contracts(&golden, std::slice::from_ref(&bumped));
        assert_eq!(
            contract_drift(&pinned, std::slice::from_ref(&bumped)),
            Vec::<String>::new()
        );
        assert!(
            pinned["a"]["1"]["columns"].is_array(),
            "the earlier version stays pinned"
        );
        // Blessing never rewrites a published version: the reworded v1
        // stays as it was pinned, and still drifts.
        let mut reworded_again = decl.clone();
        reworded_again.fields[0].doc = "The row's id.".into();
        let reblessed = pin_contracts(&golden, std::slice::from_ref(&reworded_again));
        assert_eq!(reblessed["a"]["1"], golden["a"]["1"]);
        assert_eq!(
            contract_drift(&reblessed, std::slice::from_ref(&reworded_again)).len(),
            1
        );
    }

    /// Every core dataset's contract is pinned at its version in
    /// `fixtures/dataset_contracts.json`, so a change without a bump is red
    /// here and not only against a database that recorded the version.
    /// `OXPLOW_BLESS=1` pins a new version (earlier ones stay).
    /// P8.B1: the key is part of the contract — declaring one at a pinned
    /// version drifts, and a recorded version refuses a changed key.
    #[test]
    fn a_key_is_part_of_the_contract() {
        let decl: DatasetDecl = serde_yaml::from_str(
            "name: a\nversion: 1\ndescription: d\nfields:\n  - { name: id, type: INTEGER, doc: \"Row id.\" }\n",
        )
        .unwrap();
        assert!(decl.key.is_empty());
        let golden = pin_contracts(&serde_json::json!({}), std::slice::from_ref(&decl));
        assert_eq!(golden["a"]["1"]["key"], serde_json::json!([]));
        let mut keyed = decl.clone();
        keyed.key = vec!["id".into()];
        assert_eq!(
            contract_drift(&golden, std::slice::from_ref(&keyed)),
            vec![
                "a v1's contract changed (its key became [id]); bump its `version` in datasets.yaml"
                    .to_string()
            ]
        );

        let mut conn = fresh();
        let m = source("k", "SELECT id FROM source('streams')", &["id INTEGER"]);
        compile(&mut conn, "t", std::slice::from_ref(&m), &view).unwrap();
        let mut rekeyed = m.clone();
        rekeyed.decl.key = vec!["id".into()];
        let err = compile(&mut conn, "t", &[rekeyed], &view).unwrap_err();
        assert!(
            err.to_string()
                .contains("(its key became [id]); bump its version"),
            "{err}"
        );
    }

    const SHARED_FIELDS: &str = "
field_groups:
  common: [{ name: id, type: INTEGER, doc: Row id. }]
datasets:
- name: a
  version: 1
  description: A.
  groups: [common]
  fields: [{ name: title, type: TEXT, doc: Row title. }]
- name: b
  version: 1
  description: B.
  groups: [common]
";

    fn grouped_sources(yaml: &str) -> Result<Vec<DatasetSource>, DomainError> {
        sources_from(
            yaml,
            "datasets",
            |file| match file {
                "a.sql" => Some("SELECT id, title FROM source('streams')".into()),
                "b.sql" => Some("SELECT id FROM source('streams')".into()),
                _ => None,
            },
            || vec!["a".into(), "b".into()],
        )
    }

    #[test]
    fn a_dataset_publishes_its_group_fields_before_its_own() {
        let mut conn = fresh();
        let sources = grouped_sources(SHARED_FIELDS).unwrap();
        compile(&mut conn, "t", &sources, &view).unwrap();
        assert_eq!(
            view_columns(&conn, "v_t_a").unwrap(),
            vec![
                ("id".into(), "INTEGER".into()),
                ("title".into(), "TEXT".into())
            ],
        );
        assert_eq!(
            view_columns(&conn, "v_t_b").unwrap(),
            vec![("id".into(), "INTEGER".into())],
        );
    }

    #[test]
    fn editing_a_field_group_drifts_every_contract_that_uses_it() {
        let decls = |yaml| {
            grouped_sources(yaml)
                .unwrap()
                .into_iter()
                .map(|source| source.decl)
                .collect::<Vec<_>>()
        };
        let golden = pin_contracts(&serde_json::json!({}), &decls(SHARED_FIELDS));
        let changed = SHARED_FIELDS.replace("Row id.", "The stream id.");
        let drift = contract_drift(&golden, &decls(&changed));
        assert_eq!(drift.len(), 2, "{drift:?}");
        for (name, message) in ["a", "b"].into_iter().zip(drift) {
            assert!(message.starts_with(&format!("{name} v1")), "{message}");
            assert!(message.contains("common"), "{message}");
        }
    }

    #[test]
    fn a_dataset_cannot_use_an_unknown_field_group() {
        let unknown = SHARED_FIELDS.replacen("groups: [common]", "groups: [missing]", 1);
        let error = grouped_sources(&unknown).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("`a` uses unknown field group `missing`"),
            "{error}"
        );
    }

    #[test]
    fn a_dataset_cannot_redeclare_a_field_from_a_group() {
        let duplicate = SHARED_FIELDS.replace(
            "fields: [{ name: title, type: TEXT, doc: Row title. }]",
            "fields: [{ name: id, type: INTEGER, doc: Row id. }]",
        );
        let message = grouped_sources(&duplicate).unwrap_err().to_string();
        assert!(message.contains("`a`"), "{message}");
        assert!(message.contains("`id`"), "{message}");
        assert!(message.contains("common"), "{message}");
    }

    /// P8.B2: `materialize: { every: 2h }` is recorded as its clock; a
    /// clock the grammar can't read is an error at its line.
    #[test]
    fn an_every_clock_is_checked_and_recorded() {
        let yaml = |every: &str| {
            format!("datasets:\n- name: a\n  version: 1\n  description: d\n  materialize: {{ every: {every} }}\n  fields:\n    - {{ name: id, type: INTEGER, doc: \"Row id.\" }}\n")
        };
        let ok = sources_from(
            &yaml("2h"),
            "datasets",
            |_| Some("SELECT id FROM source('streams')".into()),
            || vec!["a".into()],
        )
        .unwrap();
        assert_eq!(
            ok[0].decl.materialize.as_ref().and_then(Materialize::every),
            Some(std::time::Duration::from_secs(7200))
        );
        let mut conn = fresh();
        compile(&mut conn, "t", &ok, &view).unwrap();
        let recorded: String = conn
            .query_row(
                "SELECT materialize FROM dataset WHERE view = 'v_t_a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(recorded, "every 2h");

        let err = sources_from(
            &yaml("soon"),
            "datasets",
            |_| Some("SELECT 1 AS id".into()),
            || vec!["a".into()],
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("datasets/datasets.yaml:2: `a` materializes `every: soon`"),
            "{err}"
        );
    }

    /// P8.B4: an incremental dataset needs a key and an INTEGER watermark
    /// column, and SQL that appending past the watermark keeps right — each
    /// refusal at its line, pointing at `on_change`.
    #[test]
    fn an_incremental_dataset_is_refused_what_appending_cant_keep_right() {
        let decl = |extra: &str| {
            format!(
                "datasets:\n- name: a\n  version: 1\n  description: d\n  materialize: {{ incremental: id }}\n{extra}  fields:\n    - {{ name: id, type: INTEGER, doc: \"Row id.\" }}\n    - {{ name: v, type: TEXT, doc: \"A value.\" }}\n"
            )
        };
        let load = |yaml: String, sql: &str| {
            let sql = sql.to_string();
            sources_from(
                &yaml,
                "datasets",
                move |_| Some(sql.clone()),
                || vec!["a".into()],
            )
        };
        let err = |yaml: String, sql: &str| load(yaml, sql).unwrap_err().to_string();
        let plain = "SELECT id, v FROM source('streams')";
        assert!(load(decl("  key: [id]\n"), plain).is_ok());
        assert!(
            err(decl(""), plain)
                .contains("datasets/datasets.yaml:2: `a` is incremental but declares no key"),
            "{}",
            err(decl(""), plain)
        );
        let on_v = decl("  key: [v]\n").replace("incremental: id", "incremental: v");
        assert!(
            err(on_v, plain).contains("`a`'s watermark `v` must be an INTEGER column"),
            "watermark type"
        );
        // The watermark is the key: a value two rows share would let the
        // second slip under `>` unseen.
        let yaml = decl("  key: [id]\n")
            .replace("incremental: id", "incremental: n")
            .replace(
                "    - { name: v, type: TEXT, doc: \"A value.\" }\n",
                "    - { name: v, type: TEXT, doc: \"A value.\" }\n    - { name: n, type: INTEGER, doc: \"A number.\" }\n",
            );
        let e = err(yaml, "SELECT id, v, 1 AS n FROM source('streams')");
        assert!(
            e.contains("datasets/datasets.yaml:2: `a`'s watermark `n` must be its key"),
            "{e}"
        );
        for (sql, what) in [
            (
                "SELECT id, v FROM source('streams') GROUP BY id",
                "GROUP BY",
            ),
            ("SELECT DISTINCT id, v FROM source('streams')", "DISTINCT"),
            (
                "SELECT id, row_number() OVER (ORDER BY id) AS v FROM source('streams')",
                "OVER",
            ),
            ("SELECT id, v FROM source('streams') LIMIT 5", "LIMIT"),
            (
                "SELECT id, v FROM source('streams') UNION SELECT id, v FROM source('threads')",
                "UNION",
            ),
            ("SELECT id, max(v) AS v FROM source('streams')", "max("),
            (
                "SELECT id, v FROM source('streams') WHERE v > datetime('now', '-1 day')",
                "datetime(",
            ),
            // A row already appended can change when a later row lands on
            // another input.
            (
                "SELECT s.id, t.v FROM source('streams') s\nLEFT JOIN source('threads') t ON t.id = s.id",
                "LEFT JOIN",
            ),
            (
                "SELECT id, v FROM source('streams') s\nWHERE NOT EXISTS (SELECT 1 FROM source('threads') t WHERE t.id = s.id)",
                "a subquery",
            ),
            (
                "SELECT id, v FROM source('streams') WHERE id IN (SELECT id FROM source('threads'))",
                "a subquery",
            ),
            (
                "SELECT id, json_group_array(v) AS v FROM source('streams')",
                "json_group_array(",
            ),
            ("SELECT id, random() AS v FROM source('streams')", "random("),
        ] {
            let e = err(decl("  key: [id]\n"), sql);
            let line = if sql.contains('\n') { 2 } else { 1 };
            assert!(
                e.contains(&format!("datasets/a.sql:{line}:"))
                    && e.contains(what)
                    && e.contains("on_change"),
                "{sql}: {e}"
            );
        }
    }

    /// A relationship runs from one of the dataset's own fields to
    /// `<dataset>.<field>`; anything else is an error at its line.
    #[test]
    fn a_relationship_from_an_undeclared_field_or_to_no_field_is_an_error_at_its_line() {
        let decl = |rel: &str| {
            format!(
                "datasets:\n- name: a\n  version: 1\n  description: d\n  relationships: [{rel}]\n  fields:\n    - {{ name: id, type: INTEGER, doc: \"Row id.\" }}\n"
            )
        };
        let load = |yaml: &str| {
            sources_from(
                yaml,
                "datasets",
                |_| Some("SELECT 1 AS id".into()),
                || vec!["a".into()],
            )
        };
        load(&decl("{ from: id, to: task.id }")).unwrap();
        let err = load(&decl("{ from: nope, to: task.id }")).unwrap_err();
        assert!(
            err.to_string().contains(
                "datasets/datasets.yaml:2: `a`'s relationship from `nope` names no field it declares"
            ),
            "{err}"
        );
        let err = load(&decl("{ from: id, to: task }")).unwrap_err();
        assert!(
            err.to_string().contains(
                "datasets/datasets.yaml:2: `a`'s relationship to `task` isn't `<dataset>.<field>`"
            ),
            "{err}"
        );
    }

    /// A key names declared columns; another is an error at its line.
    #[test]
    fn a_key_on_an_undeclared_column_is_an_error_at_its_line() {
        let yaml = "datasets:\n- name: a\n  version: 1\n  description: d\n  key: [nope]\n  fields:\n    - { name: id, type: INTEGER, doc: \"Row id.\" }\n";
        let err = sources_from(
            yaml,
            "datasets",
            |_| Some("SELECT 1 AS id".into()),
            || vec!["a".into()],
        )
        .unwrap_err();
        assert!(
            err.to_string().contains(
                "datasets/datasets.yaml:2: `a`'s key names `nope`, which isn't one of its columns"
            ),
            "{err}"
        );
    }

    /// A key implies a test: its columns are never null and never repeat.
    #[test]
    fn a_duplicate_key_fails_the_key_test() {
        let mut conn = fresh();
        conn.execute_batch(
            "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
               VALUES (1, 'primary', 'same', 'main', 'r', 'r', '/a', 't', 't'),
                      (2, 'worktree', 'same', 'f', 'r', 'r', '/b', 't', 't');",
        )
        .unwrap();
        let mut by_id = source(
            "by_id",
            "SELECT id, title FROM source('streams')",
            &["id INTEGER", "title TEXT"],
        );
        by_id.decl.key = vec!["id".into()];
        let mut by_title = source(
            "by_title",
            "SELECT id, title FROM source('streams')",
            &["id INTEGER", "title TEXT"],
        );
        by_title.decl.key = vec!["title".into()];
        compile(&mut conn, "t", &[by_id.clone(), by_title.clone()], &view).unwrap();
        let results = run_tests(&conn, &[by_id, by_title], &view).unwrap();
        let states: Vec<(&str, &str, &str)> = results
            .iter()
            .map(|r| (r.view.as_str(), r.test.as_str(), r.state))
            .collect();
        assert_eq!(
            states,
            vec![
                ("v_t_by_id", "key(id)", "passed"),
                ("v_t_by_title", "key(title)", "failed"),
            ]
        );
    }

    /// A keyed materialized dataset's table carries the key as its primary
    /// key.
    #[test]
    fn a_keyed_materialized_table_has_its_primary_key() {
        let mut conn = fresh();
        let mut m = source(
            "mk",
            "SELECT id, title FROM source('streams')",
            &["id INTEGER", "title TEXT"],
        );
        m.decl.key = vec!["id".into()];
        m.decl.materialize = Some(Materialize::ON_CHANGE);
        compile(&mut conn, "t", std::slice::from_ref(&m), &view).unwrap();
        let pk: Vec<(String, i64)> = conn
            .prepare("SELECT name, pk FROM pragma_table_info('m_v_t_mk') ORDER BY cid")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(pk, vec![("id".to_string(), 1), ("title".to_string(), 0)]);
    }

    #[test]
    fn dataset_docs_carry_no_plan_labels() {
        // a dataset's description is read by people (Catalog,
        // the Data catalog) and agents; a plan code ("(P5.E1)") means nothing
        // to either.
        let yaml = include_str!("../datasets/datasets.yaml");
        let bytes = yaml.as_bytes();
        let found: Vec<String> = (0..bytes.len().saturating_sub(1))
            .filter(|&i| {
                bytes[i] == b'P'
                    && bytes[i + 1].is_ascii_digit()
                    && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            })
            .map(|i| yaml[i..].chars().take(8).collect())
            .collect();
        assert_eq!(found, Vec::<String>::new());
    }

    /// A pinned version is published. Rewriting it in the golden (by hand,
    /// or by a bless) makes the golden agree with a changed datasets.yaml
    /// and hides the change; only a comparison with the golden as it was
    /// published refuses it.
    #[test]
    fn rewriting_a_published_pin_is_refused_and_a_new_version_is_not() {
        let decl: DatasetDecl = serde_yaml::from_str(
            "name: a\nversion: 1\ndescription: d\nfields:\n  - { name: id, type: INTEGER, doc: \"Row id.\" }\n",
        )
        .unwrap();
        let published = pin_contracts(&serde_json::json!({}), std::slice::from_ref(&decl));
        // The doc is edited in datasets.yaml and in the golden's v1.
        let mut reworded = decl.clone();
        reworded.fields[0].doc = "The row's id.".into();
        let mut rewritten = published.clone();
        rewritten["a"]["1"] = contract_json(&reworded);
        assert_eq!(
            contract_drift(&rewritten, std::slice::from_ref(&reworded)),
            Vec::<String>::new(),
            "the golden and datasets.yaml agree, so only the published copy can tell"
        );
        let refused = rewritten_pins(&published, &rewritten);
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(refused[0].starts_with("a v1 "), "{refused:?}");
        assert!(
            refused[0].contains("column `id`'s doc changed"),
            "{refused:?}"
        );
        assert!(
            refused[0].contains("bump `version` in datasets.yaml"),
            "{refused:?}"
        );
        // A dropped pin is refused too.
        assert_eq!(rewritten_pins(&published, &serde_json::json!({})).len(), 1);
        // A new version beside the published one is fine.
        let mut bumped = reworded;
        bumped.version = 2;
        let added = pin_contracts(&published, std::slice::from_ref(&bumped));
        assert_eq!(rewritten_pins(&published, &added), Vec::<String>::new());
    }

    #[test]
    fn every_core_dataset_contract_is_pinned_at_its_version() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures/dataset_contracts.json");
        let decls: Vec<DatasetDecl> = core_sources()
            .unwrap()
            .into_iter()
            .map(|s| s.decl)
            .collect();
        let golden: serde_json::Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        // A bless pins new versions only, then checks like any run: a
        // changed published version stays red.
        let golden = if std::env::var_os("OXPLOW_BLESS").is_some() {
            let pinned = pin_contracts(&golden, &decls);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, serde_json::to_string_pretty(&pinned).unwrap() + "\n").unwrap();
            pinned
        } else {
            golden
        };
        let mut drift = contract_drift(&golden, &decls);
        // The golden as last committed holds what was published: the
        // working file may add versions, never change one. (Without git
        // there is nothing to compare with.)
        if let Some(published) = committed_golden() {
            drift.extend(rewritten_pins(&published, &golden));
        }
        assert!(drift.is_empty(), "{}", drift.join("\n"));
    }

    /// `fixtures/dataset_contracts.json` as `HEAD` has it.
    fn committed_golden() -> Option<serde_json::Value> {
        let out = std::process::Command::new("git")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["show", "HEAD:./fixtures/dataset_contracts.json"])
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| serde_json::from_slice(&out.stdout).ok())
            .flatten()
    }

    /// A job of the whole project waits with no stream: that breaks none of
    /// the dataset's own tests (its key's columns are never null).
    #[test]
    fn a_waiting_job_with_no_stream_breaks_no_test_of_its_dataset() {
        let mut conn = fresh();
        conn.execute_batch(
            "INSERT INTO pending_run (owner, id, event_seq, since, touched)
               VALUES ('acme', 'whole', 1, 't', 't');",
        )
        .unwrap();
        let sources: Vec<_> = core_sources()
            .unwrap()
            .into_iter()
            .filter(|s| s.decl.name == "pending_run")
            .collect();
        compile(&mut conn, "t", &sources, &view).unwrap();
        let results = run_tests(&conn, &sources, &view).unwrap();
        assert!(!results.is_empty());
        for r in results {
            assert_eq!(r.state, "passed", "{}", r.test);
        }
    }

    #[test]
    fn declared_tests_record_what_passes_and_what_breaks() {
        let mut conn = fresh();
        conn.execute_batch(
            "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
               VALUES (1, 'primary', 'a', 'main', 'r', 'r', '/a', 't', 't'),
                      (2, 'worktree', 'a', 'f', 'r', 'r', '/b', 't', 't');",
        )
        .unwrap();
        let mut m = source(
            "a",
            "SELECT id, title, kind FROM source('streams')",
            &["id INTEGER", "title TEXT", "kind TEXT"],
        );
        m.decl.tests = serde_yaml::from_str(
            "- { not_null: id }\n- { unique: title }\n- { accepted_values: { column: kind, values: [primary] } }\n- { sql: \"SELECT 1 WHERE 0\" }",
        )
        .unwrap();
        compile(&mut conn, "t", std::slice::from_ref(&m), &view).unwrap();
        let results = run_tests(&conn, &[m], &view).unwrap();
        let states: Vec<(&str, &str)> =
            results.iter().map(|r| (r.test.as_str(), r.state)).collect();
        assert_eq!(
            states,
            vec![
                ("not_null(id)", "passed"),
                ("unique(title)", "failed"),
                ("accepted_values(kind)", "failed"),
                ("sql(SELECT 1 WHERE 0)", "passed"),
            ]
        );
        let recorded: i64 = conn
            .query_row(
                "SELECT count(*) FROM dataset_test WHERE view = 'v_t_a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(recorded, 4);
    }

    #[test]
    fn every_core_dataset_passes_its_tests_on_an_empty_database() {
        let conn = fresh();
        let sources = core_sources().unwrap();
        for r in run_tests(&conn, &sources, &core_view).unwrap() {
            assert_eq!(r.state, "passed", "{} {}: {:?}", r.view, r.test, r.detail);
        }
    }

    /// One extensions' pass on `conn`, committed.
    fn publish(
        conn: &mut Connection,
        extensions: &[ExtensionDatasets],
    ) -> Result<BTreeMap<String, Vec<String>>, DomainError> {
        let tx = conn.transaction().map_err(map_sql_err)?;
        let errors = compile_extensions(&tx, extensions)?;
        tx.commit().map_err(map_sql_err)?;
        Ok(errors)
    }

    fn ext(extension: &str, datasets: Vec<DatasetSource>) -> ExtensionDatasets {
        ext_in(
            extension,
            &oxplow_domain::contribution::extension_namespace(extension),
            datasets,
        )
    }

    fn ext_in(extension: &str, namespace: &str, datasets: Vec<DatasetSource>) -> ExtensionDatasets {
        ExtensionDatasets {
            extension: extension.into(),
            namespace: namespace.into(),
            sources: datasets
                .into_iter()
                .map(|mut m| {
                    m.file = format!(".oxplow/extensions/{extension}/{}", m.file);
                    m
                })
                .collect(),
            config: None,
            file_entities: Default::default(),
            shares: Default::default(),
        }
    }

    fn published(conn: &Connection) -> Vec<(String, String, String)> {
        let mut st = conn
            .prepare(
                "SELECT m.view, m.owner, group_concat(i.input) FROM dataset m
                 LEFT JOIN dataset_input i USING (view)
                 WHERE m.owner <> 'core' GROUP BY m.view ORDER BY m.view",
            )
            .unwrap();
        st.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    }

    fn on_change(mut m: DatasetSource) -> DatasetSource {
        m.decl.materialize = Some(Materialize::ON_CHANGE);
        m
    }

    fn table_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// P7.B2: an on-change dataset publishes as a view over its own table
    /// (the contract's columns), keeps the lineage its SELECT declared,
    /// keeps its rows across a recompile, and starts empty again when its
    /// contract changes.
    #[test]
    fn an_on_change_dataset_is_a_view_over_its_table_and_keeps_its_lineage() {
        let mut conn = fresh();
        let busy = on_change(source(
            "busy",
            "SELECT CAST(id AS TEXT) AS uri, title FROM source('threads') WHERE mark = 'red'",
            &["uri TEXT", "title TEXT"],
        ));
        compile(&mut conn, "t", std::slice::from_ref(&busy), &view).unwrap();
        let view_sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'view' AND name = 'v_t_busy'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(view_sql.contains("m_v_t_busy"), "{view_sql}");
        assert_eq!(
            view_columns(&conn, "v_t_busy").unwrap(),
            vec![
                ("uri".to_string(), "TEXT".to_string()),
                ("title".to_string(), "TEXT".to_string())
            ]
        );
        let (materialize, input): (Option<String>, String) = conn
            .query_row(
                "SELECT m.materialize, i.input FROM dataset m JOIN dataset_input i USING (view)
                 WHERE m.view = 'v_t_busy'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (materialize.as_deref(), input.as_str()),
            (Some("on_change"), "threads")
        );

        conn.execute(
            "INSERT INTO m_v_t_busy VALUES ('oxplow:oxplow/thread?id=thr1', 'kept')",
            [],
        )
        .unwrap();
        compile(&mut conn, "t", std::slice::from_ref(&busy), &view).unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM v_t_busy", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "a recompile keeps the last recompute's rows");
        // A query reads the dataset, never its table: the refusal names it.
        let refused = crate::semantic_layer::check_query_on(
            &conn,
            &crate::SqlQuery::new("SELECT * FROM m_v_t_busy"),
        )
        .unwrap_err()
        .to_string();
        assert!(refused.contains("read v_t_busy"), "{refused}");

        let mut changed = on_change(source(
            "busy",
            "SELECT CAST(id AS TEXT) AS uri FROM source('threads') WHERE mark = 'red'",
            &["uri TEXT"],
        ));
        changed.decl.version = 2;
        compile(&mut conn, "t", &[changed], &view).unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM v_t_busy", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "a changed contract starts the table empty");
    }

    /// P7.B2: a dataset never reads a materialized dataset's table — its own
    /// or another's — through `source()`.
    #[test]
    fn a_dataset_may_not_source_a_materialized_table() {
        let mut conn = fresh();
        compile(
            &mut conn,
            "t",
            &[on_change(source(
                "busy",
                "SELECT CAST(id AS TEXT) AS uri FROM source('threads')",
                &["uri TEXT"],
            ))],
            &view,
        )
        .unwrap();
        let err = compile(
            &mut conn,
            "t",
            &[on_change(source(
                "busy",
                "SELECT uri FROM source('m_v_t_busy')",
                &["uri TEXT"],
            ))],
            &view,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("may not read itself"), "{err}");
    }

    /// the extensions' pass publishes even when another connection
    /// is mid-write as it starts and commits while it waits — a pass that
    /// read first and wrote second failed then (`SQLITE_BUSY_SNAPSHOT`,
    /// which no wait fixes), and a fresh project's boot pass never
    /// published its extensions' datasets.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_extensions_pass_waits_out_another_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.sqlite");
        let db = crate::Database::open(&path).unwrap();
        let other = Connection::open(&path).unwrap();
        other
            .busy_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        other
            .execute_batch(
                "BEGIN IMMEDIATE;
                 INSERT INTO event_content (hash, namespace, bytes, size, created_at)
                   VALUES ('h', 'agent', x'00', 1, 't');",
            )
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        let errors = db
            .compile_extension_datasets(vec![ext(
                "acme",
                vec![source(
                    "busy",
                    "SELECT uri FROM ref('thread')",
                    &["uri TEXT"],
                )],
            )])
            .await
            .unwrap();
        release.join().unwrap();
        assert_eq!(errors["acme"], Vec::<String>::new());
    }

    /// P7.B2: checking an extension's on-change dataset (what `extension check`
    /// runs, read-only) creates no table; publishing does, and a table no
    /// published dataset reads goes with the next extensions' pass.
    #[test]
    fn a_check_creates_no_table_and_an_orphaned_one_goes() {
        let mut conn = fresh();
        let datasets = [ext(
            "acme",
            vec![on_change(source(
                "busy",
                "SELECT uri FROM ref('thread')",
                &["uri TEXT"],
            ))],
        )];
        let tx = conn.transaction().unwrap();
        let errors = check_extensions(&tx, &datasets, &[]).unwrap().errors;
        assert_eq!(errors["acme"], Vec::<String>::new());
        assert!(!table_exists(&tx, "m_v_acme_busy"));
        drop(tx);
        let errors = publish(&mut conn, &datasets).unwrap();
        assert_eq!(errors["acme"], Vec::<String>::new());
        assert!(table_exists(&conn, "m_v_acme_busy"));
        publish(&mut conn, &[]).unwrap();
        assert!(!table_exists(&conn, "m_v_acme_busy"));
    }

    /// An open dataset (`open: true`) is its own rows plus the rows of every
    /// dataset that `adds_to:` it: other extensions add rows to a list one
    /// extension owns. A field a contributor lacks is NULL. A contributor
    /// with a field the list lacks, one that reads the list it adds to, one
    /// naming a dataset its namespace doesn't declare, or one that doesn't
    /// compile is its own extension's error and is left out; the owner
    /// stays clean. `adds_to:` a dataset that isn't open is an error; one
    /// in a namespace no extension has (its owner is off) joins nothing.
    #[test]
    fn an_open_dataset_unions_the_datasets_that_add_to_it() {
        let mut conn = fresh();
        let open = |mut m: DatasetSource| {
            m.decl.open = true;
            m
        };
        let adds_to = |mut m: DatasetSource, target: &str| {
            m.decl.adds_to = Some(target.into());
            m
        };
        // The owner's SQL may end in a comment.
        let signal = || {
            open(source(
                "signal",
                "SELECT 'own' AS src, 1 AS n -- its own row",
                &["src", "n"],
            ))
        };
        let errors = publish(
            &mut conn,
            &[
                ext_in(
                    "own",
                    "own",
                    vec![signal(), source("closed", "SELECT 1 AS n", &["n"])],
                ),
                ext_in(
                    "add",
                    "add",
                    vec![
                        adds_to(
                            source("mine", "SELECT 'add' AS src, 2 AS n", &["src", "n"]),
                            "own/signal",
                        ),
                        // A field it lacks is NULL; its types are its own.
                        adds_to(
                            source(
                                "short",
                                "SELECT uri AS src FROM ref('thread') WHERE 0",
                                &["src TEXT"],
                            ),
                            "own/signal",
                        ),
                    ],
                ),
                ext_in(
                    "wrong",
                    "wrong",
                    vec![
                        adds_to(
                            source("cols", "SELECT 'wrong' AS other", &["other"]),
                            "own/signal",
                        ),
                        adds_to(
                            source("broken", "SELECT nope FROM nowhere", &["src", "n"]),
                            "own/signal",
                        ),
                        adds_to(source("shut", "SELECT 3 AS n", &["n"]), "own/closed"),
                        adds_to(source("typo", "SELECT 3 AS n", &["n"]), "own/nope"),
                        adds_to(source("gone", "SELECT 4 AS n", &["n"]), "off/signal"),
                        adds_to(
                            source(
                                "loop",
                                "SELECT src, n FROM ref('own/signal')",
                                &["src", "n"],
                            ),
                            "own/signal",
                        ),
                    ],
                ),
            ],
        )
        .unwrap();
        assert!(errors["own"].is_empty(), "{errors:?}");
        assert!(errors["add"].is_empty(), "{errors:?}");
        let wrong = errors["wrong"].join("\n");
        assert!(
            wrong.contains(
                "cols.sql: adds to `v_own_signal`, but `v_own_signal` has no field `other`"
            ),
            "{wrong}"
        );
        assert!(wrong.contains("broken.sql"), "{wrong}");
        assert!(
            wrong.contains("shut.sql: adds to `v_own_closed`, which isn't open"),
            "{wrong}"
        );
        assert!(
            wrong.contains("typo.sql: adds to `own/nope`, which names no dataset"),
            "{wrong}"
        );
        assert!(
            wrong.contains("loop.sql: adds to `v_own_signal` and reads it too"),
            "{wrong}"
        );
        assert!(!wrong.contains("gone.sql"), "{wrong}");
        // The refused loop still publishes as itself, and its own contract
        // fails: a union's columns are BLOB where its arms' types differ.
        assert!(
            wrong.contains("loop.sql: the view's columns [src BLOB, n]"),
            "{wrong}"
        );
        assert_eq!(errors["wrong"].len(), 6, "{:#?}", errors["wrong"]);
        let rows: Vec<(String, i64)> = conn
            .prepare("SELECT src, n FROM v_own_signal ORDER BY n")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows, vec![("own".into(), 1), ("add".into(), 2)]);
        // Its lineage names what it unions, so a materialized one recomputes
        // when a contributor's inputs change.
        let inputs: String = conn
            .query_row(
                "SELECT group_concat(input) FROM dataset_input WHERE view = 'v_own_signal'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(inputs, "v_add_mine,v_add_short");
        // A WHERE on the union reaches each arm: plain columns, no wrapper.
        let view_sql: String = conn
            .query_row(
                "SELECT sql FROM dataset WHERE view = 'v_own_signal'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            !view_sql.contains("CAST(") && !view_sql.contains("+\""),
            "{view_sql}"
        );
        // A check (temp views) unions the same way.
        let checked = conn
            .unchecked_transaction()
            .map(|tx| {
                let c = check_extensions(
                    &tx,
                    &[
                        ext_in("own", "own", vec![signal()]),
                        ext_in(
                            "add",
                            "add",
                            vec![adds_to(
                                source("mine2", "SELECT 'add' AS src, 2 AS n", &["src", "n"]),
                                "own/signal",
                            )],
                        ),
                    ],
                    &[],
                )
                .unwrap();
                tx.rollback().unwrap();
                c
            })
            .unwrap();
        let union = checked
            .views
            .iter()
            .find(|v| v.name == "v_own_signal")
            .expect("checked");
        assert!(union.sql.contains("v_add_mine2"), "{}", union.sql);
    }

    /// An open dataset's declaration holds only for its own rows, so what
    /// would check everyone's rows against it is refused: a key, tests, an
    /// incremental watermark, typed fields, and adding to another list.
    #[test]
    fn an_open_dataset_declares_nothing_that_checks_other_rows() {
        let mut conn = fresh();
        let mut bad = source("list", "SELECT 1 AS n", &["n INTEGER"]);
        bad.decl.open = true;
        bad.decl.key = vec!["n".into()];
        let errors = publish(&mut conn, &[ext_in("own", "own", vec![bad])]).unwrap();
        let text = errors["own"].join("\n");
        assert!(text.contains("takes no `key:`"), "{text}");
        assert!(text.contains("fields are untyped"), "{text}");
    }

    /// A dataset is named by its extension's namespace, not its name:
    /// extensions sharing one (everything oxplow ships is `oxplow`) publish
    /// `v_<namespace>_<name>`, read each other's by bare name or as
    /// `ref('<namespace>/<name>')`, and can't both declare one name.
    #[test]
    fn extensions_sharing_a_namespace_share_its_dataset_names() {
        let mut conn = fresh();
        let verdict = || {
            source(
                "verdict",
                "SELECT uri, title FROM ref('thread')",
                &["uri TEXT", "title TEXT"],
            )
        };
        let errors = publish(
            &mut conn,
            &[
                ext_in("acme-reviews", "acme", vec![verdict()]),
                ext_in(
                    "acme-board",
                    "acme",
                    vec![
                        source("board", "SELECT title FROM ref('verdict')", &["title TEXT"]),
                        source(
                            "board_count",
                            "SELECT count(*) AS n FROM ref('acme/verdict')",
                            &["n"],
                        ),
                    ],
                ),
                ext_in("acme-dupe", "acme", vec![verdict()]),
            ],
        )
        .unwrap();
        assert!(errors["acme-reviews"].is_empty(), "{errors:?}");
        assert!(errors["acme-board"].is_empty(), "{errors:?}");
        assert!(
            errors["acme-dupe"].len() == 1
                && errors["acme-dupe"][0]
                    .contains("`v_acme_verdict` already belongs to `acme-reviews`"),
            "{errors:?}"
        );
        assert_eq!(
            published(&conn),
            vec![
                (
                    "v_acme_board".into(),
                    "acme-board".into(),
                    "v_acme_verdict".into()
                ),
                (
                    "v_acme_board_count".into(),
                    "acme-board".into(),
                    "v_acme_verdict".into()
                ),
                (
                    "v_acme_verdict".into(),
                    "acme-reviews".into(),
                    "v_thread".into()
                ),
            ]
        );
    }

    /// P4.9: an extension's dataset reads core datasets through
    /// `ref()`, its own by bare name and another extension's as
    /// `ref('<namespace>/<name>')`; each publishes `v_<namespace>_<name>` in the
    /// registry. A recompile replaces the set.
    #[test]
    fn extension_datasets_publish_views_over_core_and_each_other() {
        let mut conn = fresh();
        let errors = publish(
            &mut conn,
            &[
                ext(
                    "late-work",
                    vec![
                        source(
                            "late",
                            "SELECT uri, title FROM ref('thread') WHERE mark = 'red'",
                            &["uri TEXT", "title TEXT"],
                        ),
                        source(
                            "late_count",
                            "SELECT count(*) AS n FROM ref('late')",
                            &["n"],
                        ),
                    ],
                ),
                ext(
                    "digest",
                    vec![source(
                        "late_titles",
                        "SELECT title FROM ref('late-work/late')",
                        &["title TEXT"],
                    )],
                ),
            ],
        )
        .unwrap();
        assert!(errors.values().all(Vec::is_empty), "{errors:?}");
        assert_eq!(
            published(&conn),
            vec![
                (
                    "v_digest_late_titles".into(),
                    "digest".into(),
                    "v_late_work_late".into()
                ),
                (
                    "v_late_work_late".into(),
                    "late-work".into(),
                    "v_thread".into()
                ),
                (
                    "v_late_work_late_count".into(),
                    "late-work".into(),
                    "v_late_work_late".into()
                ),
            ]
        );
        conn.query_row("SELECT count(*) FROM v_digest_late_titles", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap();
        // Recompiled without `digest`: its view goes.
        publish(
            &mut conn,
            &[ext(
                "late-work",
                vec![source(
                    "late",
                    "SELECT uri, title FROM ref('thread') WHERE mark = 'red'",
                    &["uri TEXT", "title TEXT"],
                )],
            )],
        )
        .unwrap();
        assert_eq!(
            published(&conn),
            vec![(
                "v_late_work_late".into(),
                "late-work".into(),
                "v_thread".into()
            )]
        );
        assert!(conn.prepare("SELECT * FROM v_digest_late_titles").is_err());
    }

    /// A broken dataset fails alone — with every dataset reading it — and its
    /// extension's errors say where; an extension reads only its own tables.
    #[test]
    fn a_broken_extension_dataset_fails_alone() {
        let mut conn = fresh();
        let errors = publish(
            &mut conn,
            &[
                ext(
                    "raw",
                    vec![source(
                        "items",
                        "SELECT uri FROM\n  source('threads')",
                        &["uri TEXT"],
                    )],
                ),
                ext(
                    "shaky",
                    vec![
                        source("bad", "SELECT nope FROM ref('thread')", &["nope"]),
                        source("on_bad", "SELECT * FROM ref('bad')", &["nope"]),
                        source("fine", "SELECT uri FROM ref('thread')", &["uri TEXT"]),
                        source("lost", "SELECT * FROM ref('missing')", &["x"]),
                    ],
                ),
                ext(
                    "loop",
                    vec![
                        source("a", "SELECT * FROM ref('b')", &["x"]),
                        source("b", "SELECT * FROM ref('a')", &["x"]),
                    ],
                ),
            ],
        )
        .unwrap();
        let raw = errors["raw"].join("\n");
        assert!(
            raw.contains(".oxplow/extensions/raw/datasets/items.sql:2:3"),
            "{raw}"
        );
        assert!(raw.contains("only its own namespace's tables"), "{raw}");
        let shaky = errors["shaky"].join("\n");
        assert!(shaky.contains("datasets/bad.sql"), "{shaky}");
        assert!(
            shaky.contains("reads `v_shaky_bad`, which didn't compile"),
            "{shaky}"
        );
        assert!(shaky.contains("ref('missing') names no dataset"), "{shaky}");
        assert!(errors["loop"].join("\n").contains("cycle"), "{errors:?}");
        assert_eq!(
            published(&conn),
            vec![("v_shaky_fine".into(), "shaky".into(), "v_thread".into())]
        );
    }

    /// A dataset's relationships publish on `v_dataset.relationships`,
    /// each target resolved the way a `ref()` is; a target that names no
    /// dataset, or no field of it, is the extension's error, and the
    /// dataset still publishes.
    #[test]
    fn relationships_publish_resolved_and_a_bad_target_is_the_extensions_error() {
        let mut conn = fresh();
        let rel = |from: &str, to: &str| RelationshipDecl {
            from: from.into(),
            to: to.into(),
        };
        let mut late = source(
            "late",
            "SELECT uri, title FROM ref('thread')",
            &["uri TEXT", "title TEXT"],
        );
        late.decl.relationships = vec![rel("uri", "thread.uri")];
        let mut digest = source(
            "titles",
            "SELECT uri FROM ref('late-work/late')",
            &["uri TEXT"],
        );
        digest.decl.relationships = vec![
            rel("uri", "late-work/late.uri"),
            rel("uri", "thread.nope"),
            rel("uri", "missing.uri"),
        ];
        let errors = publish(
            &mut conn,
            &[ext("late-work", vec![late]), ext("digest", vec![digest])],
        )
        .unwrap();
        assert!(errors["late-work"].is_empty(), "{errors:?}");
        let digest_errors = errors["digest"].join("\n");
        assert!(
            digest_errors.contains(
                "`titles`'s relationship to `thread.nope`: `v_thread` has no field `nope`"
            ),
            "{digest_errors}"
        );
        assert!(
            digest_errors
                .contains("`titles`'s relationship to `missing.uri`: `missing` names no dataset"),
            "{digest_errors}"
        );
        let published = |view: &str| -> Option<serde_json::Value> {
            conn.query_row(
                "SELECT relationships FROM v_dataset WHERE view = ?1",
                [view],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap()
            .map(|t| serde_json::from_str(&t).unwrap())
        };
        assert_eq!(
            published("v_late_work_late"),
            Some(serde_json::json!([
                { "from": "uri", "to": "thread.uri", "to_view": "v_thread", "to_field": "uri" }
            ]))
        );
        assert_eq!(
            published("v_digest_titles"),
            Some(serde_json::json!([
                { "from": "uri", "to": "late-work/late.uri", "to_view": "v_late_work_late", "to_field": "uri" }
            ]))
        );
        assert_eq!(published("v_thread"), None);
    }

    /// A check (on temp views, recording nothing) reports a bad target too.
    #[test]
    fn a_check_reports_a_relationship_to_no_field() {
        let conn = fresh();
        let mut m = source("late", "SELECT uri FROM ref('thread')", &["uri TEXT"]);
        m.decl.relationships = vec![RelationshipDecl {
            from: "uri".into(),
            to: "thread.nope".into(),
        }];
        let checked = check_extensions(&conn, &[ext("late-work", vec![m])], &[]).unwrap();
        assert!(
            checked.errors["late-work"]
                .join("\n")
                .contains("`v_thread` has no field `nope`"),
            "{checked:?}"
        );
    }

    /// P4.9: an extension dataset's declared tests run after it
    /// publishes; a failure is in `dataset_test` and the extension's errors,
    /// and the view stays published.
    #[test]
    fn an_extension_datasets_failing_test_is_reported_not_fatal() {
        let mut conn = fresh();
        conn.execute_batch(
            "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
               VALUES (1, 'primary', 't', 'main', 'refs/heads/main', 'main', '/r', '2026-01-01', '2026-01-01');",
        )
        .unwrap();
        let mut m = source(
            "streams",
            "SELECT id, NULL AS owner FROM ref('stream')",
            &["id INTEGER", "owner"],
        );
        m.decl.tests = vec![
            serde_yaml::from_str("{ not_null: owner }").unwrap(),
            serde_yaml::from_str("{ relationships: { column: id, to: stream, field: id } }")
                .unwrap(),
        ];
        let errors = publish(&mut conn, &[ext("checks", vec![m])]).unwrap();
        let joined = errors["checks"].join("\n");
        assert!(
            joined.contains("not_null(owner) failed: 1 row(s) break it"),
            "{joined}"
        );
        assert!(!joined.contains("relationships"), "{joined}");
        let states: Vec<(String, String)> = {
            let mut st = conn
                .prepare("SELECT test, state FROM dataset_test WHERE view = 'v_checks_streams' ORDER BY test")
                .unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        assert_eq!(
            states,
            vec![
                ("not_null(owner)".into(), "failed".into()),
                ("relationships(id -> stream.id)".into(), "passed".into()),
            ]
        );
        conn.query_row("SELECT count(*) FROM v_checks_streams", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap();
    }

    /// P4.9: a breaking change ships a new version with the old
    /// one kept under `deprecated` — its own view, `…_v1`, held to the
    /// contract v1 published, until its date. A twin without a published
    /// contract, or past its date, isn't kept, and the extension hears why.
    #[test]
    fn a_deprecated_version_is_kept_beside_the_new_one_until_its_date() {
        let mut conn = fresh();
        let v1 = source("late", "SELECT uri FROM ref('thread')", &["uri TEXT"]);
        publish(&mut conn, &[ext("late-work", vec![v1])]).unwrap();

        let twin = |until: &str, sql: &str| {
            let mut v2 = source(
                "late",
                "SELECT uri, title FROM ref('thread')",
                &["uri TEXT", "title TEXT"],
            );
            v2.decl.version = 2;
            v2.decl.deprecated = vec![Deprecated {
                version: 1,
                file: "late.v1.sql".into(),
                until: until.into(),
            }];
            let files: HashMap<String, String> = [
                ("late.sql".to_string(), v2.sql.clone()),
                ("late.v1.sql".to_string(), sql.to_string()),
            ]
            .into();
            ext(
                "late-work",
                join_sources(
                    vec![v2.decl],
                    "datasets",
                    "extension.yaml",
                    |f| files.get(f).cloned(),
                    || vec!["late".into(), "late.v1".into()],
                )
                .unwrap(),
            )
        };
        let errors = publish(
            &mut conn,
            &[twin("2999-01-01", "SELECT uri FROM ref('thread')")],
        )
        .unwrap();
        assert!(errors["late-work"].is_empty(), "{errors:?}");
        assert_eq!(
            view_columns(&conn, "v_late_work_late_v1").unwrap(),
            vec![("uri".to_string(), "TEXT".to_string())]
        );
        assert_eq!(view_columns(&conn, "v_late_work_late").unwrap().len(), 2);

        // Its SQL must still keep v1's promise.
        let errors = publish(
            &mut conn,
            &[twin("2999-01-01", "SELECT title FROM ref('thread')")],
        )
        .unwrap();
        assert!(
            errors["late-work"].join("\n").contains("late.v1.sql"),
            "{errors:?}"
        );
        // Past its date: gone, and said so.
        let errors = publish(
            &mut conn,
            &[twin("2020-01-01", "SELECT uri FROM ref('thread')")],
        )
        .unwrap();
        assert!(
            errors["late-work"]
                .join("\n")
                .contains("kept until 2020-01-01"),
            "{errors:?}"
        );
        assert!(conn.prepare("SELECT * FROM v_late_work_late_v1").is_err());
        // A version that never published has no promise to keep.
        let mut never = source("fresh", "SELECT uri FROM ref('thread')", &["uri TEXT"]);
        never.decl.version = 3;
        never.decl.deprecated = vec![Deprecated {
            version: 2,
            file: "fresh.sql".into(),
            until: "2999-01-01".into(),
        }];
        let never = DatasetSource {
            twin: None,
            ..never
        };
        let files: HashMap<String, String> = [("fresh.sql".to_string(), never.sql.clone())].into();
        let sources = join_sources(
            vec![never.decl],
            "datasets",
            "extension.yaml",
            |f| files.get(f).cloned(),
            || vec!["fresh".into()],
        )
        .unwrap();
        let errors = publish(&mut conn, &[ext("late-work", sources)]).unwrap();
        assert!(
            errors["late-work"]
                .join("\n")
                .contains("no published contract for `fresh` v2"),
            "{errors:?}"
        );
    }

    /// P4.9: the check `oxplow extension check` runs works on a
    /// read-only database and writes nothing: a good dataset passes, and a
    /// changed contract at a published version fails naming the column.
    #[tokio::test]
    async fn a_check_on_a_read_only_database_catches_a_breaking_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite");
        let late = |sql: &str, cols: &[&str]| ext("late-work", vec![source("late", sql, cols)]);
        {
            let db = crate::Database::open(&path).unwrap();
            db.compile_extension_datasets(vec![late(
                "SELECT uri FROM ref('thread')",
                &["uri TEXT"],
            )])
            .await
            .unwrap();
        }
        let ro = crate::Database::open_read_only(&path).unwrap();
        let errors = ro
            .check_extension_datasets(
                vec![late(
                    "SELECT uri FROM ref('thread') WHERE mark = 'green'",
                    &["uri TEXT"],
                )],
                vec![],
            )
            .await
            .unwrap()
            .errors;
        assert!(errors["late-work"].is_empty(), "{errors:?}");
        let errors = ro
            .check_extension_datasets(
                vec![late(
                    "SELECT uri, title FROM ref('thread')",
                    &["uri TEXT", "title TEXT"],
                )],
                vec![],
            )
            .await
            .unwrap()
            .errors;
        let joined = errors["late-work"].join("\n");
        assert!(joined.contains("column `title` added"), "{joined}");
        assert!(joined.contains("bump its version"), "{joined}");
        // Nothing was written: the published dataset is the one compiled.
        let sql: String = ro
            .read(|tx| {
                tx.query_row(
                    "SELECT sql FROM dataset WHERE view = 'v_late_work_late'",
                    [],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)
            })
            .await
            .unwrap();
        assert!(!sql.contains("done"), "{sql}");
    }
}
