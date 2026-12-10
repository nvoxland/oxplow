//! The semantic layer's read surface: `query_sql` over the published
//! datasets (the `v_*` views `datasets.rs` compiles; `v_dataset` and
//! `v_field` are their catalog). The datasets are the versioned
//! contract; physical tables stay internal. See
//! `.context/semantic-layer.md`.

use std::time::Duration;

use oxplow_domain::DomainError;
use serde::{Deserialize, Serialize};

use crate::Database;

/// Default row cap for [`SemanticLayer::query_sql`].
pub const DEFAULT_ROW_LIMIT: usize = 500;
/// Hard ceiling a caller can raise the row cap to.
pub const MAX_ROW_LIMIT: usize = 10_000;
/// The longest string or blob one value of a read may be (SQLite's default
/// allows 1 GB, so one call could build hundreds of MB). A page body or a
/// file's text is a few MB; this leaves room for far more.
pub const MAX_VALUE_BYTES: i32 = 64 * 1024 * 1024;
/// Wall-clock budget for a single query.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Result of a read-only SQL query. `rows` are positional, aligned with
/// `columns`. `truncated` is true when more rows existed than the cap.
#[derive(
    Debug, Clone, Default, PartialEq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub struct SqlQueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<SqlCell>>,
    pub truncated: bool,
    /// What the query read — what a caller subscribes to (P4.6).
    pub reads: Reads,
    /// When each dataset it read last changed since the app started (the
    /// SQL gateway fills it, P4.6); a dataset unchanged since then is absent.
    pub freshness: Vec<DatasetFreshness>,
    /// The extension catalog's generation the query ran against (the SQL
    /// gateway fills it): what its datasets and their meaning were. Opaque;
    /// equal generations read the same catalog.
    #[serde(default)]
    pub generation: Option<String>,
    /// For each dataset it read that a collector feeds, how that collection
    /// stands (the SQL gateway fills it). A query finishing says nothing
    /// about whether its sources were collected; this does. Datasets core
    /// keeps current carry no entry.
    #[serde(default)]
    pub coverage: Vec<SourceCoverage>,
    /// What the rows leave out that the reader should know, in a line each
    /// (a `grep` loader's files over the size cap). A loader fills it; a
    /// viz shows it above the rows and `run_page` returns it.
    #[serde(default)]
    pub notes: Vec<String>,
}

impl SqlQueryResult {
    /// The rows as JSON objects, each cell under its column's name. A
    /// repeated column name keeps the later cell (a JSON object insert).
    /// A cell becomes the JSON value it serializes to (`NULL` is `null`,
    /// a non-finite real is `null`).
    pub fn json_rows(&self) -> Vec<serde_json::Map<String, serde_json::Value>> {
        self.rows.iter().map(|row| self.json_row(row)).collect()
    }

    /// One row of this result as a JSON object; see [`Self::json_rows`].
    pub fn json_row(&self, row: &[SqlCell]) -> serde_json::Map<String, serde_json::Value> {
        self.columns
            .iter()
            .zip(row)
            .map(|(column, cell)| {
                (
                    column.clone(),
                    serde_json::to_value(cell).unwrap_or(serde_json::Value::Null),
                )
            })
            .collect()
    }
}

/// How one collector feeding a dataset a query read stands.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub struct SourceCoverage {
    /// The dataset it feeds (`v_acme_pull_request`).
    pub dataset: String,
    /// `oxplow:oxplow/collector?collector=<owner>/<id>`.
    pub source: String,
    /// `current`, `stale` (past its next due run), `failed` (its last run
    /// errored), `disabled` or `never` (it hasn't run).
    pub status: String,
    /// Its last run (RFC 3339), when it has one.
    pub at: Option<String>,
    /// Why it failed or was disabled.
    pub error: Option<String>,
}

/// When one dataset last changed.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub struct DatasetFreshness {
    pub dataset: String,
    /// RFC 3339.
    pub changed_at: String,
}

/// What a query read, as SQLite's authorizer reported it while preparing
/// it (P4.1).
#[derive(
    Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub struct Reads {
    /// Views read, directly or through another view; sorted, distinct.
    pub datasets: Vec<String>,
    /// Tables the query's own SQL read — not through a view (a temp table
    /// as `temp.<name>`); sorted, distinct. A physical table here is what
    /// the read contract refuses once enforced (P4.3).
    pub tables: Vec<String>,
    /// Metric measures a `metric_grid()` read (P4.5), filled by the SQL
    /// gateway; sorted, distinct.
    pub measures: Vec<String>,
    /// Datasets the query read only for the measures it named with
    /// `read_measure()`: a change to one of them reaches the query only as
    /// facts landing for one of its `measures`. Sorted, distinct.
    #[serde(default)]
    pub measure_scoped: Vec<String>,
    /// Datasets (also in `datasets`) the query read only at some keys: a
    /// change to one reaches it only when the change carries a key it
    /// read (or carries no keys). Sorted by dataset, then column.
    #[serde(default)]
    pub keyed: Vec<KeyedRead>,
}

/// A read of `dataset` at the values `keys` of its `column`, as when a
/// page anchored to some files reads the stream's files only at their
/// paths.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub struct KeyedRead {
    pub dataset: String,
    pub column: String,
    /// Sorted, distinct.
    pub keys: Vec<String>,
    /// Globs (`*` stays in a folder, `**` crosses them) whose paths it
    /// read too, those not yet there included: a change at a path one
    /// keeps reaches it.
    #[serde(default)]
    pub globs: Vec<String>,
}

/// A change to `dataset` that says where: the values of `column` it
/// changed. A change that doesn't say is a plain dataset name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyedChange {
    pub dataset: String,
    pub column: String,
    pub keys: Vec<String>,
}

/// The paths `glob` keeps: `*` stays in a folder, `**` crosses them. What a
/// `grep` loader's `files` and a keyed read's `globs` mean.
pub fn path_glob(glob: &str) -> Result<globset::GlobMatcher, String> {
    globset::GlobBuilder::new(glob)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| format!("`{glob}` isn't a glob: {e}"))
}

impl Reads {
    /// Everything several runs read, sorted and distinct.
    pub fn union(all: &[Reads]) -> Reads {
        use std::collections::BTreeSet;
        let merge = |of: fn(&Reads) -> &Vec<String>| -> Vec<String> {
            all.iter()
                .flat_map(|r| of(r).iter().cloned())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        };
        Reads {
            datasets: merge(|r| &r.datasets),
            tables: merge(|r| &r.tables),
            measures: merge(|r| &r.measures),
            measure_scoped: merge(|r| &r.measure_scoped),
            keyed: {
                // A dataset one run reads whole is read whole by the union.
                let mut by: std::collections::BTreeMap<
                    (String, String),
                    (BTreeSet<String>, BTreeSet<String>),
                > = Default::default();
                for r in all {
                    for k in &r.keyed {
                        let (keys, globs) =
                            by.entry((k.dataset.clone(), k.column.clone())).or_default();
                        keys.extend(k.keys.iter().cloned());
                        globs.extend(k.globs.iter().cloned());
                    }
                }
                by.into_iter()
                    .filter(|((d, _), _)| {
                        all.iter().all(|r| {
                            !r.datasets.contains(d) || r.keyed.iter().any(|k| &k.dataset == d)
                        })
                    })
                    .map(|((dataset, column), (keys, globs))| KeyedRead {
                        dataset,
                        column,
                        keys: keys.into_iter().collect(),
                        globs: globs.into_iter().collect(),
                    })
                    .collect()
            },
        }
    }

    /// Whether a change reaches this read: a dataset it read (other than
    /// for its measures only) is in `whole`, or `keyed` changes it at a
    /// key this read covers — or at any key when it read the dataset
    /// whole.
    pub fn reached_by(&self, whole: &[String], keyed: &[KeyedChange]) -> bool {
        self.datasets
            .iter()
            .filter(|d| !self.measure_scoped.contains(d))
            .any(|d| {
                whole.contains(d)
                    || keyed.iter().filter(|c| &c.dataset == d).any(|c| {
                        match self
                            .keyed
                            .iter()
                            .find(|k| &k.dataset == d && k.column == c.column)
                        {
                            Some(read) => {
                                let globs: Vec<_> = read
                                    .globs
                                    .iter()
                                    .filter_map(|g| path_glob(g).ok())
                                    .collect();
                                c.keys.iter().any(|k| {
                                    read.keys.contains(k) || globs.iter().any(|g| g.is_match(k))
                                })
                            }
                            None => true,
                        }
                    })
            })
    }
}

/// One read-only query: its SQL, parameters, row cap and time budget.
#[derive(Debug, Clone)]
pub struct SqlQuery {
    pub sql: String,
    pub params: SqlParams,
    /// Row cap: default [`DEFAULT_ROW_LIMIT`], at most [`MAX_ROW_LIMIT`].
    pub limit: Option<usize>,
    pub timeout: Duration,
    /// Read physical tables too (the person's explorer, never an agent or
    /// a page): the reads are still recorded, none is refused.
    pub raw: bool,
    /// Scope to one stream — what the SQL gateway computes a
    /// `metric_grid()`'s series over (a page passes its `:stream_id`).
    pub stream: Option<i64>,
    /// Temp tables this query reads, created and filled on its connection
    /// before it runs and dropped after, on every path (the gateway's
    /// `metric_grid()` points, P4.5).
    pub temp: Vec<TempTable>,
    /// Temp views this query reads, created in order on its connection
    /// after its temp tables and dropped before them (a check's overlay:
    /// an extension's datasets and entities that aren't published, P7.C6).
    pub temp_views: Vec<TempView>,
    /// Host policy over prepared dataset lineage, before executing SQL.
    /// Never supplied by the authored query or the extension itself.
    pub dataset_policy: Option<DatasetReadPolicy>,
    /// The extension whose code wrote this query, when one did: a dataset it
    /// names that holds another extension's rows from repo files
    /// (`dataset.file_origin`) is refused unless that one shares it. `None`
    /// for the person's own reads. Set by the host, never the query.
    pub reader: Option<String>,
}

type DatasetCheck = dyn Fn(&str) -> Result<(), String> + Send + Sync;

#[derive(Clone)]
pub struct DatasetReadPolicy(std::sync::Arc<DatasetCheck>);

impl DatasetReadPolicy {
    pub fn new(check: impl Fn(&str) -> Result<(), String> + Send + Sync + 'static) -> Self {
        Self(std::sync::Arc::new(check))
    }

    /// Whether the policy lets a query read `dataset` (`v_<name>`), with
    /// the same refusal a read under it gets.
    pub fn allows(&self, dataset: &str) -> Result<(), DomainError> {
        (self.0)(dataset)
            .map_err(|reason| DomainError::Invalid(format!("dataset `{dataset}`: {reason}")))
    }
}

impl std::fmt::Debug for DatasetReadPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DatasetReadPolicy")
    }
}

/// A temp view a query reads: its name and `SELECT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TempView {
    pub name: String,
    pub sql: String,
}

/// A temp table a query reads: its name, column names (untyped — SQLite
/// keeps each value's own type) and rows.
#[derive(Debug, Clone)]
pub struct TempTable {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<SqlCell>>,
}

/// A query's parameters.
#[derive(Debug, Clone)]
pub enum SqlParams {
    /// `?1`, `?2`, … in order; exactly as many as the statement has.
    Positional(Vec<SqlCell>),
    /// `:name` → value. Every name the statement uses must be given; names
    /// it doesn't use are ignored, so a host can pass one fixed set.
    Named(Vec<(String, SqlCell)>),
}

impl SqlQuery {
    pub fn new(sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            params: SqlParams::Positional(Vec::new()),
            limit: None,
            timeout: DEFAULT_TIMEOUT,
            raw: false,
            stream: None,
            temp: Vec::new(),
            temp_views: Vec::new(),
            dataset_policy: None,
            reader: None,
        }
    }

    /// Scope to one stream (see [`SqlQuery::stream`]).
    pub fn stream(mut self, stream: Option<i64>) -> Self {
        self.stream = stream;
        self
    }

    /// Read physical tables too (see [`SqlQuery::raw`]).
    pub fn raw(mut self, raw: bool) -> Self {
        self.raw = raw;
        self
    }

    pub fn positional(mut self, params: Vec<SqlCell>) -> Self {
        self.params = SqlParams::Positional(params);
        self
    }

    pub fn named(mut self, params: Vec<(String, SqlCell)>) -> Self {
        self.params = SqlParams::Named(params);
        self
    }

    pub fn limit(mut self, limit: Option<usize>) -> Self {
        self.limit = limit;
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

/// One SQL value, serialized as a plain JSON scalar (`null`, boolean,
/// number or string) so the TS binding is `null | boolean | number |
/// string` rather than serde_json's tagged-enum shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type, schemars::JsonSchema)]
#[serde(untagged)]
pub enum SqlCell {
    Null(()),
    Bool(bool),
    Int(#[specta(type = oxplow_domain::JsNumber)] i64),
    Real(#[specta(type = oxplow_domain::JsNumber)] f64),
    Text(String),
}

impl SqlCell {
    pub(crate) fn to_sql(&self) -> rusqlite::types::Value {
        use rusqlite::types::Value;
        match self {
            SqlCell::Null(()) => Value::Null,
            SqlCell::Bool(b) => Value::Integer(i64::from(*b)),
            SqlCell::Int(i) => Value::Integer(*i),
            SqlCell::Real(f) => Value::Real(*f),
            SqlCell::Text(t) => Value::Text(t.clone()),
        }
    }
}

impl From<serde_json::Value> for SqlCell {
    fn from(v: serde_json::Value) -> Self {
        match v {
            serde_json::Value::Null => SqlCell::Null(()),
            serde_json::Value::Bool(b) => SqlCell::Bool(b),
            serde_json::Value::Number(n) => match n.as_i64() {
                Some(i) => SqlCell::Int(i),
                None => SqlCell::Real(n.as_f64().unwrap_or(0.0)),
            },
            serde_json::Value::String(s) => SqlCell::Text(s),
            other => SqlCell::Text(other.to_string()),
        }
    }
}

/// Read access to the semantic layer.
#[derive(Clone)]
pub struct SemanticLayer {
    db: Database,
}

impl SemanticLayer {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// The database this layer reads.
    pub fn database(&self) -> &Database {
        &self.db
    }

    /// Run one read-only `SELECT`/`WITH` statement.
    pub async fn run(&self, query: SqlQuery) -> Result<SqlQueryResult, DomainError> {
        crate::sql_tokens::check_single_read(&query.sql)?;
        self.db
            .call(move |conn| Ok(run_read_only(conn, &query)))
            .await?
    }

    /// [`Self::run`] with positional parameters — the short form.
    pub async fn query_sql(
        &self,
        sql: &str,
        params: Vec<SqlCell>,
        limit: Option<usize>,
    ) -> Result<SqlQueryResult, DomainError> {
        self.run(SqlQuery::new(sql).positional(params).limit(limit))
            .await
    }

    /// Check that `sql` would be accepted — a read-only `SELECT`/`WITH` that
    /// compiles against the current schema — without running it, and say
    /// what it would read. Metric, dimension and extension config use this
    /// to reject a bad SQL fragment up front.
    pub async fn check(&self, sql: &str) -> Result<Reads, DomainError> {
        self.check_with(SqlQuery::new(sql)).await
    }

    /// [`Self::check`] for a whole query: its temp tables exist while it
    /// compiles, and `raw` records rather than refuses.
    pub async fn check_with(&self, query: SqlQuery) -> Result<Reads, DomainError> {
        self.db
            .call(move |conn| Ok(check_query_on(conn, &query)))
            .await?
    }

    /// The name of every view in the database — the schema, read directly
    /// rather than through the query contract.
    /// The latest `limit` events of any of `types`, newest first — what a
    /// review dry-runs an event-triggered collector on (P8.C4).
    pub async fn recent_events(
        &self,
        types: Vec<String>,
        limit: usize,
    ) -> Result<Vec<oxplow_domain::StoredEvent>, DomainError> {
        self.db
            .read(move |conn| {
                let mut out = Vec::new();
                for t in &types {
                    // `LIKE` reads `_` as a wildcard: keep the exact type.
                    out.extend(
                        crate::event_log_store::recent_tx(conn, t, None, None, limit)?
                            .into_iter()
                            .filter(|e| &e.envelope.event_type == t),
                    );
                }
                out.sort_by_key(|e| std::cmp::Reverse(e.seq));
                out.truncate(limit);
                Ok(out)
            })
            .await
    }

    pub async fn view_names(&self) -> Result<std::collections::HashSet<String>, DomainError> {
        self.db.call_mut(|conn| view_names(conn)).await
    }

    /// Check extensions' datasets compile, without publishing them (works
    /// on a read-only database; see `datasets::check_extensions`).
    pub async fn check_extension_datasets(
        &self,
        extensions: Vec<crate::datasets::ExtensionDatasets>,
        stubs: Vec<crate::datasets::EntityStub>,
    ) -> Result<crate::datasets::CheckedDatasets, DomainError> {
        self.db.check_extension_datasets(extensions, stubs).await
    }
}

fn invalid(e: rusqlite::Error) -> DomainError {
    DomainError::Invalid(format!("query_sql: {e}"))
}

/// A query that didn't prepare. An unknown table names the published dataset
/// it most likely meant (`v_tree_facts` → `v_tree_fact`); an
/// unknown column names the columns of the datasets `sql` reads, and the
/// nearest one — so the next query can be right without a discovery query.
fn prepare_failed(conn: &rusqlite::Connection, sql: &str, e: rusqlite::Error) -> DomainError {
    let msg = e.to_string();
    let unknown_column = msg
        .strip_prefix("no such column: ")
        .and_then(|rest| rest.split_whitespace().next());
    if let Some(hint) = unknown_column.and_then(|c| column_hint(conn, sql, c)) {
        return DomainError::Invalid(format!("query_sql: {msg}; {hint}"));
    }
    let missing = msg
        .strip_prefix("no such table: ")
        .and_then(|rest| rest.split_whitespace().next())
        .map(str::to_string);
    let nearest = missing.as_deref().and_then(|name| {
        let views = view_names(conn).ok()?;
        let most = (name.len() / 4).max(2);
        views
            .iter()
            .filter(|v| v.starts_with("v_"))
            .map(|v| (edit_distance(name, v), v))
            .filter(|(d, _)| *d <= most)
            .min()
            .map(|(_, v)| v.clone())
    });
    match nearest {
        Some(v) => DomainError::Invalid(format!("query_sql: {msg}; did you mean `{v}`?")),
        None => invalid(e),
    }
}

/// For an unknown `column` (maybe `alias.name`): the nearest column of the
/// published datasets `sql` names, and each one's columns.
fn column_hint(conn: &rusqlite::Connection, sql: &str, column: &str) -> Option<String> {
    let views = view_names(conn).ok()?;
    let mut named: Vec<String> = Vec::new();
    for token in sql.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        let token = token.to_ascii_lowercase();
        if token.starts_with("v_") && views.contains(&token) && !named.contains(&token) {
            named.push(token);
        }
    }
    let columns: Vec<(String, Vec<String>)> = named
        .into_iter()
        .filter_map(|v| {
            let stmt = conn
                .prepare(&format!("SELECT * FROM \"{v}\" LIMIT 0"))
                .ok()?;
            let cols = stmt.column_names().map(str::to_string).collect();
            Some((v, cols))
        })
        .collect();
    if columns.is_empty() {
        return None;
    }
    let wanted = column.rsplit('.').next().unwrap_or(column);
    let nearest = nearest_column(wanted, columns.iter().flat_map(|(_, cols)| cols));
    let lists: Vec<String> = columns
        .iter()
        .map(|(v, cols)| format!("{v} has: {}", cols.join(", ")))
        .collect();
    Some(match nearest {
        Some(c) => format!("did you mean `{c}`? {}", lists.join("; ")),
        None => lists.join("; "),
    })
}

/// The one of `columns` that `wanted` most likely means: a typo of it, else
/// one that is `wanted` with a word more or less (`id` for `native_id`,
/// `task_uri` for `uri`), else the nearest by letters.
fn nearest_column<'a>(wanted: &str, columns: impl Iterator<Item = &'a String>) -> Option<&'a str> {
    let most = (wanted.len() / 3).max(2);
    columns
        .filter_map(|c| {
            let letters = edit_distance(wanted, c);
            let kind = if letters <= 1 {
                0
            } else if has_word_more(wanted, c) || has_word_more(c, wanted) {
                1
            } else if letters <= most && letters < wanted.len() {
                2
            } else {
                return None;
            };
            Some((kind, letters, c))
        })
        .min()
        .map(|(_, _, c)| c.as_str())
}

/// Whether `long` is `short` with words before or after it (`parent_uri` for
/// `uri` and for `parent`).
fn has_word_more(long: &str, short: &str) -> bool {
    long.strip_suffix(short).is_some_and(|l| l.ends_with('_'))
        || long.strip_prefix(short).is_some_and(|l| l.starts_with('_'))
}

/// Levenshtein distance between `a` and `b`, by characters.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != *cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

fn read_only_only() -> DomainError {
    DomainError::Invalid("query_sql accepts read-only statements only".into())
}

/// Bind `params` to the prepared statement, by the statement's own
/// parameter list: a positional count must match, and a `:name` the
/// statement uses must be given.
fn bind(stmt: &mut rusqlite::Statement<'_>, params: &SqlParams) -> Result<(), DomainError> {
    let count = stmt.parameter_count();
    match params {
        SqlParams::Positional(vals) => {
            if vals.len() != count {
                return Err(DomainError::Invalid(format!(
                    "query_sql: the statement takes {count} parameter(s), {} given",
                    vals.len()
                )));
            }
            for (i, v) in vals.iter().enumerate() {
                stmt.raw_bind_parameter(i + 1, v.to_sql())
                    .map_err(invalid)?;
            }
        }
        SqlParams::Named(vals) => {
            for i in 1..=count {
                let Some(name) = stmt.parameter_name(i).map(str::to_string) else {
                    return Err(DomainError::Invalid(format!(
                        "query_sql: parameter {i} is positional; this query binds by name"
                    )));
                };
                let bare = name.trim_start_matches([':', '@', '$']);
                let Some((_, v)) = vals.iter().find(|(n, _)| n == bare) else {
                    return Err(DomainError::Invalid(format!(
                        "query_sql: no value for {name}"
                    )));
                };
                stmt.raw_bind_parameter(i, v.to_sql()).map_err(invalid)?;
            }
        }
    }
    Ok(())
}

/// The names (lowercased) of the CTEs the stored views define, main and
/// temp: a read whose accessor is one is a view's own.
fn view_cte_names(
    conn: &rusqlite::Connection,
) -> Result<std::collections::BTreeSet<String>, DomainError> {
    let mut out = std::collections::BTreeSet::new();
    let mut st = conn
        .prepare(
            "SELECT sql FROM sqlite_master WHERE type = 'view' AND sql IS NOT NULL
             UNION ALL
             SELECT sql FROM sqlite_temp_master WHERE type = 'view' AND sql IS NOT NULL",
        )
        .map_err(crate::database::map_sql_err)?;
    let rows = st
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(crate::database::map_sql_err)?;
    for row in rows {
        out.extend(
            view_ctes_of(&row.map_err(crate::database::map_sql_err)?)?
                .iter()
                .cloned(),
        );
    }
    Ok(out)
}

/// The CTE names one view's text defines. Every read session asks for
/// every view's, so each text is tokenized once per process: the names
/// depend on the text alone, and a changed view is a new text.
fn view_ctes_of(
    sql: &str,
) -> Result<std::sync::Arc<std::collections::BTreeSet<String>>, DomainError> {
    type Memo =
        std::collections::HashMap<String, std::sync::Arc<std::collections::BTreeSet<String>>>;
    /// Past this many texts (views replaced over a long run) it starts over.
    const MAX_TEXTS: usize = 4096;
    static MEMO: std::sync::LazyLock<std::sync::Mutex<Memo>> =
        std::sync::LazyLock::new(Default::default);
    if let Some(hit) = MEMO.lock().unwrap_or_else(|e| e.into_inner()).get(sql) {
        return Ok(hit.clone());
    }
    let names = std::sync::Arc::new(crate::sql_tokens::cte_names(sql)?);
    let mut memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
    if memo.len() >= MAX_TEXTS {
        memo.clear();
    }
    Ok(memo.entry(sql.to_string()).or_insert(names).clone())
}

/// Every view in the database, main and temp, named bare — as SQLite
/// reports it wherever it appears (as an accessor too).
fn view_names(
    conn: &rusqlite::Connection,
) -> Result<std::collections::HashSet<String>, DomainError> {
    Ok(schema_names(conn, "view")?
        .into_iter()
        .map(|n| n.strip_prefix("temp.").map_or(n.clone(), str::to_string))
        .collect())
}

/// Table → the datasets whose view reads it (`dataset_input`, sources; a
/// materialized dataset's own table → that dataset), the table's own dataset
/// (`v_<table>`) first, then by name. Empty before the registry
/// exists.
fn source_readers(
    conn: &rusqlite::Connection,
) -> Result<std::collections::HashMap<String, Vec<String>>, DomainError> {
    let mut out: std::collections::HashMap<String, Vec<String>> = Default::default();
    let has: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'dataset_input')",
            [],
            |r| r.get(0),
        )
        .map_err(crate::database::map_sql_err)?;
    if !has {
        return Ok(out);
    }
    let materialized: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('dataset') WHERE name = 'materialize')",
            [],
            |r| r.get(0),
        )
        .map_err(crate::database::map_sql_err)?;
    let mut st = conn
        .prepare(if materialized {
            "SELECT input, view FROM dataset_input WHERE kind = 'source'
             UNION ALL
             SELECT 'm_' || view, view FROM dataset WHERE materialize IS NOT NULL
             ORDER BY 2"
        } else {
            "SELECT input, view FROM dataset_input WHERE kind = 'source' ORDER BY view"
        })
        .map_err(crate::database::map_sql_err)?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(crate::database::map_sql_err)?;
    for row in rows {
        let (table, view) = row.map_err(crate::database::map_sql_err)?;
        out.entry(table).or_default().push(view);
    }
    for (table, views) in out.iter_mut() {
        let own = format!("v_{table}");
        views.sort_by_key(|v| *v != own);
    }
    Ok(out)
}

/// Every name of `kind` (`table` or `view`) in main and temp; a temp
/// one as `temp.<name>`.
fn schema_names(
    conn: &rusqlite::Connection,
    kind: &str,
) -> Result<std::collections::HashSet<String>, DomainError> {
    let mut st = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = ?1
             UNION ALL SELECT 'temp.' || name FROM sqlite_temp_master WHERE type = ?1",
        )
        .map_err(crate::database::map_sql_err)?;
    let names = st
        .query_map([kind], |r| r.get::<_, String>(0))
        .map_err(crate::database::map_sql_err)?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()
        .map_err(crate::database::map_sql_err)?;
    Ok(names)
}

/// What the authorizer saw while a statement was prepared.
#[derive(Default)]
struct Seen {
    /// `(table, column, reached through a view?)`, as reported.
    reads: Vec<(String, String, Option<String>)>,
    /// What the authorizer refused, in words.
    denied: Vec<Denied>,
}

enum Denied {
    /// A physical table read by the query's own SQL.
    Table(String),
    /// Anything but a read (`ATTACH`, a pragma, …).
    Action(String),
}

/// What the authorizer does with what it sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// The read contract (P4.3): the query's own SQL reads only datasets
    /// (views) and temp tables; a view reads what it reads.
    Enforce,
    /// Record every read, refuse none (the explorer's raw mode; a dataset's
    /// compile, which reads tables through `source()`).
    Record,
}

/// One read on a pooled connection: the authorizer installed (recording
/// every read) and, once asked, `PRAGMA query_only`. Dropping it — on
/// every path, an error or a panic included — clears both, so the next
/// user of the connection gets it back as it was.
pub(crate) struct ReadSession<'c> {
    conn: &'c rusqlite::Connection,
    /// The recording authorizer's policy on `conn` (`crate::authorizer`):
    /// in force until the session drops.
    policy: Option<crate::authorizer::Policy>,
    seen: std::sync::Arc<std::sync::Mutex<Seen>>,
    /// Every view in the database, to tell a dataset read from a table read.
    views: std::collections::HashSet<String>,
    /// Every stored table (and the schema tables), to tell a table read
    /// from a table-valued function's (`json_each`).
    tables: std::collections::HashSet<String>,
    /// Table → the datasets that read it, to point a refused read at them.
    readers: std::collections::HashMap<String, Vec<String>>,
    /// The statement's own CTEs (lowercased): a read in one of them is
    /// the statement's; in any other view or CTE, a view's.
    own_ctes: std::collections::BTreeSet<String>,
    /// The CTEs the stored views define (lowercased): with the views, the
    /// only accessors that are inside a view.
    view_ctes: std::collections::BTreeSet<String>,
    /// The connection's value-length limit before [`Self::query_only`] lowered it.
    length_before: std::cell::Cell<Option<i32>>,
}

impl<'c> ReadSession<'c> {
    /// Watch the reads of `sql` (about to be prepared on `conn`).
    pub(crate) fn open(
        conn: &'c rusqlite::Connection,
        access: Access,
        sql: &str,
    ) -> Result<Self, DomainError> {
        let views = view_names(conn)?;
        // A read's accessor is the view or CTE it happened in. Any accessor
        // but one of the statement's own CTEs is inside a view — a view's
        // own CTEs included — so a dataset built on CTEs reads, while the
        // statement's own reads stay checked. (A statement CTE sharing a
        // name with a view's refuses more, never less.)
        let own_ctes = crate::sql_tokens::cte_names(sql)?;
        let view_ctes = view_cte_names(conn)?;
        let mut tables = schema_names(conn, "table")?;
        tables.extend(
            [
                "sqlite_master",
                "sqlite_schema",
                "temp.sqlite_master",
                "temp.sqlite_schema",
                "sqlite_temp_master",
                "sqlite_temp_schema",
                "temp.sqlite_temp_master",
                "temp.sqlite_temp_schema",
            ]
            .map(String::from),
        );
        let readers = source_readers(conn)?;
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Seen::default()));
        let sink = seen.clone();
        let tables_c = tables.clone();
        let views_c = views.clone();
        let own_c = own_ctes.clone();
        let view_ctes_c = view_ctes.clone();
        let views_lc: std::collections::HashSet<String> =
            views.iter().map(|v| v.to_lowercase()).collect();
        // Tables read inside a view so far (SQLite reports a view's own
        // reads before a `count(*)`'s empty-column read of its base table).
        let mut under: std::collections::HashSet<String> = std::collections::HashSet::new();
        let policy = crate::authorizer::Policy::set(
            conn,
            move |ctx: rusqlite::hooks::AuthContext<'_>| -> rusqlite::hooks::Authorization {
                use rusqlite::hooks::{AuthAction as A, Authorization};
                let mut seen = sink.lock().unwrap_or_else(|e| e.into_inner());
                match ctx.action {
                    A::Read {
                        table_name,
                        column_name,
                    } => {
                        // A temp view (a check's overlay) is the view of its
                        // name, as the accessors that name it say; only a
                        // temp table keeps its `temp.` qualifier.
                        let table = match ctx.database_name {
                            Some("temp") if !views_c.contains(table_name) => {
                                format!("temp.{table_name}")
                            }
                            _ => table_name.to_string(),
                        };
                        // An accessor is inside a view only when it is a view
                        // or a CTE a view defines: any other (a CTE name the
                        // statement spelled in a way the tokenizer missed)
                        // is the statement's own, and fails closed.
                        let in_view = ctx.accessor.is_some_and(|a| {
                            let a = a.to_lowercase();
                            !own_c.contains(&a)
                                && (views_lc.contains(&a) || view_ctes_c.contains(&a))
                        });
                        if in_view {
                            under.insert(table.clone());
                        }
                        let own_table_read = !in_view
                            && tables_c.contains(&table)
                            && (!table.starts_with("temp.") || table.starts_with("temp.sqlite_"))
                            && !(column_name.is_empty() && under.contains(&table));
                        seen.reads.push((
                            table.clone(),
                            column_name.to_string(),
                            ctx.accessor.map(str::to_string),
                        ));
                        if access == Access::Enforce && own_table_read {
                            seen.denied.push(Denied::Table(table));
                            return Authorization::Deny;
                        }
                        Authorization::Allow
                    }
                    A::Select | A::Function { .. } | A::Recursive => Authorization::Allow,
                    A::Pragma { pragma_name, .. }
                        if pragma_name.eq_ignore_ascii_case("query_only") =>
                    {
                        Authorization::Allow
                    }
                    other if access == Access::Enforce => {
                        seen.denied.push(Denied::Action(format!("{other:?}")));
                        Authorization::Deny
                    }
                    _ => Authorization::Allow,
                }
            },
        )
        .map_err(crate::database::map_sql_err)?;
        Ok(Self {
            conn,
            policy: Some(policy),
            seen,
            views,
            tables,
            readers,
            own_ctes,
            view_ctes,
            length_before: std::cell::Cell::new(None),
        })
    }

    /// Whether a read with this accessor happened inside a view: the
    /// accessor is a view, or a CTE the statement didn't define (a view's
    /// own CTE).
    fn nested(&self, accessor: &Option<String>) -> bool {
        accessor.as_ref().is_some_and(|a| {
            let a = a.to_lowercase();
            !self.own_ctes.contains(&a)
                && (self.views.iter().any(|v| v.eq_ignore_ascii_case(&a))
                    || self.view_ctes.contains(&a))
        })
    }

    /// Why a statement didn't prepare: the authorizer's refusal, or the
    /// error itself — read once the session has ended, so naming the dataset
    /// it most likely meant can read the schema.
    fn failed(self, conn: &rusqlite::Connection, sql: &str, e: rusqlite::Error) -> DomainError {
        let refused = self.refusal();
        drop(self);
        refused.unwrap_or_else(|| prepare_failed(conn, sql, e))
    }

    /// Why the authorizer refused the statement, if it did: the read
    /// contract in words, pointing a table at the datasets that read it.
    fn refusal(&self) -> Option<DomainError> {
        let seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let first = seen.denied.first()?;
        Some(DomainError::Invalid(match first {
            Denied::Table(table) => {
                let hint = match self.readers.get(table) {
                    Some(views) if !views.is_empty() => format!("read {}", views.join(" or ")),
                    _ => "read a published dataset (see `v_dataset`)".to_string(),
                };
                format!("query_sql: `{table}` is a physical table, not a published dataset; {hint}")
            }
            Denied::Action(action) => {
                format!("query_sql: only reads of published datasets are allowed, not {action}")
            }
        }))
    }

    /// Refuse writes on this connection until the session ends.
    fn query_only(&self) -> Result<(), DomainError> {
        // One value (a string, a blob) can't outgrow the read limit; the
        // connection's own limit comes back when the session drops.
        self.length_before.set(Some(
            self.conn
                .set_limit(
                    rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH,
                    MAX_VALUE_BYTES,
                )
                .map_err(crate::database::map_sql_err)?,
        ));
        self.conn
            .execute_batch("PRAGMA query_only = ON")
            .map_err(crate::database::map_sql_err)
    }

    /// The reads so far, classified. A read of a view, or by one, is a
    /// dataset read; a read whose accessor is a view happened inside it; anything
    /// else is the query's own SQL (a CTE's name can be the accessor too).
    /// SQLite reports `count(*)` over a view as an empty-column read of
    /// the view's base table at top level — that one belongs to the view.
    fn reads(&self) -> Reads {
        let seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let mut datasets = std::collections::BTreeSet::new();
        let mut under = std::collections::HashSet::new();
        for (table, _, accessor) in &seen.reads {
            if self.views.contains(table) {
                datasets.insert(table.clone());
            }
            // A view that read something was read (`count(*)` over a view
            // reports only its base table's reads, with the view as
            // accessor).
            if let Some(view) = accessor.as_ref().filter(|a| self.views.contains(*a)) {
                datasets.insert(view.clone());
            }
            if self.nested(accessor) {
                under.insert(table.clone());
            }
        }
        let tables = seen
            .reads
            .iter()
            .filter(|(table, column, accessor)| {
                self.tables.contains(table)
                    && !self.nested(accessor)
                    && !(column.is_empty() && under.contains(table))
            })
            .map(|(table, _, _)| table.clone())
            .collect::<std::collections::BTreeSet<_>>();
        Reads {
            datasets: datasets.into_iter().collect(),
            tables: tables.into_iter().collect(),
            measures: Vec::new(),
            measure_scoped: Vec::new(),
            keyed: Vec::new(),
        }
    }

    /// What the statement read itself, not through a view: `(views,
    /// tables)` — a dataset's derived inputs. A view is direct when it was
    /// read at top level, or read something (`count(*)`) without any read
    /// placing it inside another view.
    pub(crate) fn direct_inputs(
        &self,
    ) -> (
        std::collections::BTreeSet<String>,
        std::collections::BTreeSet<String>,
    ) {
        let seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let is_view = |a: &Option<String>| self.nested(a);
        let mut views = std::collections::BTreeSet::new();
        let mut nested = std::collections::HashSet::new();
        let mut under = std::collections::HashSet::new();
        for (table, _, accessor) in &seen.reads {
            if is_view(accessor) {
                under.insert(table.clone());
                if self.views.contains(table) {
                    nested.insert(table.clone());
                }
            }
        }
        for (table, _, accessor) in &seen.reads {
            if self.views.contains(table) && !is_view(accessor) {
                views.insert(table.clone());
            }
            if let Some(v) = accessor.as_ref().filter(|a| self.views.contains(*a)) {
                if !nested.contains(v) {
                    views.insert(v.clone());
                }
            }
        }
        let tables = seen
            .reads
            .iter()
            .filter(|(table, column, accessor)| {
                self.tables.contains(table)
                    && !is_view(accessor)
                    && !(column.is_empty() && under.contains(table))
            })
            .map(|(table, _, _)| table.clone())
            .collect();
        (views, tables)
    }
}

impl Drop for ReadSession<'_> {
    fn drop(&mut self) {
        drop(self.policy.take());
        if let Some(before) = self.length_before.get() {
            let _ = self
                .conn
                .set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH, before);
        }
        if let Err(e) = self.conn.execute_batch("PRAGMA query_only = OFF") {
            tracing::error!(error = %e, "query_sql: could not restore a pooled connection to writable");
        }
    }
}

fn cell(v: rusqlite::types::ValueRef<'_>) -> SqlCell {
    use rusqlite::types::ValueRef;
    match v {
        ValueRef::Null => SqlCell::Null(()),
        ValueRef::Integer(i) => SqlCell::Int(i),
        ValueRef::Real(f) => SqlCell::Real(f),
        ValueRef::Text(t) => SqlCell::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => SqlCell::Text(format!("<blob {} bytes>", b.len())),
    }
}

/// A query's temp views on its connection, dropped (last first) with this
/// guard.
struct TempViews<'c> {
    conn: &'c rusqlite::Connection,
    names: Vec<String>,
}

impl<'c> TempViews<'c> {
    fn create(conn: &'c rusqlite::Connection, views: &[TempView]) -> Result<Self, DomainError> {
        let mut guard = Self {
            conn,
            names: Vec::new(),
        };
        for v in views {
            conn.execute_batch(&format!(
                "CREATE TEMP VIEW \"{}\" AS {}",
                v.name.replace('"', "\"\""),
                v.sql
            ))
            .map_err(|e| DomainError::Invalid(format!("query_sql: `{}`: {e}", v.name)))?;
            guard.names.push(v.name.clone());
        }
        Ok(guard)
    }
}

impl Drop for TempViews<'_> {
    fn drop(&mut self) {
        for name in self.names.iter().rev() {
            let sql = format!("DROP VIEW IF EXISTS temp.\"{}\"", name.replace('"', "\"\""));
            if let Err(e) = self.conn.execute_batch(&sql) {
                tracing::error!(error = %e, "query_sql: could not drop a temp view");
            }
        }
    }
}

/// A query's temp tables on its connection, dropped with this guard.
struct TempTables<'c> {
    conn: &'c rusqlite::Connection,
    names: Vec<String>,
}

impl<'c> TempTables<'c> {
    fn create(conn: &'c rusqlite::Connection, tables: &[TempTable]) -> Result<Self, DomainError> {
        let quote = |n: &str| format!("\"{}\"", n.replace('"', "\"\""));
        let mut guard = Self {
            conn,
            names: Vec::new(),
        };
        for t in tables {
            let cols: Vec<String> = t.columns.iter().map(|c| quote(c)).collect();
            conn.execute_batch(&format!(
                "CREATE TEMP TABLE {} ({})",
                quote(&t.name),
                cols.join(", ")
            ))
            .map_err(crate::database::map_sql_err)?;
            guard.names.push(t.name.clone());
            let marks = vec!["?"; t.columns.len()].join(", ");
            let mut insert = conn
                .prepare(&format!(
                    "INSERT INTO temp.{} VALUES ({marks})",
                    quote(&t.name)
                ))
                .map_err(crate::database::map_sql_err)?;
            for row in &t.rows {
                let vals: Vec<rusqlite::types::Value> = row.iter().map(SqlCell::to_sql).collect();
                insert
                    .execute(rusqlite::params_from_iter(vals))
                    .map_err(crate::database::map_sql_err)?;
            }
        }
        Ok(guard)
    }
}

impl Drop for TempTables<'_> {
    fn drop(&mut self) {
        for name in &self.names {
            let sql = format!(
                "DROP TABLE IF EXISTS temp.\"{}\"",
                name.replace('"', "\"\"")
            );
            if let Err(e) = self.conn.execute_batch(&sql) {
                tracing::error!(error = %e, "query_sql: could not drop a temp table");
            }
        }
    }
}

/// Prepare under the recording authorizer, then execute under `PRAGMA
/// query_only` with an interrupt timer. The [`ReadSession`] restores the
/// pooled connection on every path.
fn run_read_only(
    conn: &rusqlite::Connection,
    query: &SqlQuery,
) -> Result<SqlQueryResult, DomainError> {
    let cap = query
        .limit
        .unwrap_or(DEFAULT_ROW_LIMIT)
        .clamp(1, MAX_ROW_LIMIT);
    let timeout = query.timeout;
    // Temp tables first — creating them is a write — then the read
    // session; locals drop in reverse, so the session ends before they go.
    let _temp = TempTables::create(conn, &query.temp)?;
    let _views = TempViews::create(conn, &query.temp_views)?;
    let access = if query.raw {
        Access::Record
    } else {
        Access::Enforce
    };
    let dependencies = if query.dataset_policy.is_some() {
        dataset_dependencies(conn)?
    } else {
        Default::default()
    };
    let file_rows = match &query.reader {
        Some(_) => file_derived(conn)?,
        None => Default::default(),
    };
    let session = ReadSession::open(conn, access, &query.sql)?;
    // `read_measure()` may run while the statement is prepared or run.
    let _measure_reads = crate::sql_functions::MeasureReads::begin();
    let mut stmt = match conn.prepare(&query.sql) {
        Ok(stmt) => stmt,
        Err(e) => return Err(session.failed(conn, &query.sql, e)),
    };
    if !stmt.readonly() {
        return Err(read_only_only());
    }
    let reads = session.reads();
    if let Some(policy) = &query.dataset_policy {
        check_dataset_policy(&reads, policy, &dependencies)?;
    }
    if let Some(reader) = &query.reader {
        check_file_reads(&query.sql, &reads, reader, &file_rows)?;
    }
    bind(&mut stmt, &query.params)?;
    session.query_only()?;

    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let interrupt = conn.get_interrupt_handle();
    let timer = std::thread::spawn(move || {
        if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = done_rx.recv_timeout(timeout) {
            interrupt.interrupt();
        }
    });

    let result = (|| {
        let columns: Vec<String> = stmt.column_names().map(str::to_string).collect();
        let mut rows_out = Vec::new();
        let mut truncated = false;
        let mut rows = stmt.raw_query();
        while let Some(row) = rows.next()? {
            if rows_out.len() == cap {
                truncated = true;
                break;
            }
            let mut vals = Vec::with_capacity(columns.len());
            for i in 0..columns.len() {
                vals.push(cell(row.get_ref(i)?));
            }
            rows_out.push(vals);
        }
        Ok::<_, rusqlite::Error>(SqlQueryResult {
            columns,
            rows: rows_out,
            truncated,
            reads,
            freshness: Vec::new(),
            generation: None,
            coverage: Vec::new(),
            notes: Vec::new(),
        })
    })();

    drop(done_tx);
    let _ = timer.join();
    drop(stmt);
    drop(session);
    let result = result.map(|mut out| {
        let mut named = _measure_reads.take();
        // A literal key counts even when SQLite never evaluated the call
        // (a table it filters was empty).
        named.extend(crate::sql_functions::literal_measure_reads(&query.sql));
        named.sort();
        named.dedup();
        if !named.is_empty() {
            out.reads.measure_scoped = out
                .reads
                .datasets
                .iter()
                .filter(|d| crate::sql_functions::MEASURE_SCOPED.contains(&d.as_str()))
                .cloned()
                .collect();
            out.reads.measures = named;
        }
        out
    });

    result.map_err(|e| match e {
        rusqlite::Error::SqliteFailure(f, _)
            if f.code == rusqlite::ErrorCode::OperationInterrupted =>
        {
            DomainError::Invalid(format!("query_sql: timed out after {timeout:?}"))
        }
        other => invalid(other),
    })
}

/// [`SemanticLayer::check_with`] on `conn` — for a command's handler,
/// which checks an agent's SQL inside its own transaction: a single
/// read-only `SELECT`/`WITH` over the published datasets (the `query_sql`
/// authorizer), compiled but not run. What it would read.
pub fn check_query_on(conn: &rusqlite::Connection, query: &SqlQuery) -> Result<Reads, DomainError> {
    crate::sql_tokens::check_single_read(&query.sql)?;
    let _temp = TempTables::create(conn, &query.temp)?;
    let _views = TempViews::create(conn, &query.temp_views)?;
    let access = if query.raw {
        Access::Record
    } else {
        Access::Enforce
    };
    let dependencies = if query.dataset_policy.is_some() {
        dataset_dependencies(conn)?
    } else {
        Default::default()
    };
    let file_rows = match &query.reader {
        Some(_) => file_derived(conn)?,
        None => Default::default(),
    };
    let session = ReadSession::open(conn, access, &query.sql)?;
    {
        let stmt = match conn.prepare(&query.sql) {
            Ok(stmt) => stmt,
            Err(e) => return Err(session.failed(conn, &query.sql, e)),
        };
        if !stmt.readonly() {
            return Err(read_only_only());
        }
    }
    let reads = session.reads();
    drop(session);
    if let Some(policy) = &query.dataset_policy {
        check_dataset_policy(&reads, policy, &dependencies)?;
    }
    if let Some(reader) = &query.reader {
        check_file_reads(&query.sql, &reads, reader, &file_rows)?;
    }
    Ok(reads)
}

/// The file-derived datasets, each with the extension that read the files
/// and whether it shares it: read before installing the authorizer.
fn file_derived(
    conn: &rusqlite::Connection,
) -> Result<std::collections::HashMap<String, (String, bool)>, DomainError> {
    let has_column: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('dataset') WHERE name = 'file_origin')",
            [],
            |row| row.get(0),
        )
        .map_err(crate::database::map_sql_err)?;
    if !has_column {
        return Ok(Default::default());
    }
    let mut statement = conn
        .prepare_cached(
            "SELECT view, file_origin, shared FROM dataset WHERE file_origin IS NOT NULL",
        )
        .map_err(crate::database::map_sql_err)?;
    let rows = statement
        .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))
        .map_err(crate::database::map_sql_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(crate::database::map_sql_err)?;
    Ok(rows)
}

/// `reader`'s query may name another extension's file-derived dataset only
/// when that one shares it. Only what the query names itself: what a view
/// it names reads was settled when that view compiled (a `ref()` across
/// extensions is checked there), so a shared dataset covers what it reads.
fn check_file_reads(
    sql: &str,
    reads: &Reads,
    reader: &str,
    file_rows: &std::collections::HashMap<String, (String, bool)>,
) -> Result<(), DomainError> {
    if file_rows.is_empty() {
        return Ok(());
    }
    let named = crate::sql_tokens::names(sql)?;
    for dataset in reads
        .datasets
        .iter()
        .filter(|d| named.contains(&d.to_lowercase()))
    {
        if let Some((origin, shared)) = file_rows.get(dataset) {
            if origin != reader && !shared {
                return Err(DomainError::Invalid(crate::datasets::file_derived_refusal(
                    dataset, origin,
                )));
            }
        }
    }
    Ok(())
}

/// Read registry lineage before installing the authorizer. The connection
/// is exclusively borrowed throughout preparation, policy and execution.
fn dataset_dependencies(
    conn: &rusqlite::Connection,
) -> Result<std::collections::BTreeMap<String, Vec<String>>, DomainError> {
    let has_registry: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'dataset_input')",
            [],
            |row| row.get(0),
        )
        .map_err(crate::database::map_sql_err)?;
    let mut dependencies: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    if has_registry {
        let mut statement = conn
            .prepare("SELECT view, input FROM dataset_input WHERE kind = 'ref'")
            .map_err(crate::database::map_sql_err)?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(crate::database::map_sql_err)?;
        for row in rows {
            let (view, input) = row.map_err(crate::database::map_sql_err)?;
            dependencies.entry(view).or_default().push(input);
        }
    }
    Ok(dependencies)
}

/// Materializing a public dataset must not hide its referenced datasets.
fn check_dataset_policy(
    reads: &Reads,
    policy: &DatasetReadPolicy,
    dependencies: &std::collections::BTreeMap<String, Vec<String>>,
) -> Result<(), DomainError> {
    let mut pending = reads.datasets.clone();
    let mut checked = std::collections::BTreeSet::new();
    while let Some(dataset) = pending.pop() {
        if !checked.insert(dataset.clone()) {
            continue;
        }
        (policy.0)(&dataset)
            .map_err(|reason| DomainError::Invalid(format!("dataset `{dataset}`: {reason}")))?;
        if let Some(inputs) = dependencies.get(&dataset) {
            pending.extend(inputs.iter().cloned());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// A read at a glob is reached by a change at any path the glob keeps,
    /// one not yet there included, and by none other.
    #[test]
    fn a_read_at_a_glob_is_reached_by_a_path_it_keeps() {
        let read = Reads {
            datasets: vec!["v_snapshot_file".into()],
            keyed: vec![KeyedRead {
                dataset: "v_snapshot_file".into(),
                column: "path".into(),
                keys: Vec::new(),
                globs: vec!["src/**/*.rs".into()],
            }],
            ..Reads::default()
        };
        let at = |paths: &[&str]| {
            read.reached_by(
                &[],
                &[KeyedChange {
                    dataset: "v_snapshot_file".into(),
                    column: "path".into(),
                    keys: paths.iter().map(|p| p.to_string()).collect(),
                }],
            )
        };
        assert!(at(&["src/a/b.rs"]));
        assert!(at(&["README.md", "src/x.rs"]));
        assert!(!at(&["README.md", "src/a/b.txt"]));
        assert!(!at(&["docs/src/x.rs"]));
        let both = Reads::union(&[read.clone(), read]);
        assert_eq!(both.keyed[0].globs, ["src/**/*.rs"]);
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn json_rows_name_each_cell_by_its_column() {
        let result = SqlQueryResult {
            columns: vec![
                "n".into(),
                "a".into(),
                "a".into(),
                "r".into(),
                "t".into(),
                "b".into(),
            ],
            rows: vec![
                vec![
                    SqlCell::Null(()),
                    SqlCell::Int(1),
                    SqlCell::Int(2),
                    SqlCell::Real(1.5),
                    SqlCell::Text("x".into()),
                    SqlCell::Bool(true),
                ],
                vec![SqlCell::Int(7)],
            ],
            ..Default::default()
        };
        let rows = result.json_rows();
        assert_eq!(rows.len(), 2);
        // A repeated column name: the later cell wins.
        assert_eq!(
            serde_json::Value::Object(rows[0].clone()),
            json!({"n": null, "a": 2, "r": 1.5, "t": "x", "b": true})
        );
        // A short row names only the cells it has.
        assert_eq!(serde_json::Value::Object(rows[1].clone()), json!({"n": 7}));
        assert!(SqlQueryResult::default().json_rows().is_empty());
    }

    async fn seeded() -> (Database, SemanticLayer) {
        let db = Database::in_memory();
        db.call(|c| {
            c.execute_batch(
                "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
                   VALUES (1, 'primary', 'oxplow', 'main', 'refs/heads/main', 'local', '/tmp/x', '2026-01-01', '2026-01-01');
                 INSERT INTO threads (id, stream_id, title, created_at, updated_at)
                   VALUES (1, 1, 'Thread', '2026-01-01', '2026-01-01');
                 INSERT INTO threads (id, stream_id, title, mark, created_at, updated_at)
                   VALUES (2, 1, 'Live item', 'amber', '2026-01-01', '2026-01-01');",
            )
        })
        .await
        .unwrap();
        let sl = SemanticLayer::new(db.clone());
        (db, sl)
    }

    #[tokio::test]
    async fn test_runs_and_their_cases_read_from_the_run_capture() {
        let (db, sl) = seeded().await;
        let payload = json!({"kind": "test-detail", "payload": {
            "command": "bun run test:collect", "exitCode": 1, "durationMs": 4200,
            "passed": 1, "failed": 1, "skipped": 1, "total": 3,
            "suites": [{"name": "app", "cases": [
                {"classname": "a::tests", "name": "ok", "status": "passed", "timeMs": 12},
                {"classname": "a::tests", "name": "bad", "status": "failed", "message": "assertion failed\nat src/a.rs:3"},
                {"classname": "b", "name": "later", "status": "skipped"}
            ]}]
        }})
        .to_string();
        let counts_only = json!({"kind": "test-detail", "payload": {
            "command": "cargo test", "passed": 5, "failed": 0, "total": 5
        }})
        .to_string();
        db.call(move |c| {
            c.execute_batch(
                "INSERT INTO agent_turn (id, thread_id, prompt, started_at) VALUES
                   (7, 1, 'p', '2026-01-01'), (8, 1, 'q', '2026-01-01');
                 INSERT INTO metric_capture (id, stream_id, turn_id, producer, provenance, source, captured_at)
                   VALUES (40, 1, 7, 'coverage', 'observed', 'hook', '2026-01-01T00:00:00Z');",
            )?;
            c.execute(
                "INSERT INTO metric_capture (id, stream_id, thread_id, turn_id, producer, provenance, source, captured_at, detail_json)
                 VALUES (41, 1, 1, 7, 'tests', 'observed', 'hook', '2026-01-02T00:00:00Z', ?1),
                        (42, 1, 1, 8, 'test-run', 'asserted', 'mcp', '2026-01-03T00:00:00Z', ?2)",
                [&payload, &counts_only],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let rows = |sql: &'static str| {
            let sl = sl.clone();
            async move {
                serde_json::to_value(sl.query_sql(sql, vec![], None).await.unwrap().rows).unwrap()
            }
        };
        assert_eq!(
            rows("SELECT id, stream_id, thread_id, turn_id, command, exit_code, passed, failed, skipped, total, duration_ms, provenance FROM v_test_run ORDER BY id").await,
            json!([
                [41, 1, 1, 7, "bun run test:collect", 1, 1, 1, 1, 3, 4200, "observed"],
                [42, 1, 1, 8, "cargo test", null, 5, 0, null, 5, null, "asserted"]
            ])
        );
        assert_eq!(
            rows("SELECT run_id, suite, classname, name, status, time_ms, message FROM v_test_case ORDER BY name").await,
            json!([
                [41, "app", "a::tests", "bad", "failed", null, "assertion failed\nat src/a.rs:3"],
                [41, "app", "b", "later", "skipped", null, null],
                [41, "app", "a::tests", "ok", "passed", 12, null]
            ])
        );
    }

    #[tokio::test]
    async fn check_sql_compiles_without_running_and_refuses_writes() {
        let (_db, sl) = seeded().await;
        sl.check("SELECT count(*) FROM v_thread e WHERE e.mark = 'red'")
            .await
            .unwrap();
        let err = |sql: &'static str| {
            let sl = sl.clone();
            async move { sl.check(sql).await.unwrap_err().to_string() }
        };
        let unknown = err("SELECT nope FROM v_thread").await;
        assert!(unknown.contains("no such column"), "{unknown}");
        // It names the dataset's columns, so the next query can be right.
        assert!(unknown.contains("v_thread has: "), "{unknown}");
        assert!(unknown.contains("title"), "{unknown}");
        // And the nearest one, when a column is close to one it has.
        let close = err("SELECT e.titel FROM v_thread e").await;
        assert!(close.contains("did you mean `title`?"), "{close}");
        assert!(err("DELETE FROM threads").await.contains("SELECT"));
    }

    /// The column meant is often the one asked for with a word more or
    /// less, which no count of changed letters finds.
    #[test]
    fn the_nearest_column_is_a_typo_then_one_with_a_word_more_or_less() {
        let task = ["uri", "native_id", "title", "state", "parent_uri"];
        let comment = ["id", "uri", "body", "author"];
        for (wanted, columns, nearest) in [
            ("id", &task[..], Some("native_id")),
            ("parent", &task[..], Some("parent_uri")),
            ("titel", &task[..], Some("title")),
            ("status", &task[..], Some("state")),
            ("task_uri", &comment[..], Some("uri")),
            // Two letters both wrong are no likeness.
            ("id", &["uri", "kind"][..], None),
            ("priority", &task[..], None),
        ] {
            let columns: Vec<String> = columns.iter().map(|c| c.to_string()).collect();
            assert_eq!(nearest_column(wanted, columns.iter()), nearest, "{wanted}");
        }
    }

    #[test]
    fn sql_cells_round_trip_as_plain_json_scalars() {
        let cells: Vec<SqlCell> = serde_json::from_value(json!([null, true, 3, 1.5, "x"])).unwrap();
        assert_eq!(
            cells,
            vec![
                SqlCell::Null(()),
                SqlCell::Bool(true),
                SqlCell::Int(3),
                SqlCell::Real(1.5),
                SqlCell::Text("x".into())
            ]
        );
        assert_eq!(
            serde_json::to_value(&cells).unwrap(),
            json!([null, true, 3, 1.5, "x"])
        );
        assert_eq!(
            SqlCell::from(json!({"a": 1})),
            SqlCell::Text("{\"a\":1}".into())
        );
    }

    #[tokio::test]
    async fn binds_named_params_ignoring_ones_the_query_does_not_use() {
        let (_db, sl) = seeded().await;
        let out = sl
            .run(
                SqlQuery::new(
                    "SELECT title FROM v_thread WHERE mark = :mark AND created_at >= :since",
                )
                .named(vec![
                    ("mark".into(), SqlCell::Text("amber".into())),
                    ("since".into(), SqlCell::Text("2026-01-01".into())),
                    ("unused".into(), SqlCell::Int(9)),
                ]),
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&out.rows).unwrap(),
            json!([["Live item"]])
        );
        // A name the query uses must be given; a positional count must match.
        let err = sl
            .run(SqlQuery::new("SELECT title FROM v_thread WHERE uri = :uri").named(vec![]))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no value for :uri"), "{err}");
        let err = sl
            .query_sql("SELECT ?1, ?2", vec![SqlCell::Int(1)], None)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("takes 2 parameter(s), 1 given"),
            "{err}"
        );
    }

    /// P4.1: a query says what it read — the views, through other
    /// views too, and any table its own SQL read (not one a view read).
    #[tokio::test]
    async fn a_query_reports_what_it_read() {
        let (_db, sl) = seeded().await;
        // Raw, so the physical-table reads are recorded rather than refused.
        let reads = |sql: &'static str| {
            let sl = sl.clone();
            async move { sl.run(SqlQuery::new(sql).raw(true)).await.unwrap().reads }
        };
        let r = reads("SELECT count(*) FROM v_thread").await;
        assert_eq!(
            (r.datasets, r.tables),
            (vec!["v_thread".to_string()], vec![])
        );
        let r = reads("WITH t AS (SELECT uri FROM v_stream) SELECT * FROM t JOIN v_thread th ON 1")
            .await;
        assert_eq!(
            r.datasets,
            vec!["v_stream".to_string(), "v_thread".to_string()]
        );
        assert!(r.tables.is_empty(), "{:?}", r.tables);
        let r = reads("SELECT t.title FROM threads t JOIN v_thread th ON th.id = t.id").await;
        assert_eq!(r.tables, vec!["threads".to_string()]);
        let r = reads("WITH c AS (SELECT title FROM threads) SELECT * FROM c").await;
        assert_eq!(
            r.tables,
            vec!["threads".to_string()],
            "a CTE body is the query's own SQL"
        );
        let r = reads("SELECT j.value FROM v_thread t, json_each('[1,2]') j").await;
        assert!(
            r.tables.is_empty(),
            "a table-valued function isn't a table: {:?}",
            r.tables
        );
        let r = reads("SELECT name FROM sqlite_master").await;
        assert_eq!(r.tables, vec!["sqlite_master".to_string()]);
        let checked = sl
            .check("SELECT uri FROM v_thread WHERE uri = :uri")
            .await
            .unwrap();
        assert_eq!(checked.datasets, vec!["v_thread".to_string()]);
    }

    /// a misspelled dataset names the one it most likely meant —
    /// an agent's page query and `extension check` read the same error.
    #[tokio::test]
    async fn an_unknown_dataset_suggests_the_nearest_one() {
        let (_db, sl) = seeded().await;
        let err = sl
            .query_sql("SELECT * FROM v_threads", vec![], None)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("no such table: v_threads"), "{err}");
        assert!(err.contains("did you mean `v_thread`?"), "{err}");
        let err = sl
            .query_sql("SELECT * FROM v_zzzzzzzzz", vec![], None)
            .await
            .unwrap_err()
            .to_string();
        assert!(!err.contains("did you mean"), "nothing near it: {err}");
    }

    /// P4.3: the read contract is enforced — a query's own SQL
    /// reads only datasets, and a refused table points at the datasets over
    /// it; the explorer's raw mode reads anything, still recorded.
    #[tokio::test]
    async fn a_physical_table_is_refused_naming_its_datasets() {
        let (db, sl) = seeded().await;
        let refused = |sql: &'static str| {
            let sl = sl.clone();
            async move {
                sl.query_sql(sql, vec![], None)
                    .await
                    .unwrap_err()
                    .to_string()
            }
        };
        let msg = refused("SELECT * FROM threads").await;
        // It names the datasets over the table.
        assert!(
            msg.contains("`threads` is a physical table, not a published dataset; read ")
                && msg.contains("v_thread"),
            "{msg}"
        );
        assert!(!msg.contains("no such table"), "{msg}");
        assert!(
            refused("WITH c AS (SELECT title FROM threads) SELECT * FROM c")
                .await
                .contains("`threads` is a physical table")
        );
        assert!(refused("SELECT name FROM sqlite_master")
            .await
            .contains("`sqlite_master` is a physical table"));
        assert!(sl.check("SELECT uri FROM threads").await.is_err());
        // Datasets, counts over them, table-valued functions and temp tables
        // are all fine.
        for ok in [
            "SELECT count(*) FROM v_thread",
            "SELECT t.uri FROM v_thread t JOIN v_stream s ON s.id = t.stream_id",
            "SELECT j.value FROM v_thread t, json_each('[1]') j",
        ] {
            sl.query_sql(ok, vec![], None)
                .await
                .unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        db.call(|c| {
            c.execute_batch("CREATE TEMP TABLE scratch (x); INSERT INTO scratch VALUES (1)")
        })
        .await
        .unwrap();
        sl.query_sql("SELECT x FROM scratch", vec![], None)
            .await
            .unwrap();
        // A dataset built on a CTE reads fine: SQLite names the CTE, not the
        // view, as the accessor of the reads inside it (P4.11).
        db.call(|c| {
            c.execute_batch(
                "CREATE VIEW v_cte_probe AS WITH live AS (SELECT title FROM threads) SELECT title FROM live",
            )
        })
        .await
        .unwrap();
        let out = sl
            .query_sql("SELECT title FROM v_cte_probe ORDER BY title", vec![], None)
            .await
            .unwrap();
        assert_eq!(out.rows.len(), 2);
        assert_eq!(out.reads.datasets, vec!["v_cte_probe".to_string()]);
        assert!(out.reads.tables.is_empty(), "{:?}", out.reads.tables);
        // Raw reads the table, and says so.
        let out = sl
            .run(SqlQuery::new("SELECT count(*) FROM threads").raw(true))
            .await
            .unwrap();
        assert_eq!(out.reads.tables, vec!["threads".to_string()]);
        // A refusal leaves the connection writable.
        db.call(|c| c.execute("UPDATE threads SET title = 'x' WHERE id = 2", []))
            .await
            .unwrap();
    }

    /// P4.5a: a query's temp tables exist for it alone — created
    /// and filled on its connection, read like a dataset, gone afterwards
    /// even when the query fails.
    #[tokio::test]
    async fn temp_tables_live_for_one_query() {
        let (db, sl) = seeded().await;
        let grid = TempTable {
            name: "grid_t".into(),
            columns: vec!["bucket".into(), "n".into()],
            rows: vec![
                vec![SqlCell::Text("2026-01-01".into()), SqlCell::Int(3)],
                vec![SqlCell::Text("2026-01-02".into()), SqlCell::Real(1.5)],
            ],
        };
        let mut q = SqlQuery::new("SELECT bucket, n FROM temp.grid_t ORDER BY bucket");
        q.temp.push(grid.clone());
        let out = sl.run(q).await.unwrap();
        assert_eq!(
            serde_json::to_value(&out.rows).unwrap(),
            json!([["2026-01-01", 3], ["2026-01-02", 1.5]])
        );
        assert_eq!(out.reads.tables, vec!["temp.grid_t".to_string()]);
        let mut failing = SqlQuery::new("SELECT nope FROM temp.grid_t");
        failing.temp.push(grid);
        assert!(sl.run(failing).await.is_err());
        let left: i64 = db
            .call(|c| {
                c.query_row(
                    "SELECT count(*) FROM sqlite_temp_master WHERE name = 'grid_t'",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(left, 0);
        db.call(|c| c.execute("UPDATE threads SET title = 'w' WHERE id = 2", []))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn reads_core_views() {
        let (_db, sl) = seeded().await;
        let out = sl
            .query_sql(
                "SELECT id, title, mark FROM v_thread WHERE mark IS NOT NULL ORDER BY id",
                vec![],
                None,
            )
            .await
            .unwrap();
        assert_eq!(out.columns, vec!["id", "title", "mark"]);
        assert_eq!(
            serde_json::to_value(&out.rows).unwrap(),
            json!([[2, "Live item", "amber"]])
        );
        assert!(!out.truncated);
    }

    #[tokio::test]
    async fn binds_positional_params() {
        let (_db, sl) = seeded().await;
        let out = sl
            .query_sql(
                "SELECT title FROM v_thread WHERE mark = ?1",
                vec![json!("amber").into()],
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&out.rows).unwrap(),
            json!([["Live item"]])
        );
    }

    #[tokio::test]
    async fn rejects_anything_but_a_single_read() {
        let (_db, sl) = seeded().await;
        for sql in [
            "DELETE FROM threads",
            "INSERT INTO threads (title) VALUES ('x')",
            "UPDATE threads SET title = 'x'",
            "DROP VIEW v_thread",
            "PRAGMA query_only = 0",
            "ATTACH DATABASE '/tmp/evil.sqlite' AS evil",
            "SELECT 1; DELETE FROM threads",
            "WITH x AS (SELECT 1) DELETE FROM threads",
            "",
        ] {
            let err = sl.query_sql(sql, vec![], None).await.unwrap_err();
            assert!(
                matches!(err, DomainError::Invalid(_)),
                "{sql:?} gave {err:?}"
            );
        }
        // Nothing was deleted.
        let out = sl
            .run(SqlQuery::new("SELECT count(*) FROM threads").raw(true))
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(&out.rows).unwrap(), json!([[2]]));
    }

    /// A CTE named by a string (SQLite accepts `WITH 'x' AS (…)`) is the
    /// statement's own: its reads are checked like any other, and a bounded
    /// run is refused the same.
    #[tokio::test]
    async fn a_string_named_cte_is_the_statements_own() {
        let (_db, sl) = seeded().await;
        for sql in [
            "WITH 'x' AS (SELECT title FROM threads) SELECT * FROM x",
            "WITH 'x' AS (SELECT name FROM sqlite_master) SELECT * FROM x",
            "WITH 'x' AS (SELECT name FROM temp.sqlite_master) SELECT * FROM x",
            "SELECT * FROM (WITH 'y' AS (SELECT title FROM threads) SELECT * FROM y)",
            "WITH `x` AS (SELECT title FROM threads) SELECT * FROM x",
            "WITH [x] AS (SELECT title FROM threads) SELECT * FROM x",
        ] {
            let err = sl.query_sql(sql, vec![], None).await;
            assert!(err.is_err(), "{sql}: {:?}", err.map(|o| o.rows));
        }
        let mut bounded = SqlQuery::new("WITH 'x' AS (SELECT title FROM threads) SELECT * FROM x");
        bounded.dataset_policy = Some(DatasetReadPolicy::new(|_| Err("not granted".into())));
        bounded.reader = Some("someone".into());
        assert!(sl.run(bounded).await.is_err());
    }

    /// Every read session needs the CTEs of every view: a view's text is
    /// tokenized once, and a changed view (new text) is read again.
    #[test]
    fn a_views_ctes_are_read_once_per_text() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE VIEW v_memo_a AS WITH memo_one AS (SELECT 1 AS n) SELECT n FROM memo_one;",
        )
        .unwrap();
        let sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE name = 'v_memo_a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let first = view_ctes_of(&sql).unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &view_ctes_of(&sql).unwrap()));
        assert!(view_cte_names(&conn).unwrap().contains("memo_one"));
        conn.execute_batch(
            "DROP VIEW v_memo_a;
             CREATE VIEW v_memo_a AS WITH memo_two AS (SELECT 1 AS n) SELECT n FROM memo_two;",
        )
        .unwrap();
        let now = view_cte_names(&conn).unwrap();
        assert!(
            now.contains("memo_two") && !now.contains("memo_one"),
            "{now:?}"
        );
    }

    /// An accessor the contract doesn't know (not a view, not a CTE of the
    /// statement, not a CTE a view defines) is the statement's own: a read
    /// by it is refused, never allowed as "inside a view".
    #[tokio::test]
    async fn a_cte_named_like_one_inside_a_view_is_still_the_statements() {
        let (db, sl) = seeded().await;
        db.transaction(|c| {
            c.execute_batch(
                "CREATE VIEW v_inner AS WITH base AS (SELECT 1 AS n) SELECT n FROM base;",
            )
            .map_err(crate::database::map_sql_err)
        })
        .await
        .unwrap();
        for sql in [
            "WITH 'base' AS (SELECT title FROM threads) SELECT * FROM base",
            "WITH `base` AS (SELECT title FROM threads) SELECT * FROM base",
        ] {
            let err = sl.query_sql(sql, vec![], None).await;
            assert!(err.is_err(), "{sql}: {:?}", err.map(|o| o.rows));
        }
        // The view itself still reads, its own CTE and all.
        sl.query_sql("SELECT n FROM v_inner", vec![], None)
            .await
            .unwrap();
    }

    /// A single value can't grow past the read limit: a query that builds a
    /// 400 MB string is refused, and the pooled connection's limit is back.
    #[tokio::test]
    async fn a_read_cannot_build_a_huge_value() {
        let (db, sl) = seeded().await;
        let before = db
            .call(|c| Ok(c.limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH)))
            .await
            .unwrap();
        let err = sl
            .query_sql("SELECT length(hex(zeroblob(200000000)))", vec![], None)
            .await
            .unwrap_err();
        assert!(matches!(err, DomainError::Invalid(_)), "{err:?}");
        let after = db
            .call(|c| Ok(c.limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH)))
            .await
            .unwrap();
        assert_eq!(before, after, "the limit is restored");
        sl.query_sql("SELECT length(zeroblob(1000))", vec![], None)
            .await
            .unwrap();
    }

    /// The schema table of the temp database isn't a dataset either.
    #[tokio::test]
    async fn a_read_cannot_list_the_temp_schema() {
        let (_db, sl) = seeded().await;
        for sql in [
            "SELECT * FROM temp.sqlite_master",
            "SELECT * FROM temp.sqlite_schema",
            "SELECT * FROM sqlite_temp_master",
        ] {
            let err = sl.query_sql(sql, vec![], None).await.unwrap_err();
            assert!(matches!(err, DomainError::Invalid(_)), "{sql}: {err:?}");
        }
    }

    #[tokio::test]
    async fn caps_rows_and_reports_truncation() {
        let (_db, sl) = seeded().await;
        let sql = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 50) SELECT x FROM c";
        let out = sl.query_sql(sql, vec![], Some(10)).await.unwrap();
        assert_eq!(out.rows.len(), 10);
        assert!(out.truncated);
    }

    #[tokio::test]
    async fn times_out_runaway_queries() {
        let (_db, sl) = seeded().await;
        let sql = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c";
        let err = sl
            .run(SqlQuery::new(sql).timeout(Duration::from_millis(100)))
            .await
            .unwrap_err();
        assert!(
            matches!(err, DomainError::Invalid(ref m) if m.contains("timed out")),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn leaves_the_pooled_connection_writable() {
        let (db, sl) = seeded().await;
        sl.query_sql("SELECT 1", vec![], None).await.unwrap();
        let _ = sl.query_sql("DELETE FROM threads", vec![], None).await;
        // A failure after the authorizer is installed, and one after
        // `query_only` is on, leave nothing behind either.
        let _ = sl
            .query_sql("SELECT nope FROM v_thread", vec![], None)
            .await;
        let _ = sl.query_sql("SELECT ?1", vec![], None).await;
        let _ = sl
            .run(
                SqlQuery::new("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c")
                    .timeout(Duration::from_millis(50)),
            )
            .await;
        // in_memory() has a single pooled connection, so this proves
        // query_only was reset.
        db.call(|c| c.execute("UPDATE threads SET title = 'renamed' WHERE id = 2", []))
            .await
            .unwrap();
    }
}
