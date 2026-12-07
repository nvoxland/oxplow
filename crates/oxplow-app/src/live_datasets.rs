//! Live datasets (`.context/semantic-layer.md` "Live datasets"): published
//! datasets whose rows are read from live state when a query names them,
//! because that state has no change hook to restate it from — the keychain
//! (is a key set), `ai.yaml` and `project.yaml` (edited by hand), the
//! language-server process table and the binaries on disk, the
//! worktree's files, the harnesses' saved conversations. A
//! restated table would be wrong between the change and the next
//! restatement; reading when asked is always right.
//!
//! A query runs for a stream (`SqlQuery::stream`, a page's `stream_id`):
//! a dataset of a worktree — its files, its conversations — reads that
//! stream's, and the primary checkout's when the query names none.
//!
//! What changes a live dataset is in [`follows`]: the events that change
//! what it reads, and the datasets it reads through. The change loop
//! announces it as changed with them (`datasets_changed`), so a page over
//! it re-runs like one over a table.
//!
//! The mechanism is `metric_grid()`'s: the gateway, before it takes a
//! connection, reads each live dataset its SQL names and hands the rows to
//! the query as a temp table, with a temp view of the dataset's own name over
//! it. The core dataset of that name is an empty typed stub, there for the
//! contract (columns, docs, `v_dataset`) and to compile against; no dataset may
//! read one (it would read the stub).

use std::sync::{Arc, OnceLock};

use oxplow_db::{SqlCell, SqlParams, TempTable, TempView};
use oxplow_domain::agent::harness::{
    AgentHarness, ConversationQuery, HarnessError, NativeConversation,
};
use oxplow_domain::filesystem::FsKind;
use oxplow_domain::{DomainError, Stream, StreamId, StreamKind};

use crate::ai_service::AiService;
use crate::events::OxplowEvent;
use crate::lsp_sessions::LspSessionManager;

/// The live datasets, by name (`v_<name>`).
pub const NAMES: &[&str] = &[
    "ai_role",
    "ai_provider",
    "ai_model",
    "lsp_server",
    "collector_state",
    "collector_credential",
    "extension_secret",
    "extension_source",
    "scope",
    "config_value",
    "agent_conversation",
    "vcs_workspace",
    "vcs_remote",
    "file",
    "agent_harness",
    "branch_divergence",
    "commit_between",
    "extension_change",
    "metric_point",
    "data_entity",
    "effect_backfill",
    "replacement",
    "command",
    "skill",
    "slot",
    "custom_component",
    "provider_instance",
    "provider_credential",
    "provider_collector",
    "host_device",
    "host_settings",
];

/// The columns a live dataset's rows have, in order.
pub fn columns(name: &str) -> &'static [&'static str] {
    match name {
        "ai_role" => &[
            "role",
            "description",
            "namespace",
            "fallback",
            "provider",
            "model",
            "restrict",
            "effective_provider",
            "effective_model",
            "key_set",
            "overridden",
            "problem",
        ],
        "ai_provider" => &["id", "kind", "base_url", "key_set"],
        "ai_model" => &[
            "provider",
            "model",
            "tool_calling",
            "streaming",
            "context_tokens",
        ],
        "lsp_server" => &[
            "language_id",
            "extensions",
            "command",
            "args",
            "source",
            "package_name",
            "version",
            "binary_exists",
            "running",
            "running_streams",
            "completion_trigger_characters",
        ],
        "collector_state" => &["uri", "owner", "id", "network_enforced", "disabled"],
        "collector_credential" => &["collector", "name", "is_set"],
        "extension_secret" => &["extension", "provider", "name", "reference", "is_set"],
        "extension_source" => &["name", "path", "hash"],
        "scope" => &["id", "access", "host", "spends", "summary"],
        "config_value" => &[
            "key",
            "value",
            "origin",
            "doc",
            "schema",
            "title",
            "category",
            "secret",
            "is_set",
            "owner",
            "ui",
            "local_value",
            "project_value",
            "global_value",
            "unavailable",
            "default_value",
            "setting_order",
            "local_status",
            "project_status",
            "global_status",
            "category_title",
            "category_description",
            "category_order",
        ],
        "agent_conversation" => &[
            "stream_id",
            "harness",
            "native_id",
            "title",
            "first_prompt",
            "started_at",
            "updated_at",
            "size_bytes",
            "parent",
            "problem",
        ],
        "vcs_workspace" => &[
            "path",
            "branch",
            "head",
            "is_main",
            "stream_id",
            "subject",
            "committed_at",
            "changes",
        ],
        "vcs_remote" => &["name", "url"],
        "agent_harness" => &["id", "title", "enabled", "position", "settings"],
        "host_device" => &["id", "name", "kind", "paired_at", "connected"],
        "host_settings" => &[
            "hosted",
            "problem",
            "allow_other_devices",
            "address",
            "names",
            "saved_port",
            "port",
            "port_from",
            "port_problem",
            "tls_cert",
            "tls_key",
            "overrides",
            "open_on_device",
            "addresses",
            "local_name",
            "root_certificate",
            "waiting",
            "listening",
        ],
        "file" => &[
            "filesystem",
            "stream_id",
            "rev",
            "path",
            "parent",
            "name",
            "kind",
            "size",
            "modified_at",
            "uri",
            "status",
        ],
        "branch_divergence" => &[
            "base",
            "head",
            "ahead",
            "behind",
            "merge_base",
            "overlapping_files",
            "readiness",
            "stream_id",
        ],
        "commit_between" => &[
            "base",
            "head",
            "sha",
            "short_sha",
            "author",
            "email",
            "committed_at",
            "subject",
            "stream_id",
        ],
        "extension_change" => &[
            "base",
            "head",
            "name",
            "change",
            "errors",
            "lines",
            "page_changes",
            "stream_id",
        ],
        "metric_point" => &[
            "metric",
            "dimension",
            "capture_id",
            "captured_at",
            "value",
            "group_value",
            "branch",
            "stream_id",
        ],
        "data_entity" => &["name", "owner", "kind", "description", "row_count"],
        "effect_backfill" => &["effect", "planned", "from_seq", "to_seq", "batch"],
        "replacement" => &[
            "target",
            "label",
            "extension",
            "bound_to_provider",
            "capability",
            "chosen",
        ],
        "command" => &[
            "uri",
            "id",
            "extension",
            "summary",
            "scope",
            "access",
            "confirm",
            "confirms",
            "undoable",
            "ui_label",
            "ui_group",
        ],
        "skill" => &["uri", "extension", "name", "kind", "description", "needs"],
        "slot" => &[
            "uri",
            "extension",
            "id",
            "host",
            "slot",
            "page",
            "description",
        ],
        "custom_component" => &[
            "uri",
            "extension",
            "id",
            "title",
            "description",
            "bundle",
            "commands",
            "sql",
            "size",
        ],
        "provider_instance" => &[
            "instance",
            "extension",
            "provider",
            "instance_id",
            "capability",
            "scope",
            "overridden",
            "enabled",
            "state",
            "detail",
            "config",
            "config_schema",
            "consecutive_failures",
            "last_ok_at",
            "mean_invoke_ms",
            "rate_limited_until",
            "activity",
        ],
        "provider_credential" => &[
            "instance",
            "name",
            "is_set",
            "signs_in",
            "sign_in_state",
            "signed_in_until",
            "redirect_port",
        ],
        "provider_collector" => &[
            "instance",
            "name",
            "entity",
            "status",
            "error",
            "last_read_at",
            "records",
        ],
        _ => &[],
    }
}

/// The columns a live dataset can read narrowed by: a query that says
/// `<column> = <value>` of every row it reads is handed only those rows.
pub fn pushdown(name: &str) -> &'static [&'static str] {
    match name {
        // The filesystem and revision pick what is listed; one folder is
        // one `read_dir`, the whole tree a walk.
        "file" => &["filesystem", "rev", "parent"],
        // One pair is one graph walk; a side left open ranges over the
        // branches (`LiveSources::branch_pairs`).
        "branch_divergence" | "commit_between" | "extension_change" => &["base", "head"],
        // One metric is one series read; the dimension is how it is sliced.
        "metric_point" => &["metric", "dimension"],
        // Counting a dataset is a query of its own; counting an effect's
        // backfill reads the event log: each only for the one asked for.
        "data_entity" => &["name"],
        "effect_backfill" => &["effect"],
        // One instance's rows; the list is every instance's.
        "provider_instance" | "provider_credential" | "provider_collector" => &["instance"],
        _ => &[],
    }
}

/// `sql`'s certain `<column> = <text>` conditions on `name`'s [`pushdown`]
/// columns (`sql_tokens::text_filters`).
fn filters(
    name: &str,
    sql: &str,
    params: &SqlParams,
) -> Result<Vec<(String, String)>, DomainError> {
    let columns = pushdown(name);
    if columns.is_empty() {
        return Ok(Vec::new());
    }
    oxplow_db::sql_tokens::text_filters(sql, &format!("v_{name}"), columns, params)
}

/// What can change a live dataset's rows.
pub enum Change<'a> {
    /// An event about what it reads.
    Event(&'a OxplowEvent),
    /// These datasets changed (`v_<name>`).
    Datasets(&'a [String]),
}

/// Whether `change` can change live dataset `name`'s rows: the events about
/// the state it reads, and the datasets it reads through.
pub fn follows(name: &str, change: &Change<'_>) -> bool {
    use OxplowEvent as E;
    match change {
        Change::Event(event) => match name {
            "ai_role" | "ai_provider" | "ai_model" => matches!(
                event,
                E::ConfigChanged | E::CredentialChanged { .. } | E::ExtensionsChanged
            ),
            "lsp_server" => matches!(event, E::LspServersChanged | E::ConfigChanged),
            "collector_state" | "collector_credential" | "extension_secret" => matches!(
                event,
                E::CredentialChanged { .. } | E::ExtensionsChanged | E::ConfigChanged
            ),
            // A source is files in the checkout, and where it lives is config.
            "extension_source" => matches!(
                event,
                E::WorkspaceChanged { .. } | E::ConfigChanged | E::ExtensionsChanged
            ),
            "config_value" | "agent_harness" => {
                matches!(event, E::ConfigChanged | E::ExtensionsChanged)
            }
            // A push, pull, fetch, commit or checkout moves what a pair
            // compares.
            "vcs_workspace" | "branch_divergence" | "commit_between" => {
                matches!(event, E::VcsRefsChanged { .. })
            }
            // A remote added or renamed comes with a ref change (its
            // branches), or a config change.
            "vcs_remote" => matches!(event, E::VcsRefsChanged { .. } | E::ConfigChanged),
            // A range headed at the working tree moves with the files.
            "extension_change" => matches!(
                event,
                E::VcsRefsChanged { .. } | E::WorkspaceChanged { .. } | E::ExtensionsChanged
            ),
            "file" => matches!(
                event,
                E::WorkspaceChanged { .. }
                    | E::VcsRefsChanged { .. }
                    | E::ConfigChanged
                    | E::ExtensionsChanged
            ),
            // The catalog and the config decide what exists; a dataset's
            // rows are counted when asked for.
            "data_entity" | "effect_backfill" | "replacement" | "command" | "skill" | "slot"
            | "custom_component" => {
                matches!(event, E::ConfigChanged | E::ExtensionsChanged)
            }
            // The instances are config and the extensions' providers; a
            // sign-in or a pasted credential moves a credential.
            "provider_instance" | "provider_credential" | "provider_collector" => matches!(
                event,
                E::ConfigChanged | E::ExtensionsChanged | E::CredentialChanged { .. }
            ),
            // The host's own state, which only its commands change here.
            "host_device" | "host_settings" => matches!(event, E::HostChanged),
            // New captures, and the metrics a config or extension turns on.
            "metric_point" => matches!(
                event,
                E::MetricSamplesChanged { .. } | E::ConfigChanged | E::ExtensionsChanged
            ),
            _ => false,
        },
        Change::Datasets(datasets) => {
            let reads = |m: &str| datasets.iter().any(|x| x == m);
            match name {
                // Its conversations change as sessions run.
                "agent_conversation" => reads("v_agent_session") || reads("v_agent_turn"),
                // A stream adopting a working copy.
                "vcs_workspace" => reads("v_stream"),
                // The branches an unpinned side ranges over.
                "branch_divergence" | "commit_between" => reads("v_branch"),
                // The metrics it lists: the catalog and the specs.
                "metric_point" => reads("v_metric_catalog") || reads("v_metric_spec"),
                // An instance's health and its collectors' reads are recorded
                // there.
                "provider_instance" | "provider_credential" | "provider_collector" => {
                    reads("v_contribution_health") || reads("v_collector_state")
                }
                _ => false,
            }
        }
    }
}

/// What the live datasets read, bound once the app has built it all.
pub struct LiveSources {
    /// The project's primary checkout and its local state.
    pub layout: oxplow_config::layout::Layout,
    pub global_dir: std::path::PathBuf,
    pub ai: Arc<AiService>,
    pub lsp: LspSessionManager,
    pub worktrees: Arc<crate::worktrees::WorktreeRouter>,
    pub project: String,
    pub collector_store: Arc<oxplow_db::SqliteCollectorStore>,
    pub db: oxplow_db::Database,
    pub vocabulary: oxplow_domain::vocabulary::VocabularyHandle,
    pub secrets: Arc<dyn oxplow_ai::secrets::SecretStore>,
    pub catalog: Arc<crate::extension::extension_catalog::ExtensionCatalog>,
    pub config: Arc<std::sync::RwLock<oxplow_config::OxplowConfig>>,
    pub workspace_files: Arc<crate::workspace_files::WorkspaceFiles>,
    pub streams: Arc<dyn oxplow_domain::stores::StreamStore>,
    pub harnesses: oxplow_domain::agent::registry::HarnessRegistry,
    /// Where each harness's saved conversations are read.
    pub saved_conversations: Arc<crate::saved_conversations::SavedConversations>,
    pub vcs: Arc<dyn oxplow_domain::vcs::Vcs>,
    /// The services, once built (`v_extension_change` reviews with them).
    pub services: crate::commands::util::ServicesSlot,
}

/// The most conversations listed per harness.
const LIMIT: usize = 50;

/// The saved conversations of `harness` begun in `stream`'s worktree.
pub async fn harness_conversations(
    harness: &dyn AgentHarness,
    stream: &Stream,
) -> Result<Vec<NativeConversation>, HarnessError> {
    let query = ConversationQuery {
        cwd: std::path::PathBuf::from(&stream.worktree_path),
        // Its saved conversations are on the machine it runs on.
        home: (stream.host == oxplow_domain::HostId::LOCAL)
            .then(|| std::env::var_os("HOME").map(std::path::PathBuf::from))
            .flatten(),
        search_path: crate::agent_path::search_path(),
        limit: LIMIT,
    };
    harness.conversations(&query).await
}

/// The most files of one folder `v_file` reads a size and time for; the
/// rest of a bigger folder have NULL, and `STAT_PARALLEL` of them are
/// stat-ed at once.
const STAT_LIMIT: usize = 1000;
const STAT_PARALLEL: usize = 16;

/// The most commits `v_commit_between` lists per pair: it answers what is
/// unpushed or unmerged, not a history (`v_commit` is that).
const BETWEEN_LIMIT: u32 = 100;

/// The most captures `v_metric_point` lists per metric when no metric is
/// pinned (a list's sparklines), and when one is (its chart).
const POINTS_UNPINNED: usize = 200;
const POINTS_PINNED: usize = 5000;

/// The gateway's handle on the live datasets: shared by every clone of it,
/// bound once.
#[derive(Default)]
pub struct LiveDatasets {
    sources: OnceLock<LiveSources>,
}

fn text(value: impl Into<String>) -> SqlCell {
    SqlCell::Text(value.into())
}

fn opt(value: Option<impl Into<String>>) -> SqlCell {
    value.map_or(SqlCell::Null(()), text)
}

fn flag(value: bool) -> SqlCell {
    SqlCell::Int(i64::from(value))
}

fn json(value: &impl serde::Serialize) -> SqlCell {
    text(serde_json::to_string(value).unwrap_or_default())
}

/// An enum value as its wire name (`default`, `project`).
fn wire_name(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

impl LiveDatasets {
    pub fn bind(&self, sources: LiveSources) {
        // Bound once, at build; a second bind has nothing to add.
        let _ = self.sources.set(sources);
    }

    pub fn is_bound(&self) -> bool {
        self.sources.get().is_some()
    }

    /// The live datasets `sql` names (`v_<name>`, bare or quoted).
    pub fn named_in(sql: &str) -> Result<Vec<&'static str>, DomainError> {
        use oxplow_db::sql_tokens::{tokenize, TokenKind};
        let mut found: Vec<&'static str> = Vec::new();
        for token in tokenize(sql)? {
            let word = match token.kind {
                TokenKind::Word => token.text,
                TokenKind::QuotedIdent => token.text.trim_matches(|c| "\"`[]".contains(c)),
                _ => continue,
            };
            let Some(dataset) = word.strip_prefix("v_").or_else(|| word.strip_prefix("V_")) else {
                continue;
            };
            if let Some(name) = NAMES.iter().find(|n| n.eq_ignore_ascii_case(dataset)) {
                if !found.contains(name) {
                    found.push(name);
                }
            }
        }
        Ok(found)
    }

    /// The temp table and view that stand for each of `names` in `sql`,
    /// run for `stream` (a row id; none: the primary checkout): the rows
    /// read now with the query's `params`, or none for a check (`None`),
    /// which only compiles. A dataset reads only the rows `sql`'s conditions
    /// on its [`pushdown`] columns keep, when they certainly apply
    /// (`sql_tokens::equality_filters`).
    pub async fn materialize(
        &self,
        names: &[&'static str],
        stream: Option<i64>,
        sql: &str,
        params: Option<&SqlParams>,
    ) -> Result<(Vec<TempTable>, Vec<TempView>), DomainError> {
        let mut tables = Vec::new();
        let mut views = Vec::new();
        let stream = stream.map(StreamId::new);
        for name in names {
            let rows = match params {
                Some(params) => {
                    let filters = filters(name, sql, params)?;
                    self.read(name, stream, &filters).await?
                }
                None => Vec::new(),
            };
            let table = format!("live_{name}");
            views.push(TempView {
                name: format!("v_{name}"),
                sql: format!("SELECT * FROM temp.\"{table}\""),
            });
            tables.push(TempTable {
                name: table,
                columns: columns(name).iter().map(|c| c.to_string()).collect(),
                rows,
            });
        }
        Ok((tables, views))
    }

    async fn read(
        &self,
        name: &str,
        stream: Option<StreamId>,
        filters: &[(String, String)],
    ) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        // A table core ships: nothing to bind.
        if name == "scope" {
            return Ok(scopes());
        }
        let sources = self.sources.get().ok_or_else(|| {
            DomainError::Invalid(format!(
                "v_{name} is read live, and this query runs where nothing can read it"
            ))
        })?;
        match name {
            "ai_role" => sources.ai_roles().await,
            "ai_provider" => sources.ai_providers().await,
            "ai_model" => sources.ai_models().await,
            "lsp_server" => Ok(sources.lsp_servers().await),
            "collector_state" => sources.collector_state().await,
            "collector_credential" => sources.collector_credentials().await,
            "extension_secret" => sources.extension_secrets().await,
            "extension_source" => sources.extension_sources().await,
            "config_value" => sources.config_values().await,
            "agent_conversation" => sources.agent_conversations(stream).await,
            "vcs_workspace" => sources.vcs_workspaces().await,
            "vcs_remote" => sources.vcs_remotes().await,
            "file" => sources.files(stream, filters).await,
            "agent_harness" => Ok(sources.agent_harnesses()),
            "host_device" => Ok(crate::commands::host_devices::read(&sources.global_dir)
                .await
                .devices),
            "host_settings" => Ok(vec![
                crate::commands::host_devices::read(&sources.global_dir)
                    .await
                    .settings,
            ]),
            "branch_divergence" => sources.branch_divergence(stream, filters).await,
            "commit_between" => sources.commits_between(stream, filters).await,
            "extension_change" => sources.extension_changes(stream, filters).await,
            "metric_point" => sources.metric_points(stream, filters).await,
            "data_entity" => sources.data_entities(filters).await,
            "effect_backfill" => sources.effect_backfill(filters).await,
            "replacement" => Ok(sources.replacements()),
            "command" => sources.commands(),
            "skill" | "slot" | "custom_component" => Ok(sources.contributed(name)),
            "provider_instance" | "provider_credential" | "provider_collector" => {
                sources.provider_instances(name, filters).await
            }
            other => Err(DomainError::Invalid(format!(
                "`v_{other}` isn't a live dataset"
            ))),
        }
    }
}

/// `v_scope`: every scope a command may need.
fn scopes() -> Vec<Vec<SqlCell>> {
    oxplow_domain::scope::SCOPES
        .iter()
        .map(|s| {
            vec![
                text(s.id),
                text(wire_name(&s.access)),
                text(wire_name(&s.host)),
                SqlCell::Int(i64::from(s.spends)),
                text(s.summary),
            ]
        })
        .collect()
}

impl LiveSources {
    async fn ai_roles(&self) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let settings = self
            .ai
            .settings()
            .await
            .map_err(|e| DomainError::Invalid(e.to_string()))?;
        let key_set = |provider: &str| {
            settings
                .providers
                .iter()
                .any(|p| p.id == provider && p.key_set)
        };
        Ok(settings
            .roles
            .iter()
            .map(|r| {
                let own = r.binding.as_ref();
                let effective = r.effective.as_ref();
                vec![
                    text(r.role.to_string()),
                    text(r.description.clone()),
                    opt(r.namespace.clone()),
                    opt(r.fallback.map(|f| f.name())),
                    opt(own.map(|b| b.provider.clone())),
                    opt(own.map(|b| b.model.clone())),
                    own.map_or(SqlCell::Null(()), |b| json(&b.restrict)),
                    opt(effective.map(|b| b.provider.clone())),
                    opt(effective.map(|b| b.model.clone())),
                    flag(effective.is_some_and(|b| key_set(&b.provider))),
                    flag(r.overridden),
                    opt(r.problem.clone()),
                ]
            })
            .collect())
    }

    async fn ai_providers(&self) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let settings = self
            .ai
            .settings()
            .await
            .map_err(|e| DomainError::Invalid(e.to_string()))?;
        Ok(settings
            .providers
            .iter()
            .map(|p| {
                vec![
                    text(p.id.clone()),
                    text(p.kind.clone()),
                    opt(p.base_url.clone()),
                    flag(p.key_set),
                ]
            })
            .collect())
    }

    async fn ai_models(&self) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let models = self
            .ai
            .provider_models()
            .await
            .map_err(|e| DomainError::Invalid(e.to_string()))?;
        let support = |s: oxplow_ai::capabilities::CapabilitySupport| {
            text(
                serde_json::to_value(s)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "unknown".into()),
            )
        };
        Ok(models
            .into_iter()
            .filter_map(|(provider, m)| {
                Some(vec![
                    text(provider),
                    text(m.model?),
                    support(m.tool_calling),
                    support(m.streaming),
                    m.context_tokens
                        .map_or(SqlCell::Null(()), |l| SqlCell::Int(l.value as i64)),
                ])
            })
            .collect())
    }

    async fn lsp_servers(&self) -> Vec<Vec<SqlCell>> {
        self.lsp
            .list_servers()
            .await
            .iter()
            .map(|s| {
                vec![
                    text(s.language_id.clone()),
                    json(&s.extensions),
                    text(s.command.clone()),
                    json(&s.args),
                    text(match s.source {
                        crate::lsp_sessions::LspServerSource::Yaml => "yaml",
                        crate::lsp_sessions::LspServerSource::Installed => "installed",
                    }),
                    opt(s.package_name.clone()),
                    opt(s.version.clone()),
                    flag(s.binary_exists),
                    SqlCell::Int(s.running_streams.len() as i64),
                    json(&s.running_streams),
                    s.completion_trigger_characters
                        .as_ref()
                        .map_or(SqlCell::Null(()), json),
                ]
            })
            .collect()
    }

    async fn listing(&self) -> Result<Vec<crate::collector_runner::CollectorListing>, DomainError> {
        let root = crate::collector_runner::primary_root(&self.worktrees).await;
        crate::collector_runner::list_with(&crate::collector_runner::Listing {
            root: &root,
            project: &self.project,
            store: &self.collector_store,
            db: self.db.clone(),
            vocabulary: self.vocabulary.clone(),
            secrets: self.secrets.clone(),
            global: &self.global_dir,
            catalog: &self.catalog,
        })
        .await
    }

    async fn collector_state(&self) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        Ok(self
            .listing()
            .await?
            .iter()
            .map(|l| {
                vec![
                    text(oxplow_domain::uri::build::collector_uri(
                        &l.owner, &l.spec.id,
                    )),
                    text(l.owner.clone()),
                    text(l.spec.id.clone()),
                    flag(l.network_enforced),
                    opt(l.disabled.clone()),
                ]
            })
            .collect())
    }

    async fn collector_credentials(&self) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        Ok(self
            .listing()
            .await?
            .iter()
            .flat_map(|l| {
                let collector = oxplow_domain::uri::build::collector_uri(&l.owner, &l.spec.id);
                l.credentials
                    .iter()
                    .map(move |c| vec![text(collector.clone()), text(c.name.clone()), flag(c.set)])
            })
            .collect())
    }

    /// The credentials the enabled extensions' providers declare with a
    /// host secret reference, and whether the keychain holds a value for
    /// each (presence only: the value is never read out).
    async fn extension_secrets(&self) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let root = crate::collector_runner::primary_root(&self.worktrees).await;
        let mut rows = Vec::new();
        for extension in self.catalog.get(&root).iter() {
            for provider in &extension.providers {
                for credential in &provider.credentials {
                    let Some(reference) = &credential.secret_ref else {
                        continue;
                    };
                    let account = crate::extension::extension_secrets::account(
                        &self.project,
                        &extension.namespace,
                        reference,
                    );
                    let is_set = self
                        .secrets
                        .get(&account)
                        .map_err(|_| DomainError::Invariant("reading the keychain failed".into()))?
                        .is_some();
                    rows.push(vec![
                        text(extension.name.clone()),
                        text(provider.id.clone()),
                        text(credential.name.clone()),
                        json(reference),
                        flag(is_set),
                    ]);
                }
            }
        }
        Ok(rows)
    }

    /// Each extension source in the main checkout as it is now: its name,
    /// where it is and its hash (`extension_store::source_hash`, the hash a
    /// deploy of it would have).
    async fn extension_sources(&self) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let layout = self.layout.clone();
        let project = layout.checkout().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let settings = oxplow_config::extension_settings(&layout);
            crate::extension::extensions::known_names(&project, &settings)
                .into_iter()
                .filter_map(|name| {
                    let dir = settings.source(&project, &name);
                    if !dir.join("extension.yaml").is_file() {
                        return None;
                    }
                    let hash = crate::extension::extension_store::source_hash(&dir).ok()?;
                    Some(vec![
                        text(name),
                        text(crate::extension::extensions::shown(&project, &dir)),
                        text(hash),
                    ])
                })
                .collect()
        })
        .await
        .map_err(|e| DomainError::Invariant(format!("reading extension sources: {e}")))
    }

    /// The stream a query runs for: `stream`, else the primary.
    async fn stream(&self, stream: Option<StreamId>) -> Result<Stream, DomainError> {
        if let Some(id) = stream {
            return self.streams.get(&id).await?.ok_or(DomainError::NotFound);
        }
        self.streams
            .list()
            .await?
            .into_iter()
            .find(|s| s.kind == StreamKind::Primary)
            .ok_or(DomainError::NotFound)
    }

    async fn config_values(&self) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let project_dir = self.worktrees.project_dir();
        let extensions = self
            .catalog
            .unpinned(project_dir, "settings registry inventory");
        let inventory = crate::effective_config::effective_config(
            &self.layout,
            &self.global_dir,
            self.secrets.clone(),
            extensions.as_ref(),
        )
        .map_err(|error| DomainError::Storage(error.to_string()))?;
        Ok(inventory
            .into_iter()
            .map(|row| {
                let [local, project, global] = row.overrides;
                let s = row.setting;
                let d = s.definition;
                vec![
                    text(d.key),
                    s.value.as_ref().map(json).unwrap_or(SqlCell::Null(())),
                    s.origin
                        .as_ref()
                        .map(|origin| text(wire_name(origin)))
                        .unwrap_or(SqlCell::Null(())),
                    text(d.description),
                    json(&d.schema),
                    text(d.title),
                    text(d.category),
                    SqlCell::Int(i64::from(d.secret)),
                    SqlCell::Int(i64::from(s.is_set)),
                    text(d.owner),
                    json(&d.ui),
                    local.as_ref().map(json).unwrap_or(SqlCell::Null(())),
                    project.as_ref().map(json).unwrap_or(SqlCell::Null(())),
                    global.as_ref().map(json).unwrap_or(SqlCell::Null(())),
                    SqlCell::Int(i64::from(s.unavailable)),
                    d.default.as_ref().map(json).unwrap_or(SqlCell::Null(())),
                    SqlCell::Int(i64::from(d.order)),
                    text(row.statuses[0]),
                    text(row.statuses[1]),
                    text(row.statuses[2]),
                    text(row.category.title),
                    text(row.category.description),
                    SqlCell::Int(i64::from(row.category.order)),
                ]
            })
            .collect())
    }

    /// Every harness's saved conversations in the stream's worktree, each
    /// asked at once; one that can't answer is a row saying why.
    async fn agent_conversations(
        &self,
        stream: Option<StreamId>,
    ) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        use oxplow_domain::agent::harness::HarnessError;
        let stream = self.stream(stream).await?;
        let generation = self
            .db
            .read(|tx| oxplow_db::agent_session_store::newest_binding_tx(tx))
            .await?;
        let harnesses = self.harnesses.all();
        let answers = futures::future::join_all(harnesses.iter().map(|h| {
            let stream = &stream;
            async move {
                (
                    h.id().to_string(),
                    self.saved_conversations
                        .list(h.as_ref(), stream, generation)
                        .await,
                )
            }
        }))
        .await;
        let id = SqlCell::Int(stream.id.value());
        let time = |t: Option<oxplow_domain::Timestamp>| opt(t.map(|t| t.to_string()));
        let mut rows = Vec::new();
        for (harness, answer) in answers {
            match answer {
                Ok(found) => rows.extend(found.into_iter().map(|c| {
                    vec![
                        id.clone(),
                        text(harness.clone()),
                        text(c.id),
                        opt(c.title),
                        opt(c.first_prompt),
                        time(c.started_at),
                        time(c.updated_at),
                        c.size_bytes
                            .map_or(SqlCell::Null(()), |n| SqlCell::Int(n as i64)),
                        opt(c.parent),
                        SqlCell::Null(()),
                    ]
                })),
                // It keeps no list: nothing to say.
                Err(HarnessError::Unsupported { .. }) => {}
                Err(problem) => {
                    let mut row = vec![SqlCell::Null(()); columns("agent_conversation").len()];
                    row[0] = id.clone();
                    row[1] = text(harness);
                    row[9] = text(problem.to_string());
                    rows.push(row);
                }
            }
        }
        Ok(rows)
    }

    /// All registered harnesses alphabetically by title, including disabled ones.
    fn agent_harnesses(&self) -> Vec<Vec<SqlCell>> {
        let enabled = crate::config_service::read_config(&self.config).agent_enabled;
        let mut all = self.harnesses.all();
        all.sort_by_key(|h| (h.title().to_lowercase(), h.id().to_string()));
        all.iter()
            .enumerate()
            .map(|(position, h)| {
                vec![
                    text(h.id().to_string()),
                    text(h.title().to_string()),
                    flag(enabled.get(h.id()).copied().unwrap_or(true)),
                    SqlCell::Int(position as i64),
                    json(&h.settings()),
                ]
            })
            .collect()
    }

    async fn vcs_remotes(&self) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        Ok(self
            .vcs
            .list_remotes(self.worktrees.project_dir())
            .await?
            .into_iter()
            .map(|r| vec![text(r.name), text(r.url)])
            .collect())
    }

    async fn vcs_workspaces(&self) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
        let project_dir = self.worktrees.project_dir();
        let streams: Vec<(std::path::PathBuf, i64)> = self
            .streams
            .list()
            .await?
            .iter()
            .map(|s| {
                let path = crate::worktrees::workspace_path(project_dir, &s.worktree_path);
                (canon(&path), s.id.value())
            })
            .collect();
        let mut workspaces = self.vcs.list_workspaces(project_dir).await?;
        workspaces.sort_by_key(|w| !w.is_main);
        let mut out = Vec::with_capacity(workspaces.len());
        for w in workspaces {
            let path = std::path::PathBuf::from(&w.path);
            // One whose folder is gone is git's stale record, not a working
            // copy: nothing can be adopted there.
            if !path.exists() {
                continue;
            }
            let at = canon(&path);
            let stream = streams.iter().find(|(p, _)| *p == at).map(|(_, id)| *id);
            // Its head commit and its changed files, for one no stream uses
            // (what a new stream can adopt): a stream's own pages say them
            // for its copy, and a status per copy is a full walk.
            let loose = stream.is_none() && !w.is_main;
            let head = if loose {
                self.vcs
                    .log(
                        &path,
                        oxplow_domain::vcs::LogQuery {
                            limit: Some(1),
                            ..Default::default()
                        },
                    )
                    .await
                    .ok()
                    .and_then(|log| log.into_iter().next())
            } else {
                None
            };
            let changes = if loose {
                self.vcs.status(&path).await.ok().map(|s| s.entries.len())
            } else {
                None
            };
            out.push(vec![
                text(w.path),
                opt(w.branch),
                opt(w.head),
                flag(w.is_main),
                stream.map_or(SqlCell::Null(()), SqlCell::Int),
                opt(head.as_ref().map(|h| h.subject.clone())),
                opt(head.map(|h| oxplow_domain::Timestamp::from_unix_ms(h.time * 1000).to_text())),
                changes.map_or(SqlCell::Null(()), |n| SqlCell::Int(n as i64)),
            ]);
        }
        Ok(out)
    }

    /// The pairs of revisions `v_branch_divergence` and `v_commit_between`
    /// compare, in `stream`'s worktree, from what the query pins: both
    /// sides, one pair; one side, the other every branch of the repository
    /// (local and remote-tracking, the pinned one left out); neither,
    /// every local branch as the head against the default branch (which is
    /// left out). Each side is kept as the query spelled it (its rows'
    /// `base` and `head`) and resolved beside; a side the VCS can't resolve
    /// drops its pair, so one bad name never empties a dashboard.
    async fn branch_pairs(
        &self,
        stream: Option<StreamId>,
        filters: &[(String, String)],
    ) -> Result<(Stream, std::path::PathBuf, Vec<(String, String)>), DomainError> {
        let stream = self.stream(stream).await?;
        let ws =
            crate::worktrees::workspace_path(self.worktrees.project_dir(), &stream.worktree_path);
        let pinned = |column: &str| {
            filters
                .iter()
                .find(|(c, _)| c == column)
                .map(|(_, v)| v.clone())
        };
        let (base, head) = (pinned("base"), pinned("head"));
        let branches = || async { Ok::<_, DomainError>(self.vcs.branches(&ws).await?) };
        let full_name = |b: &oxplow_domain::vcs::Branch| match &b.remote {
            Some(remote) => format!("{remote}/{}", b.name),
            None => b.name.clone(),
        };
        let pairs: Vec<(String, String)> = match (base, head) {
            (Some(base), Some(head)) => vec![(base, head)],
            (Some(base), None) => branches()
                .await?
                .iter()
                .map(full_name)
                .filter(|h| *h != base)
                .map(|h| (base.clone(), h))
                .collect(),
            (None, Some(head)) => branches()
                .await?
                .iter()
                .map(full_name)
                .filter(|b| *b != head)
                .map(|b| (b, head.clone()))
                .collect(),
            (None, None) => {
                let branches = branches().await?;
                match branches
                    .iter()
                    .find(|b| b.remote.is_none() && b.is_default)
                    .map(|b| b.name.clone())
                {
                    Some(default) => branches
                        .iter()
                        .filter(|b| b.remote.is_none() && b.name != default)
                        .map(|b| (default.clone(), b.name.clone()))
                        .collect(),
                    None => Vec::new(),
                }
            }
        };
        let mut resolved = Vec::with_capacity(pairs.len());
        for (base, head) in pairs {
            let both = (
                self.vcs.resolve(&ws, &base).await,
                self.vcs.resolve(&ws, &head).await,
            );
            if both.0.is_ok() && both.1.is_ok() {
                resolved.push((base, head));
            }
        }
        Ok((stream, ws, resolved))
    }

    /// `v_branch_divergence`: how far each pair's `head` has moved from its
    /// `base` (`Vcs::divergence`).
    async fn branch_divergence(
        &self,
        stream: Option<StreamId>,
        filters: &[(String, String)],
    ) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let (stream, ws, pairs) = self.branch_pairs(stream, filters).await?;
        let mut rows = Vec::with_capacity(pairs.len());
        for (base, head) in pairs {
            let d = self.vcs.divergence(&ws, &base, &head).await?;
            rows.push(vec![
                text(base),
                text(head),
                SqlCell::Int(i64::from(d.ahead)),
                SqlCell::Int(i64::from(d.behind)),
                opt(d.merge_base),
                json(&d.overlapping_files),
                text(wire_name(&d.readiness)),
                SqlCell::Int(stream.id.value()),
            ]);
        }
        Ok(rows)
    }

    /// `v_commit_between`: for each pair, the commits on `head` that
    /// `base` lacks, newest first (`Vcs::revisions_between`), at most
    /// [`BETWEEN_LIMIT`] of them.
    async fn commits_between(
        &self,
        stream: Option<StreamId>,
        filters: &[(String, String)],
    ) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let (stream, ws, pairs) = self.branch_pairs(stream, filters).await?;
        let mut rows = Vec::new();
        for (base, head) in pairs {
            for c in self
                .vcs
                .revisions_between(&ws, &base, &head, BETWEEN_LIMIT)
                .await?
            {
                rows.push(vec![
                    text(base.clone()),
                    text(head.clone()),
                    text(c.id),
                    text(c.short_id),
                    text(c.author),
                    text(c.email),
                    text(oxplow_domain::Timestamp::from_unix_ms(c.time * 1000).to_text()),
                    text(c.subject),
                    SqlCell::Int(stream.id.value()),
                ]);
            }
        }
        Ok(rows)
    }

    /// `v_extension_change`: the extensions under `.oxplow/extensions/`
    /// whose files differ between the revisions the query pins as `base`
    /// (`''`: nothing before) and `head`, each with what the change does
    /// (`extensions::extension_changes_between`). Unpinned, nothing: the
    /// review runs both versions.
    async fn extension_changes(
        &self,
        stream: Option<StreamId>,
        filters: &[(String, String)],
    ) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let pinned = |column: &str| {
            filters
                .iter()
                .find(|(c, _)| c == column)
                .map(|(_, v)| v.clone())
        };
        let (Some(base), Some(head)) = (pinned("base"), pinned("head")) else {
            return Ok(Vec::new());
        };
        let stream = self.stream(stream).await?;
        let ws =
            crate::worktrees::workspace_path(self.worktrees.project_dir(), &stream.worktree_path);
        let parse = |s: &str| {
            s.parse::<oxplow_domain::vcs::Revision>()
                .map_err(DomainError::Invalid)
        };
        let start = if base.is_empty() || base == "none" {
            None
        } else {
            Some(parse(&base)?)
        };
        let end = parse(&head)?;
        let svc = self
            .services
            .get()
            .map_err(|e| DomainError::Invalid(e.to_string()))?;
        let changes = crate::extension::extensions::extension_changes_between(
            &svc,
            &ws,
            start.as_ref(),
            &end,
        )
        .await?;
        Ok(changes
            .into_iter()
            .map(|c| {
                let lines = c
                    .impact
                    .as_ref()
                    .map(|i| i.lines.clone())
                    .unwrap_or_default();
                let pages: Vec<serde_json::Value> = c
                    .impact
                    .iter()
                    .flat_map(|i| i.pages.iter())
                    .filter(|l| {
                        !matches!(
                            l.change,
                            crate::extension::extension_impact::Change::Unchanged
                        )
                    })
                    .map(|l| serde_json::json!({ "id": l.id, "change": wire_name(&l.change) }))
                    .collect();
                vec![
                    text(base.clone()),
                    text(head.clone()),
                    text(c.name),
                    text(wire_name(&c.change)),
                    json(&crate::extension::extensions::listed(&c.root, &c.errors)),
                    json(&lines),
                    json(&pages),
                    SqlCell::Int(stream.id.value()),
                ]
            })
            .collect())
    }

    /// `v_metric_point`: one row per capture of a metric, newest first, the
    /// metric's series as the engine reads it (`series_for_spec_read`):
    /// every metric with a spec, or the one the query pins as `metric`,
    /// sliced by the `dimension` it pins (one row per capture and group;
    /// a metric the dimension can't slice has no rows). Unpinned, each
    /// metric's newest [`POINTS_UNPINNED`] captures; pinned, [`POINTS_PINNED`].
    async fn metric_points(
        &self,
        stream: Option<StreamId>,
        filters: &[(String, String)],
    ) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let pinned = |column: &str| {
            filters
                .iter()
                .find(|(c, _)| c == column)
                .map(|(_, v)| v.clone())
        };
        let (metric, dimension) = (pinned("metric"), pinned("dimension"));
        let svc = self
            .services
            .get()
            .map_err(|e| DomainError::Invalid(e.to_string()))?;
        let keys = match &metric {
            Some(key) => vec![key.clone()],
            None => svc
                .fact_store
                .list_specs()
                .await?
                .into_iter()
                .map(|s| s.key)
                .collect(),
        };
        let cap = if metric.is_some() {
            POINTS_PINNED
        } else {
            POINTS_UNPINNED
        };
        let stream = self.stream(stream).await?.id.value();
        let mut rows = Vec::new();
        for key in keys {
            let Some(spec) = svc.metric_engine.spec(&key).await? else {
                continue;
            };
            let read = crate::metric_engine::SeriesRead {
                group_by: dimension.clone().filter(|d| !d.is_empty()),
                stream: Some(stream),
                ..Default::default()
            };
            // A formula, or a metric the dimension can't slice, has no
            // points here rather than failing the others.
            let Ok(mut points) = svc.metric_engine.series_for_spec_read(&spec, &read).await else {
                continue;
            };
            points.sort_by_key(|p| std::cmp::Reverse(p.captured_at.to_text()));
            for p in points.into_iter().take(cap) {
                rows.push(vec![
                    text(key.clone()),
                    opt(dimension.clone()),
                    SqlCell::Int(p.capture_id),
                    text(p.captured_at.to_text()),
                    SqlCell::Real(p.value),
                    opt(p.group),
                    opt(p.branch),
                    SqlCell::Int(stream),
                ]);
            }
        }
        Ok(rows)
    }

    /// `v_data_entity`: every published dataset, then every entity the
    /// enabled extensions declare but haven't synced (`kind` `sql`,
    /// `entity` or `declared`). `row_count` is the dataset's row count, counted
    /// only for the one the query pins as `name` (counting each is a
    /// query: the list leaves it NULL).
    async fn data_entities(
        &self,
        filters: &[(String, String)],
    ) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let svc = self
            .services
            .get()
            .map_err(|e| DomainError::Invalid(e.to_string()))?;
        let root = self.worktrees.project_dir().to_path_buf();
        let all = crate::semantic_catalog::data_entities(&svc.sql, &self.catalog, &root).await?;
        let pinned = filters.iter().find(|(c, _)| c == "name").map(|(_, v)| v);
        let mut rows = Vec::new();
        for e in all {
            if pinned.is_some_and(|n| *n != e.name) {
                continue;
            }
            let counted = if pinned.is_some() && e.kind != "declared" {
                // Names come from the registry, never from the query.
                let result = svc
                    .sql
                    .query_sql(
                        &format!("SELECT count(*) FROM \"{}\"", e.name),
                        vec![],
                        Some(1),
                    )
                    .await;
                match result
                    .ok()
                    .and_then(|r| r.rows.into_iter().next())
                    .and_then(|r| r.into_iter().next())
                {
                    Some(SqlCell::Int(n)) => SqlCell::Int(n),
                    _ => SqlCell::Null(()),
                }
            } else {
                SqlCell::Null(())
            };
            rows.push(vec![
                text(e.name),
                text(e.owner),
                text(e.kind),
                text(e.description),
                counted,
            ]);
        }
        Ok(rows)
    }

    /// `v_command`: every registered command, as `list_commands` shows it
    /// (the registry's specs), with the extension that declares it.
    fn commands(&self) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        use oxplow_domain::contribution::{ContributionId, ContributionKind};
        let svc = self
            .services
            .get()
            .map_err(|e| DomainError::Invalid(e.to_string()))?;
        let catalog = self.catalog.unpinned(
            self.worktrees.project_dir(),
            "commands are listed from declarations",
        );
        let mut rows: Vec<Vec<SqlCell>> = svc
            .commands
            .all()
            .into_iter()
            .map(|spec| {
                let owner = catalog
                    .iter()
                    .filter(|e| e.enabled)
                    .find(|e| e.commands.iter().any(|c| c.name == spec.id))
                    .map(|e| e.name.clone());
                let uri = ContributionId::new(
                    owner.as_deref().unwrap_or("oxplow"),
                    ContributionKind::Command,
                    &spec.id,
                )
                .to_string();
                vec![
                    text(uri),
                    text(spec.id.clone()),
                    opt(owner),
                    text(spec.summary.clone()),
                    opt(spec.op.as_ref().map(|o| o.scope.clone())),
                    text(wire_name(&spec.access)),
                    text(wire_name(&spec.confirm)),
                    flag(spec.confirm.required()),
                    flag(spec.undoable),
                    opt(spec.ui.as_ref().map(|u| u.label.clone())),
                    opt(spec.ui.as_ref().and_then(|u| u.group.clone())),
                ]
            })
            .collect();
        rows.sort_by(|a, b| format!("{:?}", a[1]).cmp(&format!("{:?}", b[1])));
        Ok(rows)
    }

    /// `v_skill`, `v_slot` and `v_custom_component`: what each enabled
    /// extension gives the agent, mounts at another page's slot, or draws
    /// with its own code, each under the URI `v_contribution` holds.
    fn contributed(&self, dataset: &str) -> Vec<Vec<SqlCell>> {
        use oxplow_domain::contribution::{ContributionId, ContributionKind};
        let uri =
            |ext: &str, kind, local: &str| text(ContributionId::new(ext, kind, local).to_string());
        let mut rows = Vec::new();
        for ext in self
            .catalog
            .unpinned(
                self.worktrees.project_dir(),
                "contributions are listed from declarations",
            )
            .iter()
            .filter(|e| e.enabled)
        {
            match dataset {
                "skill" => {
                    for k in &ext.skills {
                        rows.push(vec![
                            uri(&ext.namespace, ContributionKind::Skill, &k.name),
                            text(ext.name.clone()),
                            text(k.name.clone()),
                            text(wire_name(&k.kind)),
                            text(k.description.clone()),
                            text(serde_json::to_string(&k.needs).unwrap_or_default()),
                        ]);
                    }
                }
                "slot" => {
                    for (n, s) in ext.ui.page_slots.iter().enumerate() {
                        let id = s.local_id(n);
                        rows.push(vec![
                            uri(&ext.namespace, ContributionKind::Slot, &id),
                            text(ext.name.clone()),
                            text(id),
                            text(s.host.clone()),
                            text(s.slot.clone()),
                            text(s.page.clone()),
                            text(format!(
                                "Shows `{}` at the `{}` slot of `{}`.",
                                s.page, s.slot, s.host
                            )),
                        ]);
                    }
                }
                _ => {
                    for c in &ext.custom_components {
                        let title = c.title.clone().unwrap_or_else(|| c.id.clone());
                        rows.push(vec![
                            uri(&ext.namespace, ContributionKind::CustomComponent, &c.id),
                            text(ext.name.clone()),
                            text(c.id.clone()),
                            text(title),
                            opt(c.description.clone()),
                            text(c.bundle.clone()),
                            text(serde_json::to_string(&c.commands).unwrap_or_default()),
                            opt(c.sql.as_ref().map(wire_name)),
                            text(wire_name(&c.size)),
                        ]);
                    }
                }
            }
        }
        rows.sort_by(|a, b| format!("{:?}", a[0]).cmp(&format!("{:?}", b[0])));
        rows
    }

    /// `v_replacement`: each core sub-component an enabled extension
    /// replaces, one row per candidate extension, with the extension the
    /// person chose for the target (`replacements` in the config), if any.
    fn replacements(&self) -> Vec<Vec<SqlCell>> {
        let chosen = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .replacements
            .clone();
        let mut rows = Vec::new();
        for ext in self
            .catalog
            .unpinned(
                self.worktrees.project_dir(),
                "replacements are listed from declarations",
            )
            .iter()
            .filter(|e| e.enabled)
        {
            for r in &ext.ui.replacements {
                rows.push(vec![
                    text(r.target.clone()),
                    text(r.label.clone()),
                    text(r.extension.clone()),
                    flag(r.bound_to_provider),
                    text(match &r.model {
                        Some(model) => format!("model:{model}"),
                        None => r.capability.clone(),
                    }),
                    opt(chosen.get(&r.target).cloned()),
                ]);
            }
        }
        rows.sort_by(|a, b| format!("{:?}{:?}", a[0], a[2]).cmp(&format!("{:?}{:?}", b[0], b[2])));
        rows
    }

    /// `v_provider_instance`, `v_provider_credential` and
    /// `v_provider_collector`: the instances of the enabled extensions'
    /// providers on this machine (`ProviderInstanceView`), one row each,
    /// and the credentials and collectors each declares. A credential's
    /// value is never here: whether one is set, and where a sign-in stands.
    async fn provider_instances(
        &self,
        dataset: &str,
        filters: &[(String, String)],
    ) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        use crate::providers::InstanceState;
        let svc = self
            .services
            .get()
            .map_err(|e| DomainError::Invalid(e.to_string()))?;
        let pinned = filters
            .iter()
            .find(|(c, _)| c == "instance")
            .map(|(_, v)| v);
        let mut rows = Vec::new();
        for view in svc.providers.list().await {
            if pinned.is_some_and(|p| *p != view.instance) {
                continue;
            }
            match dataset {
                "provider_instance" => {
                    let detail = match &view.health.state {
                        InstanceState::Missing { reason }
                        | InstanceState::Refused { reason }
                        | InstanceState::Disabled { reason } => Some(reason.clone()),
                        InstanceState::Unconfigured { problems } => Some(
                            problems
                                .iter()
                                .map(|p| {
                                    if p.path.is_empty() {
                                        p.message.clone()
                                    } else {
                                        format!("{}: {}", p.path, p.message)
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join("; "),
                        ),
                        InstanceState::Failing { errors } => Some(errors.join("; ")),
                        _ => None,
                    };
                    rows.push(vec![
                        text(view.instance.clone()),
                        text(view.extension.clone()),
                        text(view.provider.clone()),
                        text(view.instance_id.clone()),
                        text(view.capability.clone()),
                        text(wire_name(&view.scope)),
                        flag(view.overridden),
                        flag(view.enabled),
                        text(
                            serde_json::to_value(&view.health.state)
                                .ok()
                                .and_then(|v| {
                                    v.get("state").and_then(|s| s.as_str().map(str::to_string))
                                })
                                .unwrap_or_default(),
                        ),
                        opt(detail),
                        json(&view.config),
                        json(&view.config_schema),
                        SqlCell::Int(i64::from(view.health.consecutive_failures)),
                        opt(view.health.last_ok_at.clone()),
                        view.health
                            .mean_invoke_ms
                            .map_or(SqlCell::Null(()), SqlCell::Real),
                        opt(view.health.rate_limited_until.clone()),
                        opt(view.health.activity.clone()),
                    ]);
                }
                "provider_credential" => {
                    for c in &view.credentials {
                        let state = c.sign_in.as_ref().and_then(|s| {
                            serde_json::to_value(s).ok().and_then(|v| {
                                v.get("state").and_then(|x| x.as_str().map(str::to_string))
                            })
                        });
                        let until = match &c.sign_in {
                            Some(crate::providers::SignInState::SignedIn { until }) => {
                                until.clone()
                            }
                            _ => None,
                        };
                        rows.push(vec![
                            text(view.instance.clone()),
                            text(c.name.clone()),
                            flag(c.set),
                            flag(c.sign_in.is_some()),
                            opt(state),
                            opt(until),
                            c.redirect_port
                                .map_or(SqlCell::Null(()), |p| SqlCell::Int(i64::from(p))),
                        ]);
                    }
                }
                _ => {
                    for c in &view.collectors {
                        rows.push(vec![
                            text(view.instance.clone()),
                            text(c.name.clone()),
                            text(c.entity.clone()),
                            text(c.status.clone()),
                            opt(c.error.clone()),
                            opt(c.last_read_at.clone()),
                            SqlCell::Int(c.records),
                        ]);
                    }
                }
            }
        }
        Ok(rows)
    }

    /// `v_effect_backfill`: what `oxplow.effect.backfill` would have the
    /// effect pinned as `effect` (`<extension>/<id>`) react to: how many
    /// events, the log positions they span, and how many one run reacts
    /// to. Unpinned, nothing: reading the log for each effect is a scan.
    async fn effect_backfill(
        &self,
        filters: &[(String, String)],
    ) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let Some((_, name)) = filters.iter().find(|(c, _)| c == "effect") else {
            return Ok(Vec::new());
        };
        let svc = self
            .services
            .get()
            .map_err(|e| DomainError::Invalid(e.to_string()))?;
        let Some((_, decl)) = crate::effect_triggers::find_effect(&svc, name) else {
            return Ok(Vec::new());
        };
        let vocabulary = svc.vocabulary.current();
        let planned = svc
            .db
            .read(move |tx| {
                crate::commands::effect::unreacted_tx(
                    tx,
                    &vocabulary,
                    &decl,
                    &crate::commands::effect::Range::default(),
                    0,
                    1_000,
                )
            })
            .await?;
        let opt = |v: Option<i64>| v.map_or(SqlCell::Null(()), SqlCell::Int);
        Ok(vec![vec![
            text(name.clone()),
            SqlCell::Int(i64::try_from(planned.count).unwrap_or(i64::MAX)),
            opt(planned.from_seq),
            opt(planned.to_seq),
            SqlCell::Int(crate::commands::effect::BACKFILL_BATCH as i64),
        ]])
    }

    /// The files and folders of one filesystem at one revision (the
    /// `filesystem` and `rev` conditions; none or empty: `oxplow:local`, the
    /// filesystem's default revision): in `parent` alone when the query
    /// names one, else the whole tree. A one-level listing fills each
    /// file's size and time with a `stat`; the whole tree leaves them NULL,
    /// so Quick Open and the link index stay one walk.
    async fn files(
        &self,
        stream: Option<StreamId>,
        filters: &[(String, String)],
    ) -> Result<Vec<Vec<SqlCell>>, DomainError> {
        let want = |column: &str| {
            filters
                .iter()
                .find(|(c, _)| c == column)
                .map(|(_, v)| v.as_str())
        };
        // An empty filesystem or revision is none named; an empty parent is
        // the root.
        let named = |column: &str| want(column).filter(|v| !v.is_empty());
        let (filesystem, rev, parent) = (named("filesystem"), named("rev"), want("parent"));
        let stream = self.stream(stream).await?;
        let svc = self
            .services
            .get()
            .map_err(|e| DomainError::Invalid(e.to_string()))?;
        let fs = svc.filesystems.resolve(filesystem)?;
        let cx = oxplow_domain::filesystem::FsCx {
            stream: Some(stream.id),
        };
        let entries = fs.list(&cx, rev, parent).await?;
        // Only files are stat-ed (a folder's size is none, and a past
        // revision would list the whole tree again for each), at most
        // `STAT_LIMIT` of them, a few at a time.
        let stats: Vec<Option<oxplow_domain::filesystem::FsStat>> = if parent.is_some() {
            use futures::StreamExt as _;
            let asked: Vec<(usize, FsKind, String)> = entries
                .iter()
                .enumerate()
                .map(|(i, e)| (i, e.kind, e.path.clone()))
                .collect();
            futures::stream::iter(asked)
                .map(|(i, kind, path)| {
                    let fs = fs.clone();
                    let rev = rev.map(str::to_string);
                    async move {
                        if i >= STAT_LIMIT || kind != FsKind::File {
                            return None;
                        }
                        fs.stat(&cx, rev.as_deref(), &path).await.ok().flatten()
                    }
                })
                .buffered(STAT_PARALLEL)
                .collect()
                .await
        } else {
            vec![None; entries.len()]
        };
        let id = SqlCell::Int(stream.id.value());
        let int = |v: Option<i64>| v.map_or(SqlCell::Null(()), SqlCell::Int);
        Ok(entries
            .into_iter()
            .zip(stats)
            .map(|(entry, stat)| {
                let (folder, name) = match entry.path.rsplit_once('/') {
                    Some((folder, name)) => (folder.to_string(), name.to_string()),
                    None => (String::new(), entry.path.clone()),
                };
                let uri = match entry.kind {
                    FsKind::Dir => {
                        oxplow_domain::uri::build::dir_uri_at(&entry.path, filesystem, rev)
                    }
                    FsKind::File => {
                        oxplow_domain::uri::build::file_uri_at(&entry.path, filesystem, rev, None)
                    }
                };
                vec![
                    text(fs.id()),
                    id.clone(),
                    text(rev.unwrap_or_default()),
                    text(entry.path),
                    text(folder),
                    text(name),
                    text(entry.kind.as_str()),
                    int(stat.as_ref().and_then(|s| s.size).map(|n| n as i64)),
                    int(stat.as_ref().and_then(|s| s.modified_at)),
                    text(uri),
                    opt(entry.status.map(|s| s.as_str())),
                ]
            })
            .collect())
    }
}
