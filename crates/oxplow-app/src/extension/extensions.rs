//! Project extensions and their pages.
//!
//! An extension is a folder `.oxplow/extensions/<name>/` in a stream's
//! worktree with an `extension.yaml` and `pages/<slug>.yaml` files. A
//! viz node is a query over the semantic layer (`v_*` views) plus how to
//! show it. See `.context/extensions-manifest.md`.
//!
//! Loading never fails as a whole: a broken extension or page is
//! reported in that extension's `errors` and everything else still
//! loads.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use oxplow_config::layout::Layout;
use oxplow_db::SqlCell;
use oxplow_domain::DomainError;
use serde::{Deserialize, Serialize};

pub mod action_points;
pub mod agent_contexts;
pub mod ai_profiles;
pub(crate) mod candidates;
pub mod config;
pub mod config_schema;
pub mod custom_components;
pub mod decorators;
pub mod descriptors;
pub mod enabled_when;
pub mod file_kinds;
pub mod implementations;
pub mod imports;
pub mod jobs;
pub(crate) mod languages;
pub mod link_rules;
pub mod manifest_v2;
pub mod public_contracts;
pub mod replacements;
pub mod run_patterns;
pub mod schema;
pub mod shared_models;
pub mod skills;
pub mod storage;
pub mod test_conventions;
use crate::pages::schema::PageKind;
use crate::pages::spec::{
    action_templates, edit_column, label_refs, param_problem, FormMode, FormSpec, LabelFrom,
    PageProvenance, ParamRole, ViewContext, Viz, VizConfig, VizTree,
};
#[cfg(test)]
use crate::pages::spec::{
    parse_actions, resolve_params, view_context, ActionThen, ColumnFormat, ColumnLink, FieldValue,
    FieldValues, LauncherCategory, LinkKind, ParamType, VizCode, VizEditor, VizGroup, VizMedia,
    VizTerminal,
};
use manifest_v2::{at, entry_line, item_lines, key_line, line_under, ManifestV2};
pub use manifest_v2::{Intent, IntentExample};
pub use oxplow_domain::diagnostic::{relative_to, Diagnostic, Severity};
pub use oxplow_domain::permissions::Permissions;

/// Where an extension's source is by default, relative to a checkout
/// (`extensionSources` may point a name elsewhere).
pub const EXTENSIONS_DIR: &str = oxplow_config::EXTENSION_SOURCES_DIR;

/// Where a loaded extension's files came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Deployment {
    /// Read from its source folder: an authoring check, the CLI, a
    /// standalone load.
    #[default]
    Source,
    /// The deployment that ships inside oxplow (a bundled extension with no
    /// deployment of its own), written to the store once per hash.
    Shipped { hash: String },
    /// A deployment in the store.
    Deployed { hash: String },
    /// Its source is here but it has no deployment yet: listed, not run.
    Undeployed,
    /// Listed as on, but neither its source nor a deployment is on this
    /// machine: listed, not run, and not an error.
    NotHere,
}

impl Deployment {
    /// The hash of the files that run: a shipped or a deployed copy's.
    pub fn hash(&self) -> Option<&str> {
        match self {
            Deployment::Shipped { hash } | Deployment::Deployed { hash } => Some(hash),
            Deployment::Source | Deployment::Undeployed | Deployment::NotHere => None,
        }
    }
}

/// When core runs an advisory.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum AdvisoryOn {
    /// After each agent tool call; results go to the agent as that call's
    /// context and are recorded as nudges.
    PostToolUse,
    /// On each prompt the human sends; results join the prompt's context.
    Prompt,
    /// When a turn ends (its `thread.checkpoint`): what the turn left
    /// behind, delivered when the agent next hears from oxplow (the next
    /// prompt, else the next tool call).
    TurnEnd,
}

/// How often the same advisory may reach the agent.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum AdvisoryOncePer {
    /// Once per request on the thread, the first time the query returns
    /// rows (the request of the turn the trigger belongs to): the next
    /// request is fresh. The default.
    Request,
    /// Once per thread per `key` value: each row's `key` column fires
    /// once (put `:request_id` in the key for once per request per row).
    Row,
    /// Every time, whenever the query returns rows.
    Turn,
    /// Once per thread, the first time the query returns rows.
    Thread,
    /// Once per agent session on the thread (the harness's session id).
    Session,
    /// Once per thread per day (UTC).
    Day,
}

/// Who a hint is for.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    specta::Type,
    schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum AdvisoryAudience {
    /// The coding agent: delivered on its next prompt or tool call.
    #[default]
    Agent,
    /// A person: raised in Alerts until they dismiss it.
    Person,
}

fn default_once_per() -> AdvisoryOncePer {
    AdvisoryOncePer::Request
}

/// Guidance an extension gives the coding agent: a query over the semantic
/// layer, run by core at `on`, with `:thread_id`, `:stream_id`, `:turn_id`,
/// and `:request_id` (the request of the turn the trigger belongs to)
/// bound. Each result row's `message` column is a line of guidance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Advisory {
    pub id: String,
    pub on: AdvisoryOn,
    pub query: String,
    pub once_per: AdvisoryOncePer,
    /// Line put above the messages (e.g. `# Metric deltas (this request)`).
    pub heading: Option<String>,
    pub audience: AdvisoryAudience,
    /// The capabilities (or features) it needs; without them it doesn't
    /// run.
    pub needs: Vec<String>,
    #[serde(default)]
    pub when: Option<config_schema::ConfigCondition>,
    /// What a post-tool advisory runs after on the tool call's event, as
    /// resolved refs (`.context/extensions-events.md` "Ordering"): a core
    /// consumer such as `collection`, or an effect or a collector. None runs
    /// it as soon as the call is projected.
    #[serde(default)]
    pub after: Vec<String>,
}

/// An advisory as written in `extension.yaml`.
#[derive(Debug, Clone, PartialEq, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct AdvisoryFile {
    id: String,
    on: AdvisoryOn,
    query: String,
    #[serde(default = "default_once_per")]
    once_per: AdvisoryOncePer,
    #[serde(default)]
    heading: Option<String>,
    #[serde(default)]
    audience: AdvisoryAudience,
    #[serde(default)]
    needs: Vec<String>,
    #[serde(default)]
    when: Option<config_schema::ConfigCondition>,
    /// A post-tool-use advisory's targets on the tool call's event: a core
    /// consumer (`collection` to read the run's test results), or an
    /// effect or collector (`effect:<namespace>/<id>`). None: it runs as
    /// soon as the call is projected.
    #[serde(default)]
    after: Vec<String>,
}

/// Where a mount goes among a page's parts: `start`, `end` (the default),
/// or `{ after: <id> }` / `{ before: <id> }` beside one of them. An id the
/// page no longer has means the end (and a load warning), so a page that
/// changes never loses what an extension adds.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(untagged)]
pub enum SlotAt {
    Edge(SlotEdge),
    After { after: String },
    Before { before: String },
}

/// The ends of a page's parts.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum SlotEdge {
    Start,
    End,
}

impl Default for SlotAt {
    fn default() -> Self {
        SlotAt::Edge(SlotEdge::End)
    }
}

impl SlotAt {
    /// The part it's placed beside, if any.
    pub fn anchor(&self) -> Option<&str> {
        match self {
            SlotAt::After { after: id } | SlotAt::Before { before: id } => Some(id),
            SlotAt::Edge(_) => None,
        }
    }
}

/// How much of a dashboard a tile takes: one cell, two across, two down,
/// or the whole row.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    specta::Type,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum TileSize {
    #[default]
    Small,
    Wide,
    Tall,
    Full,
}

/// Which data a left-nav panel shows (`data_scope`): the project's, the
/// current stream's, or the current thread's — which of `stream_id` /
/// `thread_id` its pages get. Not where it shows: that is the person's
/// layout (`VisibilityScope`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum PanelDataScope {
    Project,
    Stream,
    Thread,
}

/// A left-nav panel an extension contributes (P6.G1, target §11.3): its
/// `body` viz renders compact in the nav; its `badge` viz's alert gives
/// the count shown on the panel and in the Alerts panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionPanel {
    /// `<extension>/<panel>`.
    pub id: String,
    pub extension: String,
    pub title: String,
    pub icon: Option<String>,
    pub data_scope: PanelDataScope,
    /// The body viz (`<extension>/<slug>`).
    pub body: String,
    /// The badge viz, which declares an `alert`.
    pub badge: Option<String>,
    /// The page its header opens (`oxplow:oxplow/page?page=<kind>`, a canonical ref): a core
    /// page the panel summarizes, as Waiting on you opens its page.
    /// Absent, the body viz's own page.
    pub open: Option<String>,
    /// The viz shown, compact, while the panel is collapsed: its one-line
    /// summary. Absent, a collapsed panel shows only its header.
    pub collapsed: Option<String>,
    /// The viz whose row count (a `number` viz: its value) is the
    /// header's count, without raising an alert. It wins over
    /// the badge's count; the badge still feeds Alerts.
    pub count: Option<String>,
    /// The panel lives in the bottom dock (an icon with a badge that opens
    /// the body above the bar), not in the rail.
    #[serde(default)]
    pub dock: bool,
}

/// The schemes a page may render besides oxplow's resources: a web page.
pub const RENDERED_SCHEMES: &[&str] = oxplow_domain::commands::WEB_SCHEMES;

/// The namespace oxplow's own extension declares (`namespace: oxplow`): its
/// commands are `oxplow.<area>.<verb>` and its pages `oxplow:oxplow/page?page=<id>`.
pub const CORE_NAMESPACE: &str = "oxplow";

/// A page's `for`: one resource or several.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub(crate) enum Renders {
    One(String),
    Many(Vec<String>),
}

impl Renders {
    pub(crate) fn into_vec(self) -> Vec<String> {
        match self {
            Renders::One(r) => vec![r],
            Renders::Many(rs) => rs,
        }
    }
}

/// A `panels:` entry as the manifest holds it.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct PanelFile {
    id: String,
    title: String,
    #[serde(default)]
    icon: Option<String>,
    data_scope: PanelDataScope,
    body: String,
    #[serde(default)]
    badge: Option<String>,
    #[serde(default)]
    open: Option<String>,
    #[serde(default)]
    collapsed: Option<String>,
    #[serde(default)]
    count: Option<String>,
    /// Draw the panel in the bottom dock, not in the rail.
    #[serde(default)]
    dock: bool,
}

/// A loaded extension and anything wrong with it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Extension {
    pub name: String,
    /// The namespace its commands' ids are under: the manifest's
    /// `namespace:`, else the name with `-` → `_`.
    pub namespace: String,
    pub description: String,
    /// The folder it was read from: repo-relative for a source, the
    /// deployment's folder for a deployed copy, `bundled:<name>` for a
    /// shipped one.
    pub path: String,
    /// The repo-relative source folder a person edits, when there is one
    /// (a deployed copy's source); `None` when `path` is that folder or
    /// there is no source here (a shipped copy).
    #[serde(default)]
    pub source: Option<String>,
    /// Problems found while loading; empty when healthy. A page that
    /// failed to load is listed here and missing from `page_files`. Each
    /// names its file relative to the extension's folder: show it with
    /// [`Extension::shown`].
    pub errors: Vec<Diagnostic>,
    /// Things worth fixing that don't stop it loading: an intent with no
    /// examples.
    pub warnings: Vec<Diagnostic>,
    /// The manifest version it was read as (`manifest:`).
    pub manifest_version: u32,
    /// Why it exists (required; `None` only when the manifest didn't load).
    pub intent: Option<Intent>,
    /// Its page files — pages, parts and queries (`pages/`, `parts/`,
    /// `queries/`; valid ones — invalid ones are in `errors`).
    #[serde(default)]
    pub page_files: Vec<crate::pages::schema::Page>,
    /// Declared collectors (valid ones; invalid ones are in `errors`).
    pub collectors: Vec<oxplow_config::collectors::CollectorSpec>,
    /// Declared providers (valid ones — invalid ones are in `errors`).
    pub providers: Vec<crate::providers::ProviderSpec>,
    /// Web components its `custom` viz nodes render, sandboxed (valid ones).
    pub custom_components: Vec<custom_components::CustomComponent>,
    /// Event types it declares (valid ones — the vocabulary registers
    /// them, `vocabulary_reactor`).
    pub event_types: crate::extension::extension_event_types::EventTypes,
    /// Resources it declares (valid ones — the vocabulary registers
    /// them, `vocabulary_reactor`).
    pub resources: Vec<crate::extension::extension_resources::ExtensionResource>,
    /// Effects it declares (valid ones; each reacts once the extension is
    /// deployed, `effects`).
    pub effects: Vec<crate::effects::EffectDecl>,
    /// The capability implementations it declares (`implementations:`,
    /// each a built-in of core's).
    pub implementations: Vec<implementations::ImplementationDecl>,
    /// Skills and slash commands it gives the coding agent (`skills:`;
    /// valid ones — invalid ones are in `errors`).
    pub skills: Vec<skills::SkillDecl>,
    /// What it puts in the coding agent's context (`context:`; valid
    /// ones — invalid ones are in `errors`).
    pub contexts: Vec<agent_contexts::AgentContextDecl>,
    /// The programming languages it declares (`languages:`; valid ones,
    /// with their files read — invalid ones are in `errors`).
    #[serde(skip)]
    #[specta(skip)]
    pub languages: Vec<oxplow_code_metrics::LanguageSource>,
    /// The command substrings it says mark a test or analysis run
    /// (`run_patterns:`; valid ones — invalid ones are in `errors`).
    pub run_patterns: Vec<run_patterns::RunPatternDecl>,
    /// The kinds of file it names by glob (`file_kinds:`; valid ones —
    /// invalid ones are in `errors`).
    pub file_kinds: Vec<file_kinds::FileKindDecl>,
    /// The text it makes links of (`links:`; valid ones — invalid ones are
    /// in `errors`): the terminal and markdown match them.
    pub links: Vec<link_rules::LinkRuleDecl>,
    /// What makes a file, container or function a test, and what counts as
    /// an assertion or a skip (`test_conventions:`; valid ones — invalid
    /// ones are in `errors`).
    pub test_conventions: Vec<test_conventions::TestConventionDecl>,
    /// Another extension's event types its effects and collectors react
    /// to (P9.D1): each resolves when an enabled extension registers the
    /// type (`vocabulary_reactor`).
    pub subscriptions: Vec<ForeignSubscription>,
    /// `project` (in `.oxplow/extensions/`) or `bundled` (ships with oxplow,
    /// read-only).
    pub origin: String,
    /// What it adds to the core UI (`ui:`).
    pub ui: ExtensionUi,
    /// False when configuration disables it or public contracts block it;
    /// an inactive extension contributes nothing to the runtime catalog.
    pub enabled: bool,
    /// Guidance for the coding agent (valid ones; invalid ones are in `errors`).
    pub advisories: Vec<Advisory>,
    /// Measures and metrics it contributes to the metric catalog (the
    /// `project.yaml` schema). Metrics are `key:` definitions and are on
    /// while the extension is enabled; the facts they read come from its
    /// collectors (`collectors:` with `facts:`).
    pub measures: Vec<oxplow_config::MeasureEntry>,
    pub metrics: Vec<oxplow_config::MetricEntry>,
    /// Dimensions it contributes (fact or entity), never promoted: an
    /// extension toggling would rebuild the metric cube each time.
    pub dimensions: Vec<oxplow_config::DimensionEntry>,
    /// Its datasets (`datasets:` plus `datasets/<name>.sql`), published as
    /// `v_<namespace>_<name>` (`extension_datasets`). Empty when any
    /// declaration is broken (see `errors`).
    pub datasets: Vec<oxplow_db::datasets::DatasetSource>,
    /// Left-nav panels it contributes (valid ones; invalid ones are in
    /// `errors`).
    pub panels: Vec<ExtensionPanel>,
    /// Commands it registers on the bus, each a Starlark script composing
    /// core commands (P6b; valid ones — invalid ones are in `errors`).
    pub commands: Vec<crate::extension::extension_commands::ExtensionCommand>,
    /// Durable host operations declared by this extension.
    pub jobs: Vec<jobs::JobDecl>,
    /// Named dataset needs this extension declares.
    pub ai_profiles: Vec<ai_profiles::AiProfileDecl>,
    /// Its own SQLite file and the folders it may use (`storage:`, `files:`).
    /// Host-side only.
    #[serde(default)]
    #[specta(skip)]
    pub storage: storage::ExtensionStorage,
    /// Action points it declares (`action_points:`; valid ones).
    pub action_points: Vec<action_points::ActionPointDecl>,
    /// Shared models it declares, fills and adds fields to (`models:`,
    /// `fills:`, `fields:`; valid ones). Host-side only.
    #[serde(default)]
    #[specta(skip)]
    pub shared_models: shared_models::Declared,
    /// Its `version:` (semver), when it declares one; required to share.
    pub version: Option<String>,
    /// Its contributions as descriptors (`extensions::descriptors`): the
    /// kinds that have moved onto them so far.
    pub contributions: Vec<oxplow_domain::contribution::Descriptor>,
    /// Validated non-secret settings declaration, not resolved values or grants.
    #[serde(default)]
    pub configuration: Option<config_schema::ConfigurationFile>,
    #[serde(default)]
    pub public_contracts: public_contracts::PublicContracts,
    /// Where its files came from.
    #[serde(default)]
    pub deployment: Deployment,
    /// What its manifest declares it may reach beyond the baseline
    /// (`permissions:`).
    #[serde(default)]
    pub permissions: Permissions,
    /// The other extensions it needs on (`requires:`).
    #[serde(default)]
    pub requires: Vec<String>,
    /// What a deploy builds before it copies (`build:`).
    #[serde(default)]
    pub build: Option<manifest_v2::Build>,
    /// What it waits on a person for when it is on but undeployed: the
    /// permissions its source would add, one line each
    /// ([`Permissions::added_over`]), and its build command when it has one
    /// (`extension_deploy::build_line`): what its deploy will ask.
    #[serde(default)]
    pub pending: Vec<String>,
    /// It is the team's: the project's own list names it
    /// (`oxplow.extension.share`).
    #[serde(default)]
    pub shared: bool,
}

/// Diagnostics as a dataset lists them (`v_extension.errors`): each one's
/// fields, and `shown`, the line a person reads — rendered under `root`,
/// the folder they edit.
pub fn listed(root: &str, diagnostics: &[Diagnostic]) -> serde_json::Value {
    serde_json::Value::Array(
        diagnostics
            .iter()
            .map(|d| {
                let mut v = serde_json::to_value(d).unwrap_or_default();
                if let Some(o) = v.as_object_mut() {
                    o.insert("shown".into(), serde_json::Value::String(d.render(root)));
                }
                v
            })
            .collect(),
    )
}

impl Extension {
    /// The views of its entities a collector that reads repo files writes
    /// ([`collector_reads_files`]): file-derived.
    pub fn file_entity_views(&self) -> BTreeSet<String> {
        self.collectors
            .iter()
            .filter(|c| collector_reads_files(c))
            .flat_map(|c| &c.entities)
            .map(|e| oxplow_config::collectors::entity_view_name(&self.namespace, &e.name))
            .collect()
    }

    /// The dataset views it exports (an `exports:` entry not `private`):
    /// another extension may read one that is file-derived.
    pub fn shared_views(&self) -> BTreeSet<String> {
        self.public_contracts
            .exports
            .iter()
            .filter(|e| {
                e.visibility != public_contracts::Visibility::Private
                    && e.contribution.kind == oxplow_domain::contribution::ContributionKind::Dataset
            })
            .map(|e| {
                oxplow_config::collectors::entity_view_name(
                    &e.contribution.namespace,
                    &e.contribution.local,
                )
            })
            .collect()
    }

    /// The views it exports whose rows come from repo files its collectors
    /// read: a file entity, or one of its datasets that refs one (to a
    /// fixed point). Each shares those rows with every other extension.
    pub fn shared_file_views(&self) -> BTreeSet<String> {
        let shared = self.shared_views();
        let mut from_files = self.file_entity_views();
        let view_of = |name: &str| match name.split_once('/') {
            Some((ns, n)) => oxplow_config::collectors::entity_view_name(ns, n),
            None => oxplow_config::collectors::entity_view_name(&self.namespace, name),
        };
        loop {
            let before = from_files.len();
            for d in &self.datasets {
                let refs = oxplow_db::sql_tokens::calls(&d.sql, "ref").unwrap_or_default();
                let reads_files = refs.iter().any(|call| {
                    call.args
                        .first()
                        .and_then(|a| oxplow_db::sql_tokens::string_literal(a))
                        .is_some_and(|name| from_files.contains(&view_of(&name)))
                });
                if reads_files {
                    from_files.insert(view_of(&d.decl.name));
                }
            }
            if from_files.len() == before {
                break;
            }
        }
        from_files.intersection(&shared).cloned().collect()
    }

    /// Its datasets as the compiler takes them, with `config`.
    pub fn compiled_datasets(
        &self,
        config: Option<serde_json::Value>,
    ) -> oxplow_db::datasets::ExtensionDatasets {
        oxplow_db::datasets::ExtensionDatasets {
            extension: self.name.clone(),
            namespace: self.namespace.clone(),
            sources: self.datasets.clone(),
            config,
            file_entities: self.file_entity_views(),
            shares: self.shared_views(),
        }
    }

    /// The folder a person edits, that its diagnostics are shown under:
    /// the source when it was read from a deployed copy, else where it was
    /// read from.
    pub fn root(&self) -> &str {
        self.source.as_deref().unwrap_or(&self.path)
    }

    /// One of its diagnostics as the line a person reads.
    pub fn shown(&self, diagnostic: &Diagnostic) -> String {
        diagnostic.render(self.root())
    }

    /// Its `diagnostics` as a dataset lists them ([`listed`]).
    pub fn listed(&self, diagnostics: &[Diagnostic]) -> serde_json::Value {
        listed(self.root(), diagnostics)
    }

    /// Its declared configuration with no project or personal override: what a
    /// check, which reads no stored settings, compiles `config()` reads against.
    pub fn default_configuration(&self) -> Option<serde_json::Value> {
        self.configuration
            .as_ref()
            .and_then(|declared| declared.resolve(&self.namespace, None, None).ok())
            .map(|resolved| resolved.values)
    }

    /// The project's own: not one that ships with oxplow. Only it may run
    /// its own programs to record facts and parse reports, under the
    /// permissions a person approved when it was deployed.
    pub fn is_own(&self) -> bool {
        self.origin == "project"
    }
}

/// A page another extension's page shows at one of its slots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PageSlot {
    /// The page whose slot it is (`<extension>/<slug>`).
    pub host: String,
    /// The slot's name in that page.
    pub slot: String,
    /// The page mounted (`<extension>/<slug>`).
    pub page: String,
    /// Where among the slot's siblings; none: at the slot.
    pub at: Option<SlotAt>,
    pub title: Option<String>,
    pub size: Option<TileSize>,
}

impl PageSlot {
    /// Its contribution id among the extension's slot mounts: the `n`th
    /// (`<host>.<slot>-<n>`, `/` → `.`).
    pub fn local_id(&self, n: usize) -> String {
        format!("{}.{}-{n}", self.host.replace('/', "."), self.slot)
    }
}

/// What an extension adds to the core UI (`ui:` in its manifest).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionUi {
    /// Pages mounted at other pages' slots (valid ones).
    #[serde(default)]
    pub page_slots: Vec<PageSlot>,
    /// Labels from its datasets on core refs (valid ones).
    pub decorators: Vec<decorators::UiDecorator>,
    /// Viz nodes that take the place of a core sub-component while its
    /// provider is the capability's active one (valid ones).
    pub replacements: Vec<replacements::UiReplacement>,
}

/// Load every extension of the project at `root` from its source:
/// bundled ones from their source when `root` has one (`extensionSources`,
/// or `.oxplow/extensions/<name>/`), else as they ship; every other one found
/// in `.oxplow/extensions/` or named by the settings. A source load is what
/// an author's sources would do ([`sources_on`]); what runs is the deployed
/// load ([`load_deployed`]).
pub fn load_extensions(root: &Path) -> Vec<Extension> {
    load_extensions_in(root, &Layout::in_checkout(root))
}

/// [`load_extensions`] of `root`'s sources, with `project`'s settings
/// saying which are on and where sources are — a stream's working copy
/// read under the main checkout's config.
pub fn load_extensions_in(root: &Path, project: &Layout) -> Vec<Extension> {
    load_sources_with_settings(root, project, oxplow_config::extension_settings(project))
}

pub(super) fn load_sources_with_settings(
    root: &Path,
    project: &Layout,
    settings: oxplow_config::ExtensionSettings,
) -> Vec<Extension> {
    let sources = load_sources(root, project, &settings);
    let settings = sources_on(settings, &sources);
    resolve_catalog(sources, &settings)
}

/// `settings` for a source load: every project source loaded is on unless
/// it was turned off (`oxplow.extensions.<name>.enabled: false`, at the local,
/// project or global level); for the extensions that ship with oxplow, the
/// settings decide as always.
pub(crate) fn sources_on(
    mut settings: oxplow_config::ExtensionSettings,
    sources: &[Extension],
) -> oxplow_config::ExtensionSettings {
    for ext in sources {
        let present = ext.origin == "project" && ext.deployment == Deployment::Source;
        if present && !settings.turned_off(&ext.name) && !settings.is_enabled(&ext.name) {
            settings.switches.insert(ext.name.clone(), true);
        }
    }
    settings
}

/// How a folder is shown: relative to `root` when inside it, else whole.
pub(crate) fn shown(root: &Path, dir: &Path) -> String {
    dir.strip_prefix(root)
        .map(|rel| rel.to_string_lossy().into_owned())
        .unwrap_or_else(|_| dir.to_string_lossy().into_owned())
}

/// Every extension name the project at `root` knows: the bundled ones, the
/// folders in `.oxplow/extensions/`, the names `extensionSources` points
/// at and the names listed as on. Bundled first, then the rest by name.
pub fn known_names(root: &Path, settings: &oxplow_config::ExtensionSettings) -> Vec<String> {
    let mut names: BTreeSet<String> = std::fs::read_dir(root.join(EXTENSIONS_DIR))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.extend(settings.sources.keys().cloned());
    names.extend(settings.enabled());
    let bundled = crate::bundled_extensions::BUNDLED
        .iter()
        .map(|b| b.name.to_string());
    let rest: Vec<String> = names
        .into_iter()
        .filter(|n| crate::bundled_extensions::find(n).is_none())
        .collect();
    bundled.chain(rest).collect()
}

/// A bundled extension as it ships, from its shipped deployment in
/// `project`'s store (written there the first time).
fn shipped(project: &Layout, b: &crate::bundled_extensions::BundledExtension) -> Extension {
    match crate::extension::extension_store::extract_shipped(project, b) {
        Ok(hash) => {
            let dir = crate::extension::extension_store::deployment_dir(project, b.name, &hash);
            Extension {
                deployment: Deployment::Shipped { hash },
                ..load_one(
                    &Disk(dir.clone()),
                    b.name,
                    &dir.to_string_lossy(),
                    "bundled",
                )
            }
        }
        Err(e) => Extension {
            errors: vec![Diagnostic::error(
                "activation.shipped_unwritable",
                format!(
                    "the copy that ships with oxplow couldn't be written to {}: {e}",
                    project.deployments().display()
                ),
            )],
            ..empty_extension(b.name, b.name, "bundled")
        },
    }
}

/// A warning for each contribution whose `when:` reads a setting with no
/// default: it isn't offered anywhere until a project or person sets it,
/// and nothing else says so.
fn whens_without_default(ext: &Extension, man: &str, manifest: &str) -> Vec<Diagnostic> {
    let defaults = ext.configuration.as_ref().map(|c| c.defaults());
    let skills = ext.skills.iter().map(|s| ("skills", &s.name, &s.when));
    let contexts = ext.contexts.iter().map(|c| ("context", &c.id, &c.when));
    let implementations = ext
        .implementations
        .iter()
        .map(|i| ("implementations", &i.id, &i.when));
    let advisories = ext
        .advisories
        .iter()
        .map(|a| ("advisories", &a.id, &a.when));
    skills
        .chain(contexts)
        .chain(implementations)
        .chain(advisories)
        .filter_map(|(block, id, when)| {
            let key = &when.as_ref()?.config;
            if defaults.as_ref().is_some_and(|d| d.pointer(key).is_some()) {
                return None;
            }
            let what = match block {
                "skills" => "skill",
                "implementations" => "implementation",
                "advisories" => "advisory",
                _ => "context",
            };
            Some(
                Diagnostic::warning(
                    "when.no_default",
                    format!(
                        "{what} `{id}`: `when` reads `{key}`, which has no default, so it is \
                         left out until a project or person sets it"
                    ),
                )
                .at(man, manifest_v2::line_under(manifest, block, id))
                .fix(format!(
                    "give `{key}` a `default` in `configuration.schema`"
                )),
            )
        })
        .collect()
}

/// The warning on a shipped extension whose name a project folder also has.
fn ignored_folder(folder: &str, name: &str) -> Diagnostic {
    Diagnostic::warning(
        "manifest.ignored_folder",
        format!(
            "{folder}: ignored — `{name}` ships with oxplow, which runs the copy built into it"
        ),
    )
    .fix("give the folder another name")
}

/// The extension named `name` in `extensions`, a load's list. A load holds
/// one entry per name (a project folder never stands in for an extension
/// that ships with oxplow), so this is the one lookup by name: nothing
/// tie-breaks on where an extension came from.
pub fn owner<'a>(extensions: &'a [Extension], name: &str) -> Option<&'a Extension> {
    extensions.iter().find(|ext| ext.name == name)
}

/// The namespace the extension in folder `dir` names its contributions in:
/// its manifest's `namespace:`, else `name`'s (`-` read as `_`), also when
/// it has no manifest yet.
pub fn namespace_in(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join("extension.yaml"))
        .ok()
        .and_then(|text| serde_yaml::from_str::<serde_yaml::Value>(&text).ok())
        .and_then(|m| m.get("namespace")?.as_str().map(str::to_string))
        .unwrap_or_else(|| oxplow_domain::contribution::extension_namespace(name))
}

/// The message for a page id nothing declares. `extensions` are (name,
/// namespace) pairs. When the id's first part is the name of one and not its namespace (`oxplow-custom/x` for
/// namespace `oxplow_custom`), it says the id probably meant. The wrong form
/// is never accepted as an alias.
pub fn no_page_message<'n>(
    id: &str,
    extensions: impl IntoIterator<Item = (&'n str, &'n str)>,
) -> String {
    let base = format!("no page `{id}`");
    let Some((first, slug)) = id.split_once('/') else {
        return format!("{base} (ids are `<namespace>/<slug>`; see `oxplow.page.find`, `v_page`)");
    };
    let meant = extensions
        .into_iter()
        .find(|(name, ns)| *name == first && *ns != first)
        .map(|(_, ns)| ns);
    if let Some(ns) = meant {
        format!(
            "{base}: ids use the extension's namespace (its name, dashes as underscores), `{ns}/{slug}`"
        )
    } else {
        format!(
            "{base} (ids are `<namespace>/<slug>`, the namespace being the extension's name with dashes as underscores; see `oxplow.page.find`, `v_page`)"
        )
    }
}

/// The (name, namespace) of each extension source in `checkout`.
pub fn source_names(project: &Layout, checkout: &Path) -> Vec<(String, String)> {
    let settings = oxplow_config::extension_settings(project);
    let listed = std::fs::read_dir(checkout.join(EXTENSIONS_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok());
    let names: BTreeSet<String> = settings.sources.keys().cloned().chain(listed).collect();
    names
        .into_iter()
        .map(|name| {
            let ns = namespace_in(&settings.source(checkout, &name), &name);
            (name, ns)
        })
        .collect()
}

/// The extension in `checkout` (its sources, where the project's settings
/// put them) that declares page file `<namespace>/<slug>`: whose draft a
/// draft run of that page reads.
pub fn source_declaring_page(project: &Layout, checkout: &Path, id: &str) -> Option<String> {
    let (namespace, slug) = id.split_once('/')?;
    let settings = oxplow_config::extension_settings(project);
    let listed = std::fs::read_dir(checkout.join(EXTENSIONS_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok());
    let names: BTreeSet<String> = settings.sources.keys().cloned().chain(listed).collect();
    names.into_iter().find(|name| {
        let dir = settings.source(checkout, name);
        namespace_in(&dir, name) == namespace
            && crate::pages::schema::PageKind::ALL
                .iter()
                .any(|k| dir.join(k.folder()).join(format!("{slug}.yaml")).is_file())
    })
}

/// Settings are the namespace's: the extensions sharing one that declare
/// `configuration:` each get the one declaration of them all
/// (`config_schema::merge`). A disabled one's keys are in it too: the
/// stored settings outlive its being off (bundled's review policy with
/// bundled off), and a layer holding them must still read, or every setting
/// of the namespace would fail closed. One at another version, or declaring
/// a key an earlier one does, is a load error and has none.
fn share_configuration(extensions: &mut [Extension]) {
    let mut namespaces: Vec<String> = extensions
        .iter()
        .filter(|e| e.configuration.is_some())
        .map(|e| e.namespace.clone())
        .collect();
    namespaces.sort();
    namespaces.dedup();
    for namespace in namespaces {
        let at: Vec<usize> = (0..extensions.len())
            .filter(|&i| {
                let e = &extensions[i];
                e.namespace == namespace && e.configuration.is_some()
            })
            .collect();
        if at.len() < 2 {
            continue;
        }
        let declarations: Vec<(String, config_schema::ConfigurationFile)> = at
            .iter()
            .filter_map(|&i| {
                let e = &extensions[i];
                Some((e.name.clone(), e.configuration.clone()?))
            })
            .collect();
        let borrowed: Vec<(&str, &config_schema::ConfigurationFile)> =
            declarations.iter().map(|(n, d)| (n.as_str(), d)).collect();
        let merged = config_schema::merge(&borrowed);
        let refused: BTreeSet<usize> = merged.problems.iter().map(|(i, _)| *i).collect();
        for (n, &i) in at.iter().enumerate() {
            let ext = &mut extensions[i];
            if refused.contains(&n) {
                ext.configuration = None;
            } else {
                ext.configuration.clone_from(&merged.declaration);
            }
        }
        for (n, problem) in merged.problems {
            extensions[at[n]].errors.push(
                Diagnostic::error("configuration.shared", problem)
                    .at("extension.yaml", None)
                    .fix("declare one version, and give each setting one extension"),
            );
        }
    }
    // A Settings category id is one namespace's: the first by name keeps it.
    let mut order: Vec<usize> = (0..extensions.len()).collect();
    order.sort_by(|&a, &b| extensions[a].namespace.cmp(&extensions[b].namespace));
    let mut owners: BTreeMap<String, String> = BTreeMap::new();
    for i in order {
        let namespace = extensions[i].namespace.clone();
        let Some(declaration) = extensions[i].configuration.as_mut() else {
            continue;
        };
        let mut taken = Vec::new();
        declaration.categories.retain(|id, _| match owners.get(id) {
            Some(owner) if *owner != namespace => {
                taken.push((id.clone(), owner.clone()));
                false
            }
            _ => {
                owners.insert(id.clone(), namespace.clone());
                true
            }
        });
        for (id, owner) in taken {
            extensions[i].errors.push(
                Diagnostic::error(
                    "configuration.shared",
                    format!(
                        "Settings category `{id}` is also `{owner}`'s, which declares it first"
                    ),
                )
                .at("extension.yaml", None)
                .fix("name your own category, or use theirs in `x-category` without declaring it"),
            );
        }
    }
}

/// The extension among `extensions` that declares `id`: the one in its
/// namespace whose contributions hold it, else the namespace's only
/// extension (a namespace other than `oxplow` is one extension's).
pub fn declarer<'a>(
    extensions: &'a [Extension],
    id: &oxplow_domain::contribution::ContributionId,
) -> Option<&'a Extension> {
    let in_namespace = || extensions.iter().filter(|e| e.namespace == id.namespace);
    in_namespace()
        .find(|e| e.contributions.iter().any(|d| d.id == *id))
        .or_else(|| {
            let mut all = in_namespace();
            let only = all.next();
            all.next().is_none().then_some(only).flatten()
        })
}

/// A listed extension that has nothing to run here.
fn listed_only(name: &str, path: &str, deployment: Deployment) -> Extension {
    Extension {
        enabled: false,
        deployment,
        ..empty_extension(name, path, "project")
    }
}

pub(crate) fn origin_of(name: &str) -> &'static str {
    if crate::bundled_extensions::find(name).is_some() {
        "bundled"
    } else {
        "project"
    }
}

pub(super) fn load_sources(
    root: &Path,
    project: &Layout,
    settings: &oxplow_config::ExtensionSettings,
) -> Vec<Extension> {
    let mut out = Vec::new();
    for name in known_names(root, settings) {
        let dir = settings.source(root, &name);
        // A shipped oxplow runs the copy of its own extensions built into
        // it: a folder with that name stands in for nothing.
        if let Some(b) = crate::bundled_extensions::shipped(&name, settings) {
            let mut ext = shipped(project, b);
            if dir.is_dir() {
                ext.warnings.push(ignored_folder(&shown(root, &dir), &name));
            }
            out.push(ext);
        } else if dir.is_dir() {
            out.push(load_one(
                &Disk(dir.clone()),
                &name,
                &shown(root, &dir),
                origin_of(&name),
            ));
        } else if settings.is_enabled(&name) {
            out.push(listed_only(&name, &shown(root, &dir), Deployment::NotHere));
        }
    }
    for ext in &mut out {
        locate(ext, root, settings);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.origin.cmp(&b.origin)));
    out
}

/// Load the extensions the project at `project` runs: each one's
/// deployment in `live` (`name → hash`), a bundled one without a
/// deployment as it ships, and the rest it knows listed but not run
/// (undeployed when its source is here, not here otherwise).
pub fn load_deployed(
    project: &Layout,
    settings: &oxplow_config::ExtensionSettings,
    live: &BTreeMap<String, String>,
) -> Vec<Extension> {
    let mut names = known_names(project.checkout(), settings);
    for name in live.keys() {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    let mut out: Vec<Extension> = names
        .iter()
        .filter_map(|name| {
            if let Some(hash) = live.get(name) {
                let dir = crate::extension::extension_store::deployment_dir(project, name, hash);
                return Some(Extension {
                    deployment: Deployment::Deployed { hash: hash.clone() },
                    ..load_one(
                        &Disk(dir.clone()),
                        name,
                        &dir.to_string_lossy(),
                        origin_of(name),
                    )
                });
            }
            if let Some(b) = crate::bundled_extensions::shipped(name, settings) {
                return Some(shipped(project, b));
            }
            let source = settings.source(project.checkout(), name);
            if source.is_dir() {
                let loaded = load_extension_at(&source, name);
                // One turned off waits on nobody: it stays off by choice, and
                // its deploy still asks whatever it asks if it is turned on.
                let mut pending = Vec::new();
                if settings.is_enabled(name) || crate::bundled_extensions::is_required(name) {
                    pending = loaded.permissions.added_over(&Permissions::default());
                    if let Some(build) = &loaded.build {
                        pending.push(crate::extension::extension_deploy::build_line(
                            &build.run,
                            &shown(project.checkout(), &source),
                        ));
                    }
                }
                Some(Extension {
                    pending,
                    permissions: loaded.permissions,
                    ..listed_only(
                        name,
                        &shown(project.checkout(), &source),
                        Deployment::Undeployed,
                    )
                })
            } else if settings.is_enabled(name) || crate::bundled_extensions::is_required(name) {
                Some(listed_only(
                    name,
                    &shown(project.checkout(), &source),
                    Deployment::NotHere,
                ))
            } else {
                None
            }
        })
        .collect();
    let project_overrides = oxplow_config::settings::read_layer(
        project,
        project.checkout(),
        oxplow_config::settings::Level::Project,
    )
    .unwrap_or_default();
    for ext in &mut out {
        ext.shared = project_overrides
            .get(&format!("oxplow.extensions.{}.enabled", ext.name))
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        locate(ext, project.checkout(), settings);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.origin.cmp(&b.origin)));
    resolve_catalog(out, settings)
}

/// Fill in where each of `ext`'s pages comes from: the deployment it
/// runs, and its source file when the source is here.
fn locate(ext: &mut Extension, project: &Path, settings: &oxplow_config::ExtensionSettings) {
    let deployment = ext.deployment.hash().map(str::to_string);
    let dir = settings.source(project, &ext.name);
    // A shipped copy has no source here: a folder with its name is ignored.
    let shipped = matches!(ext.deployment, Deployment::Shipped { .. });
    let source = (!shipped && dir.is_dir()).then(|| shown(project, &dir));
    // What it reports is shown under the source folder, the one to edit,
    // not the copy that runs.
    ext.source = source.clone().filter(|s| *s != ext.path);
    for page in &mut ext.page_files {
        let file = page.origin.running.rsplit('/').next().unwrap_or_default();
        let at = source
            .as_ref()
            .map(|dir| format!("{dir}/{}/{file}", page.kind.folder()));
        let running_uri = deployment.as_deref().map(|hash| {
            crate::filesystems::extensions::page_running_uri(&ext.name, page.kind, file, hash)
        });
        let mut place = |o: &mut PageProvenance| {
            o.source = at.clone();
            o.deployment = deployment.clone();
            o.running_uri = running_uri.clone();
        };
        place(&mut page.origin);
        page.view.for_each_origin(&mut place);
        if let Some(rail) = page.rail.as_mut() {
            rail.for_each_origin(&mut place);
        }
    }
}

/// `rel` is `dir` or inside it, by `/` segments.
fn under(dir: &str, rel: &str) -> bool {
    let dir: Vec<&str> = dir.trim_end_matches('/').split('/').collect();
    let rel: Vec<&str> = rel.trim_end_matches('/').split('/').collect();
    rel.starts_with(&dir)
}

/// Extensions whose `requires` lead back to themselves could never be
/// turned on: each member of the cycle is an error naming the next.
fn refuse_requires_cycles(out: &mut [Extension]) {
    let requires: BTreeMap<String, Vec<String>> = out
        .iter()
        .map(|e| (e.name.clone(), e.requires.clone()))
        .collect();
    for ext in out.iter_mut() {
        for next in &ext.requires {
            // Walk on from `next`; reaching `ext` again is a cycle.
            let mut seen = vec![next.as_str()];
            let mut i = 0;
            let mut back = false;
            while i < seen.len() {
                for r in requires.get(seen[i]).into_iter().flatten() {
                    if *r == ext.name {
                        back = true;
                    } else if !seen.contains(&r.as_str()) {
                        seen.push(r.as_str());
                    }
                }
                i += 1;
            }
            if back {
                ext.errors.push(
                    Diagnostic::error(
                        "requires.cycle",
                        format!("it requires `{next}`, which requires it back"),
                    )
                    .at("extension.yaml", None),
                );
            }
        }
    }
}

/// Whether the settings leave `name` off. A required extension is never off.
pub(crate) fn is_off(settings: &oxplow_config::ExtensionSettings, name: &str) -> bool {
    !crate::bundled_extensions::is_required(name) && !settings.is_enabled(name)
}

pub(super) fn resolve_catalog(
    mut out: Vec<Extension>,
    settings: &oxplow_config::ExtensionSettings,
) -> Vec<Extension> {
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.origin.cmp(&b.origin)));
    refuse_requires_cycles(&mut out);
    let mut out: Vec<Extension> = out
        .into_iter()
        .map(|mut e| {
            if is_off(settings, &e.name) {
                e.enabled = false;
            }
            e
        })
        .collect();
    public_contracts::stage(&mut out);
    crate::extension::extension_commands::refuse_shared_namespaces(&mut out);
    share_configuration(&mut out);
    crate::extension::extension_commands::refuse_duplicate_tools(&mut out);
    crate::extension::extension_commands::check_about_when(&mut out);
    for ext in &mut out {
        ext.contributions.retain(|descriptor| {
            descriptor.id.kind != oxplow_domain::contribution::ContributionKind::Command
                || ext
                    .commands
                    .iter()
                    .any(|command| descriptor.global.as_deref() == Some(&command.name))
        });
    }
    descriptors::check_catalog(&mut out);
    warn_unplaced_mounts(&mut out);
    check_cross_refs(&mut out);
    public_contracts::activate(&mut out);
    let out: Vec<Extension> = out
        .into_iter()
        .map(|mut ext| {
            if ext.public_contracts.blocked {
                clear_contributions(&mut ext);
            }
            apply_disabled(ext, settings)
        })
        .collect();
    out
}

/// The page and viz actions of `ext` that name an action point (`point:`)
/// none of `known` declares: a warning each, since the point's owner loads
/// on its own and may be off — the action then does nothing, and says so
/// when pressed.
fn unknown_action_points(
    ext: &Extension,
    known: &std::collections::BTreeSet<String>,
) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for page in &ext.page_files {
        let node_actions = page.nodes().into_iter().filter_map(|n| match &n.kind {
            crate::pages::schema::NodeKind::Viz { config, .. } => Some(&config.actions),
            _ => None,
        });
        for actions in std::iter::once(&page.actions).chain(node_actions) {
            for a in actions {
                let Some(point) = a.point.as_deref().filter(|p| !known.contains(*p)) else {
                    continue;
                };
                out.push(
                    Diagnostic::warning(
                        "action.unknown_point",
                        format!(
                            "page `{}`: action `{}` runs action point `{point}`, which no enabled \
                             extension declares; it does nothing until one does",
                            page.slug, a.id
                        ),
                    )
                    .at(relative_to(&ext.path, &page.origin.running), None)
                    .fix("enable the extension that declares it, or check the name"),
                );
            }
        }
    }
    out
}

/// A slot mount whose host page isn't loaded, or has no slot by that name,
/// shows nowhere: a warning on the mounting extension (the host may only
/// be off).
fn warn_unplaced_mounts(out: &mut [Extension]) {
    let slots: BTreeMap<String, Vec<String>> = out
        .iter()
        .filter(|e| e.enabled)
        .flat_map(|e| e.page_files.iter())
        .map(|p| {
            let names = p
                .nodes()
                .into_iter()
                .filter_map(|n| match &n.kind {
                    crate::pages::schema::NodeKind::Slot { name } => Some(name.clone()),
                    _ => None,
                })
                .collect();
            (p.id.clone(), names)
        })
        .collect();
    for ext in out.iter_mut().filter(|e| e.enabled) {
        let warnings: Vec<Diagnostic> = ext
            .ui
            .page_slots
            .iter()
            .filter_map(|m| match slots.get(&m.host) {
                None => Some(
                    Diagnostic::warning(
                        "slot.host_not_loaded",
                        format!(
                            "slot `{}.{}` mounts `{}` on page `{}`, which isn't loaded; it shows nowhere",
                            m.host, m.slot, m.page, m.host
                        ),
                    )
                    .at("extension.yaml", None),
                ),
                Some(names) if !names.contains(&m.slot) => Some(
                    Diagnostic::warning(
                        "slot.unknown",
                        format!(
                            "page `{}` has no slot `{}` (its slots: {}); `{}` shows nowhere",
                            m.host,
                            m.slot,
                            if names.is_empty() { "none".to_string() } else { names.join(", ") },
                            m.page
                        ),
                    )
                    .at("extension.yaml", None),
                ),
                Some(_) => None,
            })
            .collect();
        ext.warnings.extend(warnings);
    }
    let points: std::collections::BTreeSet<String> = out
        .iter()
        .filter(|e| e.enabled)
        .flat_map(|e| e.action_points.iter().map(|p| p.id.clone()))
        .collect();
    for ext in out.iter_mut().filter(|e| e.enabled) {
        let found = unknown_action_points(ext, &points);
        ext.warnings.extend(found);
    }
}

/// Where page file `id` is drawn: the pages that embed it or expand a row
/// into it, the panels that show it, and the slots it is mounted at — what
/// to open instead of a part, which has no tab of its own.
pub fn hosts_of(extensions: &[Extension], id: &str) -> Vec<String> {
    use crate::pages::refs::{refs, split, RefSite};
    let mut out = Vec::new();
    for ext in extensions.iter().filter(|e| e.enabled) {
        for page in &ext.page_files {
            let hosts = refs(page).into_iter().any(|(site, target)| {
                matches!(site, RefSite::Embed { .. } | RefSite::Expand { .. })
                    && split(&target).0 == id
            });
            if hosts {
                out.push(format!("page `{}`", page.id));
            }
        }
        for panel in &ext.panels {
            let parts = [
                Some(&panel.body),
                panel.collapsed.as_ref(),
                panel.count.as_ref(),
                panel.badge.as_ref(),
            ];
            if parts.into_iter().flatten().any(|p| p == id) {
                out.push(format!("panel `{}`", panel.id));
            }
        }
        for mount in &ext.ui.page_slots {
            if mount.page == id {
                out.push(format!("page `{}` (slot `{}`)", mount.host, mount.slot));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// What a page names in another extension, checked once every extension
/// is loaded: one of the wrong kind for the place is an error on the
/// page's extension and the page is dropped (`pages::refs::kind_problem`,
/// the rule its own extension's targets met at load); one no enabled
/// extension has is a warning — the other may only be off — and the
/// link, option list or embed shows nowhere.
fn check_cross_refs(out: &mut [Extension]) {
    let known: BTreeMap<String, crate::pages::schema::PageKind> = out
        .iter()
        .filter(|e| e.enabled)
        .flat_map(|e| e.page_files.iter().map(|p| (p.id.clone(), p.kind)))
        .collect();
    // The loaders whose rows came from repo files, as a reference names
    // them (`<page>#<loader>`, and `<page>` for its default loader), each
    // with the extension that read them: another can't read their rows.
    // A loader reads them when it greps, takes another page's loader that
    // does, or reads one of its own page's that does: to a fixed point,
    // since a page can take a loader of a page later in the list.
    let mut tainted: BTreeSet<String> = BTreeSet::new();
    loop {
        let before = tainted.len();
        for page in out.iter().filter(|e| e.enabled).flat_map(|e| &e.page_files) {
            for decl in &page.loaders {
                let named = format!("{}#{}", page.id, decl.name);
                let reads = decl.reads_files
                    || matches!(&decl.loader, crate::pages::schema::Loader::Page { page: p, loader: l, .. }
                        if tainted.contains(&format!("{p}#{l}")))
                    || decl
                        .reads_loaders
                        .iter()
                        .any(|n| tainted.contains(&format!("{}#{n}", page.id)));
                if reads {
                    tainted.insert(named);
                }
            }
        }
        if tainted.len() == before {
            break;
        }
    }
    let mut file_rows: BTreeMap<String, (String, String)> = BTreeMap::new();
    for ext in out.iter().filter(|e| e.enabled) {
        for page in &ext.page_files {
            let reads = |d: &&crate::pages::schema::LoaderDecl| {
                tainted.contains(&format!("{}#{}", page.id, d.name))
            };
            for decl in page.loaders.iter().filter(reads) {
                let named = format!("{}#{}", page.id, decl.name);
                file_rows.insert(named.clone(), (named, ext.name.clone()));
            }
            if let Some(decl) = page.default_loader().filter(reads) {
                let named = format!("{}#{}", page.id, decl.name);
                file_rows.insert(page.id.clone(), (named, ext.name.clone()));
            }
        }
    }
    for ext in out.iter_mut().filter(|e| e.enabled) {
        let root = ext.path.clone();
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        // Its own pages were checked as it loaded (`page_ref_problem`).
        let own: BTreeSet<String> = ext.page_files.iter().map(|p| p.id.clone()).collect();
        ext.page_files.retain(|page| {
            let at = oxplow_domain::diagnostic::relative_to(&root, &page.origin.running);
            let mut keep = true;
            for (site, target) in crate::pages::refs::refs(page) {
                let (id, _) = crate::pages::refs::split(&target);
                if own.contains(id) {
                    continue;
                }
                use crate::pages::refs::RefSite;
                let rows_of = match &site {
                    RefSite::PageLoader { loader } => {
                        match page.loader(loader).map(|d| &d.loader) {
                            Some(crate::pages::schema::Loader::Page { loader: taken, .. }) => {
                                Some(format!("{id}#{taken}"))
                            }
                            _ => None,
                        }
                    }
                    RefSite::OptionsFrom { .. }
                    | RefSite::FormFrom { .. }
                    | RefSite::FormChoices { .. } => Some(target.clone()),
                    _ => None,
                };
                if let Some((named, owner)) = rows_of.and_then(|r| file_rows.get(&r)) {
                    let (page_id, loader) = named.split_once('#').unwrap_or((named, ""));
                    errors.push(
                        Diagnostic::error(
                            "page.invalid_ref",
                            format!(
                                "{}: {}",
                                site.what(),
                                crate::pages::schema::Page::file_rows_refusal(
                                    page_id, loader, owner
                                )
                            ),
                        )
                        .at(at, None),
                    );
                    keep = false;
                    continue;
                }
                match known.get(id) {
                    Some(kind) if !site.needs().allows(*kind) => {
                        errors.push(
                            Diagnostic::error(
                                "page.invalid_ref",
                                format!(
                                    "{} names `{id}`, {} of another extension: it takes {}",
                                    site.what(),
                                    kind.article(),
                                    site.needs().words()
                                ),
                            )
                            .at(at, None),
                        );
                        keep = false;
                    }
                    Some(_) => {}
                    None => warnings.push(
                        Diagnostic::warning(
                            "page.ref_not_loaded",
                            format!(
                                "{} names `{id}`, which isn't loaded; it shows nowhere",
                                site.what()
                            ),
                        )
                        .at(at, None),
                    ),
                }
            }
            keep
        });
        ext.errors.extend(errors);
        ext.warnings.extend(warnings);
    }
}

/// A catalog block's error as the manifest's, not project.yaml's.
fn manifest_message(e: oxplow_config::ConfigError) -> String {
    match e {
        oxplow_config::ConfigError::Invalid(m) => m,
        other => other.to_string(),
    }
}

/// A `measures:` / `metrics:` block as typed entries.
fn parse_block<T: serde::de::DeserializeOwned>(
    v: Option<serde_yaml::Value>,
) -> Result<Option<Vec<T>>, String> {
    v.map(|v| serde_yaml::from_value(v).map_err(|e| e.to_string()))
        .transpose()
}

/// The folder a person edits for extension `name` in the checkout at `root`
/// (`extensions/oxplow-foundation`, `.oxplow/extensions/mine`), as the
/// diagnostics of a check or a test are shown under it; none when the
/// checkout has no source for it. A throwaway oxplow that tests one that
/// ships with oxplow runs the copy built into it, so what it read is not
/// where its problems get fixed.
pub fn source_root(root: &Path, name: &str) -> Option<String> {
    let source =
        oxplow_config::extension_settings(&crate::boot::local_state::layout_for_reading(root))
            .source(root, name);
    source
        .join("extension.yaml")
        .is_file()
        .then(|| shown(root, &source))
}

/// Where `name`'s files are for a preview in the checkout at `root`: its
/// source when the checkout has one, else, for an extension that ships with
/// oxplow, its shipped deployment in `project`'s store.
pub fn source_or_shipped(project: &Layout, root: &Path, name: &str) -> String {
    let settings = oxplow_config::extension_settings(project);
    if let Some(b) = crate::bundled_extensions::shipped(name, &settings) {
        if let Ok(hash) = crate::extension::extension_store::extract_shipped(project, b) {
            return crate::extension::extension_store::deployment_dir(project, name, &hash)
                .to_string_lossy()
                .into_owned();
        }
    }
    shown(root, &settings.source(root, name))
}

/// Extension `name` alone, from its default source folder under `root`
/// (`.oxplow/extensions/<name>/`).
pub fn load_project_extension(root: &Path, name: &str) -> Extension {
    let rel = format!("{EXTENSIONS_DIR}/{name}");
    load_one(&Disk(root.join(&rel)), name, &rel, origin_of(name))
}

/// Extension `name` alone, from the folder `dir` (its source, or a copy
/// laid out like one).
pub fn load_extension_at(dir: &Path, name: &str) -> Extension {
    load_one(
        &Disk(dir.to_path_buf()),
        name,
        &dir.to_string_lossy(),
        origin_of(name),
    )
}

/// A file inside the extension whose listed `path` is `path` (its
/// folder), e.g. a collector's script. `None` when there's no such file.
pub fn read_extension_file(root: &Path, path: &str, rel: &str) -> Option<String> {
    if !oxplow_domain::service::valid_path(rel) {
        return None;
    }
    files_at(root, path).ok()?.read(rel)
}

/// The most an extension file read from disk may hold.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// The files at an extension's `path` as a listing gives it: the folder
/// `project_dir/path` on disk (an absolute `path`, a deployment's, is
/// itself) — one resolver, so what an approval covers is read the same way
/// wherever the extension lives.
pub(crate) fn files_at(project_dir: &Path, path: &str) -> std::io::Result<Box<dyn ExtensionFiles>> {
    Ok(Box::new(Disk(project_dir.join(path))))
}

/// Where an extension's files come from: a folder on disk, or one
/// revision's in memory.
pub(crate) trait ExtensionFiles {
    /// Contents of a file, by path inside the extension folder.
    fn read(&self, rel: &str) -> Option<String>;
    /// Every file's path inside the extension folder (`/`-separated), what
    /// an approval covers. On disk, dot-files included and macOS's
    /// `.DS_Store` left out; a symlink is an error — its target isn't what
    /// was approved, and can change freely.
    fn paths(&self) -> std::io::Result<Vec<String>>;
    /// A file's bytes, by path inside the extension folder.
    fn bytes(&self, rel: &str) -> std::io::Result<Vec<u8>>;
    /// File names directly inside `dir` (e.g. `pages`).
    fn list(&self, dir: &str) -> Vec<String>;
    /// What the folder `rel` holds, for a custom component's bundle;
    /// `None` when it isn't a folder (or the files aren't on disk).
    fn bundle_stat(&self, rel: &str) -> custom_components::BundleLook;
}

pub(crate) struct Disk(pub(crate) std::path::PathBuf);

impl Disk {
    fn checked_path(&self, rel: &str) -> std::io::Result<std::path::PathBuf> {
        if !rel.is_empty() && !oxplow_domain::service::valid_path(rel) {
            return Err(std::io::Error::other(
                "extension path must be relative without traversal",
            ));
        }
        let mut path = self.0.clone();
        if std::fs::symlink_metadata(&path)?.file_type().is_symlink() {
            return Err(std::io::Error::other("extension folder is a symlink"));
        }
        for segment in rel
            .trim_end_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
        {
            path.push(segment);
            if std::fs::symlink_metadata(&path)?.file_type().is_symlink() {
                return Err(std::io::Error::other("extension path contains a symlink"));
            }
        }
        Ok(path)
    }
}

impl ExtensionFiles for Disk {
    fn read(&self, rel: &str) -> Option<String> {
        String::from_utf8(self.bytes(rel).ok()?).ok()
    }
    fn paths(&self) -> std::io::Result<Vec<String>> {
        let mut out = Vec::new();
        for entry in walkdir::WalkDir::new(&self.0).follow_links(false) {
            let entry = entry.map_err(std::io::Error::other)?;
            if entry.path_is_symlink() {
                return Err(std::io::Error::other(format!(
                    "{} is a symlink; a program's folder can't contain symlinks to be approved \
                     (copy the file in instead)",
                    entry.path().display()
                )));
            }
            if !entry.file_type().is_file() && !entry.file_type().is_dir() {
                return Err(std::io::Error::other(format!(
                    "{} is not a regular file or directory",
                    entry.path().display()
                )));
            }
            if entry.file_type().is_file() && entry.file_name() != ".DS_Store" {
                let rel = entry.path().strip_prefix(&self.0).unwrap_or(entry.path());
                out.push(rel.to_string_lossy().into_owned());
            }
        }
        Ok(out)
    }
    fn bytes(&self, rel: &str) -> std::io::Result<Vec<u8>> {
        use std::io::Read;

        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(self.checked_path(rel)?)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::other(
                "extension path is not a regular file",
            ));
        }
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(std::io::Error::other(
                "extension file exceeds the 16 MiB limit",
            ));
        }
        Ok(bytes)
    }
    fn list(&self, dir: &str) -> Vec<String> {
        let Ok(path) = self.checked_path(dir) else {
            return Vec::new();
        };
        std::fs::read_dir(path)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter_map(|e| e.file_name().into_string().ok())
                    .collect()
            })
            .unwrap_or_default()
    }
    fn bundle_stat(&self, rel: &str) -> custom_components::BundleLook {
        // `stat_bundle` never follows a symlink and reports one (the folder
        // itself included), so a symlinked bundle says so rather than
        // looking absent; only the path's shape is checked here.
        if !oxplow_domain::service::valid_path(rel) {
            return custom_components::BundleLook::Absent;
        }
        match custom_components::stat_bundle(&self.0.join(rel)) {
            Some(stat) => custom_components::BundleLook::Found(stat),
            None => custom_components::BundleLook::Absent,
        }
    }
}

/// An extension's files held in memory — one revision's (P8.C1): paths
/// inside the extension folder → their text.
pub struct Tree(std::collections::BTreeMap<String, String>);

impl Tree {
    pub fn new(files: impl IntoIterator<Item = (String, String)>) -> Self {
        Self(files.into_iter().collect())
    }

    /// A file's text, by path inside the extension folder.
    pub fn file(&self, rel: &str) -> Option<String> {
        self.0.get(rel).cloned()
    }

    /// The extension these files load as, its paths shown under `rel`.
    pub fn load(&self, name: &str, rel: &str) -> Extension {
        load_one(self, name, rel, "project")
    }
}

impl ExtensionFiles for Tree {
    fn read(&self, rel: &str) -> Option<String> {
        self.0.get(rel).cloned()
    }
    fn paths(&self) -> std::io::Result<Vec<String>> {
        Ok(self.0.keys().cloned().collect())
    }
    fn bytes(&self, rel: &str) -> std::io::Result<Vec<u8>> {
        self.0
            .get(rel)
            .map(|t| t.clone().into_bytes())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, rel.to_string()))
    }
    /// What `dir` holds directly: its files, and the folders on the way to
    /// deeper ones, as a directory listing would show them.
    fn list(&self, dir: &str) -> Vec<String> {
        let prefix = format!("{}/", dir.trim_end_matches('/'));
        self.0
            .keys()
            .filter_map(|p| p.strip_prefix(&prefix))
            .map(|rest| rest.split('/').next().unwrap_or(rest).to_string())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }
    /// A bundle checked from the tree's own paths, when it holds them; a
    /// built bundle usually isn't committed, so none is `Unknown`, not an
    /// error.
    fn bundle_stat(&self, rel: &str) -> custom_components::BundleLook {
        custom_components::look_in_paths(rel, self.0.keys().map(String::as_str))
    }
}

/// Project extension `name` as it is at `rev` of the workspace `ws` — a
/// commit, a snapshot, the working tree — through `Trees` (P8.C1). `None`
/// when that revision has no `.oxplow/extensions/<name>/extension.yaml`.
pub async fn extension_at(
    trees: &crate::trees::Trees,
    ws: &Path,
    rev: &oxplow_domain::vcs::Revision,
    name: &str,
) -> Result<Option<Extension>, DomainError> {
    let rel = format!("{EXTENSIONS_DIR}/{name}");
    Ok(extension_tree_at(trees, ws, rev, name)
        .await?
        .map(|tree| tree.load(name, &rel)))
}

/// Project extension `name`'s files at `rev` (P8.C1): `None` when that
/// revision has no `extension.yaml` for it.
pub async fn extension_tree_at(
    trees: &crate::trees::Trees,
    ws: &Path,
    rev: &oxplow_domain::vcs::Revision,
    name: &str,
) -> Result<Option<Tree>, DomainError> {
    let prefix = format!("{EXTENSIONS_DIR}/{name}/");
    let files = trees
        .corpus(ws, rev, |p| p.starts_with(&prefix))
        .await?
        .into_iter()
        .filter_map(|(path, text)| Some((path.strip_prefix(&prefix)?.to_string(), text)));
    let tree = Tree::new(files);
    Ok(tree.read("extension.yaml").is_some().then_some(tree))
}

/// One extension that changed between two revisions of a workspace:
/// what a review of the change shows for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionChange {
    pub name: String,
    /// `added`, `removed` or `changed`.
    pub change: crate::extension::extension_impact::Change,
    /// What the change does; `None` for a removed extension.
    pub impact: Option<crate::extension::extension_impact::ImpactReport>,
    /// What's wrong with the later version.
    pub errors: Vec<Diagnostic>,
    /// The folder its diagnostics are shown under ([`Extension::root`]).
    pub root: String,
}

/// The extensions under `.oxplow/extensions/` whose files differ between
/// `start` (none: nothing before) and `end` of workspace `ws`, each with
/// what the change does — both versions loaded as their revision holds
/// them and reviewed on their own overlays.
pub async fn extension_changes_between(
    svc: &crate::Services,
    ws: &Path,
    start: Option<&oxplow_domain::vcs::Revision>,
    end: &oxplow_domain::vcs::Revision,
) -> Result<Vec<ExtensionChange>, DomainError> {
    let prefix = format!("{EXTENSIONS_DIR}/");
    let names: BTreeSet<String> = svc
        .trees
        .diff(ws, start, end)
        .await?
        .into_iter()
        .filter_map(|e| {
            let rest = e.path.strip_prefix(&prefix)?;
            let (name, _) = rest.split_once('/')?;
            Some(name.to_string())
        })
        .collect();
    let mut out = Vec::new();
    for name in names {
        let rel = format!("{EXTENSIONS_DIR}/{name}");
        let before = match start {
            Some(rev) => extension_tree_at(&svc.trees, ws, rev, &name).await?,
            None => None,
        };
        let after = extension_tree_at(&svc.trees, ws, end, &name).await?;
        let Some(after) = after else {
            if before.is_some() {
                out.push(ExtensionChange {
                    name,
                    change: crate::extension::extension_impact::Change::Removed,
                    impact: None,
                    errors: Vec::new(),
                    root: String::new(),
                });
            }
            continue;
        };
        let read_before = |file: &str| before.as_ref().and_then(|t| t.file(file));
        let read_after = |file: &str| after.file(file);
        let mut side = ReviewSide {
            extension: after.load(&name, &rel),
            read: &read_after,
        };
        let impact = impact_between(
            &svc.sql,
            &svc.languages.current(),
            &svc.extension_catalog,
            ws,
            before.as_ref().map(|t| ReviewSide {
                extension: t.load(&name, &rel),
                read: &read_before,
            }),
            &mut side,
            svc.commands.as_ref(),
        )
        .await;
        out.push(ExtensionChange {
            change: if before.is_some() {
                crate::extension::extension_impact::Change::Changed
            } else {
                crate::extension::extension_impact::Change::Added
            },
            name,
            impact: Some(impact),
            root: side.extension.root().to_string(),
            errors: side.extension.errors,
        });
    }
    Ok(out)
}

/// One version of an extension under review: as loaded, and how to read
/// its files.
pub struct ReviewSide<'a> {
    pub extension: Extension,
    pub read: &'a (dyn Fn(&str) -> Option<String> + Sync),
}

/// What going from `before` (none: a first install) to `after` would
/// change: each side on its own overlay — `after` checked,
/// `before` only read — then compared: viz nodes, datasets and their rows,
/// collectors and their outputs, providers, config. `after.extension`
/// gets its check's errors.
pub async fn impact_between(
    layer: &crate::sql_gateway::SqlGateway,
    languages: &std::sync::Arc<oxplow_code_metrics::Languages>,
    catalog: &crate::extension::extension_catalog::ExtensionCatalog,
    root: &Path,
    mut before: Option<ReviewSide<'_>>,
    after: &mut ReviewSide<'_>,
    commands: CommandSchemas<'_>,
) -> crate::extension::extension_impact::ImpactReport {
    let prepared_after = prepare(
        layer,
        catalog,
        root,
        &mut after.extension,
        after.read,
        Some(commands),
    )
    .await;
    let prepared_before = match &mut before {
        Some(b) => Some(read_side(layer, catalog, root, &mut b.extension).await),
        None => None,
    };
    let no_runs = crate::pages::checks::PageChecks::new();
    crate::extension::extension_impact::impact(
        layer,
        languages,
        before
            .as_ref()
            .map(|b| crate::extension::extension_impact::Version {
                extension: &b.extension,
                read: b.read,
                pages: prepared_before.as_ref().map_or(&no_runs, |p| &p.pages),
                overlay: prepared_before
                    .as_ref()
                    .map_or(&[], |p| p.overlay.as_slice()),
            }),
        crate::extension::extension_impact::Version {
            extension: &after.extension,
            read: after.read,
            pages: &prepared_after.pages,
            overlay: &prepared_after.overlay,
        },
    )
    .await
}

/// An effect's or collector's `on:` naming an event type of another
/// extension's namespace (P9.D1). The type's name is the dependency —
/// there is no `depends:` key, as a dataset's `ref('<namespace>/<name>')` has
/// none: it resolves when an enabled extension registers the type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ForeignSubscription {
    /// What reacts: "effect `note`", "collector `pull`".
    pub by: String,
    pub event_type: String,
    /// `file:line` of the declaration.
    pub declared_at: String,
}

impl ForeignSubscription {
    /// What loading says: not an error — the owner may not be here yet.
    fn warning(&self, root: &str) -> Diagnostic {
        let (file, line) = match self.declared_at.rsplit_once(':') {
            Some((f, n)) if n.parse::<usize>().is_ok() => (f, n.parse().ok()),
            _ => (self.declared_at.as_str(), None),
        };
        Diagnostic::warning(
            "event_type.foreign_subscription",
            format!(
                "{} reacts to `{}`, another extension's event type; it runs once an enabled \
                 extension registers that type (`v_event_type`)",
                self.by, self.event_type
            ),
        )
        .at(oxplow_domain::diagnostic::relative_to(root, file), line)
    }
}

/// How an `on:` type stands for the extension declaring the reaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subscribes {
    /// A core type, or one it declares.
    Known,
    /// Another extension's — in another namespace, or in `oxplow`, the one
    /// namespace extensions share (everything oxplow ships): known when the
    /// one declaring it is here.
    Foreign,
    /// No type at all: a core namespace's that doesn't exist, its own
    /// (unshared) namespace's that it doesn't declare, a name that isn't a
    /// type's.
    Unknown,
}

fn subscribes(
    namespace: &str,
    declared: &[crate::extension::extension_event_types::EventTypeDecl],
    event_type: &str,
) -> Subscribes {
    use oxplow_domain::events::schema::{extension_type_namespace, is_core_type};
    if is_core_type(event_type) || declared.iter().any(|d| d.event_type == event_type) {
        return Subscribes::Known;
    }
    match extension_type_namespace(event_type) {
        Some(ns) if ns != namespace || ns == oxplow_domain::OXPLOW_NAMESPACE => Subscribes::Foreign,
        _ => Subscribes::Unknown,
    }
}

pub(crate) fn empty_extension(name: &str, path: &str, origin: &str) -> Extension {
    Extension {
        name: name.to_string(),
        namespace: oxplow_domain::contribution::extension_namespace(name),
        description: String::new(),
        path: path.to_string(),
        source: None,
        errors: Vec::new(),
        warnings: Vec::new(),
        manifest_version: manifest_v2::CURRENT,
        intent: None,
        page_files: Vec::new(),
        collectors: Vec::new(),
        providers: Vec::new(),
        custom_components: Vec::new(),
        event_types: Default::default(),
        resources: Vec::new(),
        effects: Vec::new(),
        implementations: Vec::new(),
        skills: Vec::new(),
        contexts: Vec::new(),
        languages: Vec::new(),
        run_patterns: Vec::new(),
        file_kinds: Vec::new(),
        links: Vec::new(),
        test_conventions: Vec::new(),
        subscriptions: Vec::new(),
        origin: origin.to_string(),
        ui: ExtensionUi::default(),
        enabled: true,
        advisories: Vec::new(),
        measures: Vec::new(),
        dimensions: Vec::new(),
        datasets: Vec::new(),
        metrics: Vec::new(),
        panels: Vec::new(),
        commands: Vec::new(),
        jobs: Vec::new(),
        ai_profiles: Vec::new(),
        storage: Default::default(),
        action_points: Vec::new(),
        shared_models: Default::default(),
        version: None,
        contributions: Vec::new(),
        configuration: None,
        public_contracts: Default::default(),
        deployment: Deployment::Source,
        permissions: Permissions::default(),
        requires: Vec::new(),
        build: None,
        pending: Vec::new(),
        shared: false,
    }
}

/// Load one extension. Always returns an `Extension`; problems go in
/// `errors`. `rel` is how its paths are shown (a repo-relative folder,
/// or `bundled:<name>`).
fn load_one(files: &dyn ExtensionFiles, name: &str, rel: &str, origin: &str) -> Extension {
    let mut ext = empty_extension(name, rel, origin);

    let Some(manifest) = files.read("extension.yaml") else {
        ext.errors.push(
            Diagnostic::error("manifest.missing", "missing extension.yaml")
                .at("extension.yaml", None),
        );
        return ext;
    };
    // `file` is what declared-at places carry (the folder it was read
    // from); a diagnostic's file is `man`, relative to that folder.
    let file = format!("{rel}/extension.yaml");
    let man = "extension.yaml";
    // `manifest:` says which shape to read; this oxplow reads one.
    if key_line(&manifest, "manifest").is_none() {
        ext.errors.push(at(
            "manifest.missing_version",
            man,
            Some(1),
            format!(
                "`manifest: {}` is required: it says which shape the file is in",
                manifest_v2::CURRENT
            ),
        ));
        return ext;
    }
    let parsed: Result<ManifestV2, String> =
        serde_yaml::from_str::<ManifestV2>(&manifest).map_err(|e| e.to_string());
    let m = match parsed {
        Ok(m) if m.name != name => {
            ext.errors.push(
                Diagnostic::error(
                    "manifest.name_mismatch",
                    format!("name `{}` must match its folder `{name}`", m.name),
                )
                .at(man, None),
            );
            return ext;
        }
        Ok(m) => m,
        Err(e) => {
            ext.errors
                .push(Diagnostic::error("manifest.parse", e).at(man, None));
            return ext;
        }
    };
    ext.manifest_version = m.manifest;
    // A bundled extension ships with oxplow: its version is oxplow's.
    ext.version = if origin == "bundled" {
        Some(env!("CARGO_PKG_VERSION").to_string())
    } else {
        m.version.clone()
    };
    if origin != "bundled" && !oxplow_domain::contribution::valid_extension_name(name) {
        ext.errors.push(
            Diagnostic::error(
                "manifest.invalid_name",
                format!(
                    "the name `{name}` must be lowercase letters, digits and single dashes, \
                     starting with a letter"
                ),
            )
            .at(man, None)
            .fix("rename the folder"),
        );
    }
    if let Some(ns) = &m.namespace {
        match crate::extension::extension_commands::check_namespace(ns, origin == "bundled") {
            Ok(()) => ext.namespace = ns.clone(),
            Err(e) => ext.errors.push(at(
                "manifest.invalid_namespace",
                man,
                key_line(&manifest, "namespace"),
                e,
            )),
        }
    }
    for required in &m.requires {
        let problem = if required == name {
            Some("an extension can't require itself".to_string())
        } else if !oxplow_domain::contribution::valid_extension_name(required) {
            Some(format!("`{required}` isn't an extension name"))
        } else {
            None
        };
        match problem {
            Some(p) => ext.errors.push(at(
                "manifest.invalid_requires",
                man,
                key_line(&manifest, "requires"),
                format!("requires: {p}"),
            )),
            None => ext.requires.push(required.clone()),
        }
    }
    if let Some(when) = m.enabled_when.as_ref() {
        if let Err(problem) = enabled_when::parse(when) {
            ext.errors.push(at(
                "manifest.invalid_enabled_when",
                man,
                key_line(&manifest, "enabled_when"),
                problem,
            ));
        }
    }
    let (build, errors) = manifest_v2::build_of(&m, man, &manifest);
    ext.build = build;
    ext.errors.extend(errors);
    ext.intent = manifest_v2::intent_of(&m, man, &manifest).0;
    fixtures_are_examples(&mut ext, files);
    ext.description = m.description.clone();
    ext.configuration = manifest_v2::configuration_of(&m, man, &manifest).0;
    public_contracts::load(&mut ext, &m, &manifest, man);
    let errors = manifest_v2::check(&m, man, &manifest);
    if !errors.is_empty()
        && (!m.exports.is_empty() || !m.imports.is_empty() || !m.import_guards.is_empty())
    {
        ext.public_contracts.invalid = true;
    }
    ext.errors.extend(errors);
    let panel_files = m.panels.clone();
    let decorator_files = m.ui.decorators.clone();
    let resource_files = m.resources.clone();
    let slot_files = {
        if let Some(v) = m.event_types.as_ref() {
            let (declared, errors) = crate::extension::extension_event_types::parse_event_types(
                name,
                &ext.namespace,
                v,
                &file,
                &manifest,
                &|rel| files.read(rel),
            );
            ext.event_types = declared;
            ext.errors.extend(errors);
        }
        // Its shared models; each one's change event is one of its declared
        // types, with core's schema.
        let (shared, errors) = shared_models::parse(
            m.models.as_ref(),
            m.fills.as_ref(),
            m.fields.as_ref(),
            name,
            &ext.namespace,
            &file,
            &manifest,
        );
        ext.event_types
            .types
            .extend(shared_models::change_events(&shared, &file));
        ext.shared_models = shared;
        ext.errors.extend(errors);
        // After `event_types`: an effect may react to its own types — and
        // to another extension's (P9.D1), which resolves when that one is
        // here (`subscriptions`).
        let declared = ext.event_types.types.clone();
        let subscribable =
            |t: &str| subscribes(&ext.namespace, &declared, t) != Subscribes::Unknown;
        if let Some(v) = m.effects.as_ref() {
            let (effects, errors) = crate::effects::parse_effects(
                name,
                &ext.namespace,
                v,
                &file,
                &manifest,
                &|rel| files.read(rel),
                &subscribable,
            );
            for e in &effects {
                for t in &e.on {
                    if subscribes(&ext.namespace, &declared, t) == Subscribes::Foreign {
                        ext.subscriptions.push(ForeignSubscription {
                            by: format!("effect `{}`", e.id),
                            event_type: t.clone(),
                            declared_at: e.declared_at.clone(),
                        });
                    }
                }
            }
            ext.effects = effects;
            ext.errors.extend(errors);
        }
        if let Some(v) = m.skills.as_ref() {
            let (declared, errors) =
                skills::parse_skills(v, man, &manifest, files, ext.configuration.as_ref());
            ext.skills = declared;
            ext.errors.extend(errors);
        }
        if let Some(v) = m.context.as_ref() {
            let (declared, errors) =
                agent_contexts::parse_contexts(v, man, &manifest, ext.configuration.as_ref());
            ext.contexts = declared;
            ext.errors.extend(errors);
        }
        if let Some(v) = m.languages.as_ref() {
            let (declared, errors) =
                languages::parse_languages(v, man, &manifest, files, name, origin == "bundled");
            ext.languages = declared;
            ext.errors.extend(errors);
        }
        if let Some(v) = m.run_patterns.as_ref() {
            let (declared, errors) = run_patterns::parse_run_patterns(v, man, &manifest);
            ext.run_patterns = declared;
            ext.errors.extend(errors);
        }
        if let Some(v) = m.file_kinds.as_ref() {
            let (declared, errors) = file_kinds::parse_file_kinds(v, man, &manifest);
            ext.file_kinds = declared;
            ext.errors.extend(errors);
        }
        if let Some(v) = m.links.as_ref() {
            let (declared, errors) = link_rules::parse_links(v, man, &manifest);
            ext.links = declared;
            ext.errors.extend(errors);
        }
        if let Some(v) = m.test_conventions.as_ref() {
            let (declared, errors) = test_conventions::parse_test_conventions(v, man, &manifest);
            ext.errors.extend(errors);
            // A language no extension of oxplow's or this one declares: its
            // pack may be off, or the name mistyped.
            let lines = manifest_v2::item_lines(&manifest, "test_conventions");
            for (i, d) in declared.iter().enumerate() {
                for language in &d.languages {
                    if !ext.languages.iter().any(|l| l.decl.id == *language)
                        && !test_conventions::shipped_language_ids().contains(language)
                    {
                        ext.errors.push(
                            Diagnostic::warning(
                                "test_conventions.unknown_language",
                                format!(
                                    "test convention `{}`: no extension declares the language `{language}`; it applies once one does",
                                    d.id
                                ),
                            )
                            .at("extension.yaml", lines.get(i).copied()),
                        );
                    }
                }
            }
            ext.test_conventions = declared;
        }
        if let Some(v) = m.implementations.as_ref() {
            let (declared, errors) = implementations::parse_implementations(
                v,
                man,
                &manifest,
                &|rel| files.read(rel),
                ext.configuration.as_ref(),
            );
            // An implementation owns the skills it lists: they must be its
            // extension's.
            for d in &declared {
                for skill in d
                    .skills
                    .iter()
                    .filter(|s| !ext.skills.iter().any(|k| &k.name == *s))
                {
                    ext.errors.push(
                        at(
                            "implementation.unknown_skill",
                            man,
                            entry_line(&manifest, "implementations", "id", &d.id),
                            format!("implementation `{}` lists skill `{skill}`, which `skills:` doesn't declare", d.id),
                        )
                        .contribution(format!("{}/{}", ext.namespace, d.id)),
                    );
                }
            }
            ext.implementations = declared;
            ext.errors.extend(errors);
        }
        // The project's own: not one that ships with oxplow.
        let own = origin == "project";
        if let Some(v) = &m.collectors {
            // A collector may follow core types, its own extension's, and
            // another's.
            let (collectors, errors) = oxplow_config::collectors::parse_collectors_indexed(
                &oxplow_config::collectors::Declarer {
                    extension: name.to_string(),
                    namespace: ext.namespace.clone(),
                    own,
                },
                v,
                &subscribable,
            );
            let line = key_line(&manifest, "collectors");
            let lines = item_lines(&manifest, "collectors");
            ext.errors.extend(errors.into_iter().map(|(i, e)| {
                let at_entry = i.and_then(|i| lines.get(i).copied());
                at(
                    "collector.invalid",
                    man,
                    at_entry.or(line),
                    format!("collector: {e}"),
                )
            }));
            // A script or program the collector runs must be in the folder,
            // and a Starlark script must parse and define `transform`; a
            // report read by one of oxplow's own parsers (`oxplow:<name>`)
            // runs nothing of the extension's.
            for c in collectors {
                let c_line = entry_line(&manifest, "collectors", "id", &c.id).or(line);
                if c.bundled_parser().is_some() {
                    ext.collectors.push(c);
                    continue;
                }
                match c.entry.as_deref().map(|entry| (entry, files.read(entry))) {
                    Some((entry, None)) => ext.errors.push(
                        at(
                            "collector.entry_missing",
                            man,
                            c_line,
                            format!(
                                "collector `{}`: entry `{entry}` isn't in the extension",
                                c.id
                            ),
                        )
                        .contribution(format!("{}/{}", ext.namespace, c.id)),
                    ),
                    Some((entry, Some(script)))
                        if c.runtime == oxplow_config::collectors::CollectorRuntime::Starlark =>
                    {
                        let needs = crate::services::collector_needs(&c, Some(&script));
                        let checked = oxplow_script::runtime::check_starlark(entry, &script)
                            .and_then(|()| {
                                crate::services::check_uses(&script, &needs, |_| Ok(()))
                            });
                        match checked {
                            Ok(()) => ext.collectors.push(c),
                            Err(e) => ext.errors.push(
                                at(
                                    "collector.script_invalid",
                                    man,
                                    c_line,
                                    format!("collector `{}`: `{entry}` {e}", c.id),
                                )
                                .contribution(format!("{}/{}", ext.namespace, c.id)),
                            ),
                        }
                    }
                    _ => ext.collectors.push(c),
                }
            }
            for c in &ext.collectors {
                let oxplow_config::collectors::Trigger::On { events, .. } = &c.trigger else {
                    continue;
                };
                for t in events {
                    if subscribes(&ext.namespace, &declared, t) == Subscribes::Foreign {
                        let c_line = entry_line(&manifest, "collectors", "id", &c.id).or(line);
                        ext.subscriptions.push(ForeignSubscription {
                            by: format!("collector `{}`", c.id),
                            event_type: t.clone(),
                            declared_at: match c_line {
                                Some(n) => format!("{file}:{n}"),
                                None => file.clone(),
                            },
                        });
                    }
                }
            }
        }
        let root = ext.path.clone();
        let foreign: Vec<Diagnostic> = ext.subscriptions.iter().map(|s| s.warning(&root)).collect();
        ext.warnings.extend(foreign);
        if let Some(v) = &m.providers {
            let (providers, errors) = crate::providers::parse_providers(v, &|rel| files.read(rel));
            ext.providers = providers;
            ext.errors.extend(
                errors
                    .into_iter()
                    .map(|e| at("provider.invalid", man, key_line(&manifest, "providers"), e)),
            );
        }
        if let Some(v) = &m.commands {
            let providers = ext.providers.clone();
            let provider_ops = |provider: &str, op: &str| {
                let spec = providers
                    .iter()
                    .find(|p| p.id == provider)
                    .ok_or_else(|| format!("no provider `{provider}` in this extension"))?;
                let contract = crate::providers::spec::contract_of(spec);
                if contract.verb(op).is_some() {
                    return Err(match contract.dispatch {
                        Some(family) => format!(
                            "`{op}` is a {} verb: it runs as `{family}.{op}`",
                            spec.capability
                        ),
                        None => format!("`{op}` is a {} verb: core calls it", spec.capability),
                    });
                }
                crate::providers::spec::read_declarations(spec, &|rel| files.read(rel))?
                    .commands
                    .into_iter()
                    .find(|c| c.name == op)
                    .ok_or_else(|| format!("its declarations have no command `{op}`"))
            };
            let (commands, errors) = crate::extension::extension_commands::parse_commands(
                &ext.namespace,
                origin == "bundled",
                v,
                &file,
                &manifest,
                &|rel| files.read(rel),
                &provider_ops,
            );
            ext.commands = commands;
            ext.errors.extend(errors);
        }
        if let Some(v) = &m.jobs {
            let (jobs, errors) = jobs::parse_jobs(v, man, &manifest, &ext.namespace, &ext.commands);
            ext.jobs = jobs;
            ext.errors.extend(errors);
        }
        if let Some(v) = &m.ai_profiles {
            let (profiles, errors) = ai_profiles::parse_ai_profiles(v, man, &manifest);
            ext.ai_profiles = profiles;
            ext.errors.extend(errors);
        }
        let (kept, errors) = storage::load(m.storage.as_ref(), &m.files, files, man, &manifest);
        ext.storage = kept;
        ext.errors.extend(errors);
        // A collector's SQLite trigger reads a file: its own (declared with
        // `storage:`) or one in a `files:` folder the extension may read.
        {
            let (own, folders) = (ext.storage.sqlite, ext.storage.folders.clone());
            let collectors_line = key_line(&manifest, "collectors");
            let mut problems = Vec::new();
            ext.collectors.retain(|c| {
                let bad = c.trigger.sources().iter().find_map(|source| match source {
                    oxplow_config::collectors::ObserverSource::Sqlite { path: None } if !own => {
                        Some("`sqlite: own` needs `storage: { sqlite: true }`".to_string())
                    }
                    oxplow_config::collectors::ObserverSource::Sqlite { path: Some(path) } => {
                        crate::extension::extension_services::check_path(&folders, path, false)
                            .err()
                            .map(|why| format!("`sqlite: {path}`: {why}"))
                    }
                    _ => None,
                });
                match bad {
                    None => true,
                    Some(why) => {
                        let c_line =
                            entry_line(&manifest, "collectors", "id", &c.id).or(collectors_line);
                        problems.push(
                            at(
                                "collector.trigger_invalid",
                                man,
                                c_line,
                                format!("collector `{}`: {why}", c.id),
                            )
                            .contribution(format!("{}/{}", ext.namespace, c.id)),
                        );
                        false
                    }
                }
            });
            ext.errors.extend(problems);
        }
        // A collector with no entities and no facts must have somewhere to
        // write: a shared model its extension fills, or fields it declares.
        {
            let observes =
                !ext.shared_models.fills.is_empty() || !ext.shared_models.fields.is_empty();
            let collectors_line = key_line(&manifest, "collectors");
            let mut problems = Vec::new();
            ext.collectors.retain(|c| {
                // A report collector's output is its records; a `read`
                // collector's lands in its provider's capability.
                if !c.entities.is_empty()
                    || !c.facts.is_empty()
                    || c.records.is_some()
                    || c.runtime == oxplow_config::collectors::CollectorRuntime::Read
                    || observes
                {
                    return true;
                }
                let c_line = entry_line(&manifest, "collectors", "id", &c.id).or(collectors_line);
                problems.push(
                    at(
                        "collector.no_output",
                        man,
                        c_line,
                        format!(
                            "collector `{}` declares no `entities` and no `facts`, and its \
                             extension fills no shared model",
                            c.id
                        ),
                    )
                    .fix(
                        "declare its `entities:` or `facts:`, or the model it fills under `fills:`",
                    )
                    .contribution(format!("{}/{}", ext.namespace, c.id)),
                );
                false
            });
            ext.errors.extend(problems);
        }
        if let Some(v) = &m.action_points {
            let (points, errors) =
                action_points::parse_action_points(v, man, &manifest, &ext.namespace);
            ext.action_points = points;
            ext.errors.extend(errors);
        }
        if let Some(v) = &m.custom_components {
            let (components, errors) =
                custom_components::parse_custom_components(name, v, man, &manifest, &|rel| {
                    match (files.bundle_stat(rel), &ext.build) {
                        // Not built yet (no output at all): the deployment's
                        // load checks it.
                        (custom_components::BundleLook::Absent, Some(build))
                            if under(&build.output, rel)
                                && matches!(
                                    files.bundle_stat(&build.output),
                                    custom_components::BundleLook::Absent
                                ) =>
                        {
                            custom_components::BundleLook::Unknown
                        }
                        (look, _) => look,
                    }
                });
            ext.custom_components = components;
            ext.errors.extend(errors);
        }
        for v in m.advisories.clone() {
            match serde_yaml::from_value::<AdvisoryFile>(v).map(|a| Advisory {
                id: a.id,
                on: a.on,
                query: a.query,
                once_per: a.once_per,
                heading: a.heading,
                audience: a.audience,
                needs: a.needs,
                when: a.when,
                after: a.after,
            }) {
                Ok(a)
                    if a.needs
                        .iter()
                        .any(|n| oxplow_domain::capability::check_need(n).is_err()) =>
                {
                    for need in &a.needs {
                        if let Err(e) = oxplow_domain::capability::check_need(need) {
                            ext.errors.push(
                                at(
                                    "advisory.invalid_need",
                                    man,
                                    line_under(&manifest, "advisories", &a.id),
                                    format!("advisory {}: {e}", a.id),
                                )
                                .contribution(format!("{}/{}", ext.namespace, a.id)),
                            );
                        }
                    }
                }
                Ok(a)
                    if !oxplow_domain::contribution::valid_local(
                        oxplow_domain::contribution::ContributionKind::Advisory,
                        &a.id,
                    ) =>
                {
                    ext.errors.push(at(
                        "advisory.invalid_id",
                        man,
                        line_under(&manifest, "advisories", &a.id),
                        format!(
                            "advisory id `{}` must be lowercase letters, digits and dashes",
                            a.id
                        ),
                    ))
                }
                Ok(a) if !a.after.is_empty() && a.on != AdvisoryOn::PostToolUse => ext.errors.push(
                    at(
                        "advisory.after_not_post_tool",
                        man,
                        line_under(&manifest, "advisories", &a.id),
                        format!(
                            "advisory {}: `after` orders a post-tool-use advisory; \
                                 this one runs at another moment",
                            a.id
                        ),
                    )
                    .contribution(format!("{}/{}", ext.namespace, a.id)),
                ),
                Ok(a) => {
                    if let Some((code, why)) = a
                        .when
                        .as_ref()
                        .and_then(|w| w.problem(ext.configuration.as_ref()))
                    {
                        ext.errors.push(
                            at(code, man, line_under(&manifest, "advisories", &a.id), why)
                                .contribution(format!("{}/{}", ext.namespace, a.id)),
                        );
                    } else {
                        ext.advisories.push(a);
                    }
                }
                Err(e) => ext.errors.push(at(
                    "advisory.invalid",
                    man,
                    key_line(&manifest, "advisories"),
                    format!("advisory: {e}"),
                )),
            }
        }
        let unset = whens_without_default(&ext, man, &manifest);
        ext.warnings.extend(unset);
        let err_at = |code: &str, key: &str, e: String| at(code, man, key_line(&manifest, key), e);
        match parse_block(m.measures.clone()).and_then(|v| {
            oxplow_config::validate_measures(
                v,
                oxplow_config::CatalogLayer::Extension(&ext.namespace),
            )
            .map_err(manifest_message)
        }) {
            Ok(v) => ext.measures = v,
            Err(e) => ext.errors.push(err_at("measure.invalid", "measures", e)),
        }
        match parse_block(m.dimensions.clone()).and_then(|v| {
            oxplow_config::validate_dimensions(
                v,
                oxplow_config::CatalogLayer::Extension(&ext.namespace),
            )
            .map_err(manifest_message)
        }) {
            Ok(v) => {
                for d in v {
                    // Promoting rebuilds the metric cube: the project's call,
                    // or oxplow's own (the foundation's dimensions are the
                    // cube's grain from the first boot).
                    if d.promote && !own && origin != "bundled" {
                        ext.errors.push(err_at(
                            "dimension.promote_not_allowed",
                            "dimensions",
                            format!(
                                "dimension `{}`: `promote` is the project's own extension's (it rebuilds the metric cube)",
                                d.key.clone().unwrap_or_default()
                            ),
                        ));
                    } else {
                        ext.dimensions.push(d);
                    }
                }
            }
            Err(e) => ext
                .errors
                .push(err_at("dimension.invalid", "dimensions", e)),
        }
        match parse_block(m.metrics.clone()).and_then(|v| {
            oxplow_config::validate_metrics(
                v,
                oxplow_config::CatalogLayer::Extension(&ext.namespace),
            )
            .map_err(manifest_message)
        }) {
            Ok(v) => {
                for e in v {
                    let unknown_collector = e
                        .collector
                        .as_deref()
                        .filter(|c| !ext.collectors.iter().any(|x| x.id == *c));
                    if let Some(c) = unknown_collector {
                        ext.errors.push(err_at(
                            "metric.unknown_collector",
                            "metrics",
                            format!(
                                "metric `{}`: collector `{c}` is not a collector this extension declares",
                                e.key.clone().unwrap_or_default()
                            ),
                        ));
                    } else if e.key.is_some() {
                        ext.metrics.push(e);
                    } else {
                        ext.errors.push(err_at(
                            "metric.use_in_extension",
                            "metrics",
                            format!(
                                "metrics: `use: {}` belongs in .oxplow/project.yaml; an extension defines metrics with `key:`",
                                e.use_key.unwrap_or_default()
                            ),
                        ));
                    }
                }
            }
            Err(e) => ext.errors.push(err_at("metric.invalid", "metrics", e)),
        }
        match parse_block::<oxplow_db::datasets::DatasetDecl>(m.datasets.clone()) {
            Ok(decls) => {
                let dir = format!("{rel}/datasets");
                let joined = oxplow_db::datasets::join_sources(
                    decls.unwrap_or_default(),
                    &dir,
                    &file,
                    |sql_file| files.read(&format!("datasets/{sql_file}")),
                    || {
                        files
                            .list("datasets")
                            .into_iter()
                            .filter_map(|f| f.strip_suffix(".sql").map(str::to_string))
                            .collect()
                    },
                );
                match joined {
                    Ok(datasets) => ext.datasets = datasets,
                    Err(e) => ext
                        .errors
                        .push(err_at("dataset.invalid", "datasets", e.to_string())),
                }
            }
            Err(e) => ext.errors.push(err_at(
                "dataset.invalid",
                "datasets",
                format!("datasets: {e}"),
            )),
        }
        manifest_v2::mounts_of(&m, man, &manifest)
    };
    let manifest_v2::Mounts {
        slots: slot_files,
        replacements: replacement_files,
        errors: mount_errors,
    } = slot_files;
    ext.errors.extend(mount_errors);
    // Lenses are pages now: an old `lenses/` folder is named, never read.
    if files
        .list("lenses")
        .iter()
        .any(|f| f.ends_with(".yaml") || f.ends_with(".yml"))
    {
        ext.errors.push(
            Diagnostic::error("page.lenses_removed", "lenses are pages now")
                .at("lenses/", None)
                .fix(
                    "rewrite each as `pages/<slug>.yaml` (metadata, `loaders:` loaders and a \
                     `view:`; the oxplow-extension skill's page format) and remove the folder",
                ),
        );
    }

    // A page file is one of three kinds by its folder. One slug names one
    // thing: a slug in two folders is neither.
    let mut page_names: Vec<(String, PageKind, String)> = Vec::new();
    for kind in PageKind::ALL {
        for file in files.list(kind.folder()) {
            if file.ends_with(".yaml") || file.ends_with(".yml") {
                let slug = file
                    .trim_end_matches(".yaml")
                    .trim_end_matches(".yml")
                    .to_string();
                page_names.push((slug, kind, file));
            }
        }
    }
    page_names.sort();
    let twice: std::collections::BTreeSet<String> = page_names
        .iter()
        .filter(|(slug, ..)| page_names.iter().filter(|(s, ..)| s == slug).count() > 1)
        .map(|(slug, ..)| slug.clone())
        .collect();
    for slug in &twice {
        let files: Vec<String> = page_names
            .iter()
            .filter(|(s, ..)| s == slug)
            .map(|(_, kind, file)| format!("{}/{file}", kind.folder()))
            .collect();
        ext.errors.push(
            Diagnostic::error(
                "page.slug_in_two_folders",
                format!(
                    "`{slug}` is in {}: a slug names one thing, in one folder",
                    files.join(" and ")
                ),
            )
            .at(&files[files.len() - 1], None)
            .contribution(slug)
            .fix("keep one, or rename one"),
        );
    }
    page_names.retain(|(slug, ..)| !twice.contains(slug));
    for (slug, kind, file) in page_names {
        let page_rel = format!("{rel}/{}/{file}", kind.folder());
        let page_file = format!("{}/{file}", kind.folder());
        let text = files.read(&page_file);
        let parsed = text
            .as_deref()
            .ok_or_else(|| "unreadable".to_string())
            .and_then(|t| {
                crate::pages::schema::parse_page(name, &ext.namespace, &slug, &page_rel, t, kind)
            });
        match parsed {
            Ok(mut page) => {
                page.origin.bundled = origin == "bundled";
                qualify_page_refs(&mut page);
                for param in crate::pages::checks::launcher_unfilled_params(&page) {
                    ext.warnings.push(
                        Diagnostic::warning(
                            "page.param_opens_empty",
                            format!("param `{param}` opens empty from the launcher"),
                        )
                        .at(
                            &page_file,
                            text.as_deref()
                                .and_then(|t| entry_line(t, "params", "name", &param)),
                        )
                        .fix(
                            "give it a `default`, a `filter` or `selection` role, or options from a \
                             query (`options_from`); or make it a part (parts/) that a host fills",
                        ),
                    );
                }
                ext.warnings.extend(
                    crate::pages::checks::layout_warnings(&page)
                        .into_iter()
                        .map(|w| Diagnostic::warning("page.layout", w).at(&page_file, None)),
                );
                ext.page_files.push(page);
            }
            Err(e) => ext
                .errors
                .push(Diagnostic::error("page.invalid", e).at(&page_file, None)),
        }
    }
    let pages = ext.page_files.clone();
    ext.page_files.retain_mut(|page| {
        let problem = page_icon_problem(page, files)
            .map(|e| ("page.invalid_icon", e))
            .or_else(|| page_ref_problem(page, &pages).map(|e| ("page.invalid_ref", e)));
        match problem {
            Some((code, e)) => {
                ext.errors.push(
                    Diagnostic::error(code, e)
                        .at(relative_to(&ext.path, &page.origin.running), None),
                );
                false
            }
            None => true,
        }
    });

    for (mount_line, s) in slot_files {
        let page = s.page.clone();
        let Some(mounted) = ext.page_files.iter().find(|p| p.slug == page) else {
            ext.errors.push(at(
                "slot.unknown_page",
                man,
                mount_line,
                format!(
                    "slot `{}` mounts `{page}`, which isn't one of this extension's pages or parts",
                    s.slot
                ),
            ));
            continue;
        };
        if let Some(why) =
            crate::pages::refs::kind_problem(&crate::pages::refs::RefSite::SlotMount, mounted)
        {
            ext.errors.push(at(
                "slot.unknown_page",
                man,
                mount_line,
                format!("slot `{}`: {why}", s.slot),
            ));
            continue;
        }
        let Some((host, slot_name)) = s.slot.rsplit_once('.') else {
            ext.errors.push(at(
                "slot.invalid",
                man,
                mount_line,
                format!(
                    "slot `{}`: a page mounts at a page's slot, `<extension>/<page>.<slot>`",
                    s.slot
                ),
            ));
            continue;
        };
        if !host.contains('/') {
            ext.errors.push(at(
                "slot.unknown",
                man,
                mount_line,
                format!(
                    "unknown slot `{}`: a page mounts at a page's slot, `<extension>/<page>.<slot>`",
                    s.slot
                ),
            ));
            continue;
        }
        ext.ui.page_slots.push(PageSlot {
            host: host.to_string(),
            slot: slot_name.to_string(),
            page: format!("{}/{page}", ext.namespace),
            at: s.at,
            title: s.title,
            size: s.size,
        });
    }
    if let Some(v) = decorator_files {
        let (decorators, errors) =
            decorators::parse_decorators(name, &ext.namespace, &ext.datasets, &v, man, &manifest);
        ext.ui.decorators = decorators;
        ext.errors.extend(errors);
    }
    if !replacement_files.is_empty() {
        let held: Vec<String> = ext
            .providers
            .iter()
            .map(|p| p.capability.clone())
            .chain(
                ext.shared_models
                    .fills
                    .iter()
                    .map(|f| format!("model:{}", f.model)),
            )
            .collect();
        let (replaced, errors) = replacements::parse_replacements(
            name,
            &ext.namespace,
            &held,
            &ext.page_files,
            replacement_files,
            man,
        );
        ext.ui.replacements = replaced;
        ext.errors.extend(errors);
    }
    // After datasets: a resource is titled by one.
    if let Some(v) = resource_files {
        let (resources, errors) = crate::extension::extension_resources::parse_resources(
            &ext.namespace,
            &ext.datasets,
            &v,
            &file,
            &manifest,
        );
        let mut errors = errors;
        ext.resources =
            crate::extension::extension_resources::inline_svg_icons(resources, &mut errors, files);
        ext.errors.extend(errors);
    }
    // A searchable shared model's resource is searched through the view its
    // model generates, unless it names its own.
    for model in &ext.shared_models.models {
        if model.decl.search.is_none() {
            continue;
        }
        if let Some(r) = ext
            .resources
            .iter_mut()
            .find(|r| r.decl.name.to_string() == model.decl.resource)
        {
            if r.decl.searchable.is_none() {
                r.decl.searchable = Some(model.decl.search_view());
            }
        }
    }
    // After resources: a page that renders one is checked against it.
    let mut checked: Vec<crate::pages::schema::Page> = Vec::new();
    for page in std::mem::take(&mut ext.page_files) {
        let checks = renderer_problem(&ext.namespace, &ext.resources, &page, &checked)
            .and_then(|()| component_problem(&page, &ext.custom_components));
        match checks {
            Ok(()) => checked.push(page),
            Err(e) => ext.errors.push(
                Diagnostic::error("page.invalid", e)
                    .at(relative_to(&ext.path, &page.origin.running), None),
            ),
        }
    }
    ext.page_files = checked;
    if let Some(v) = panel_files {
        let (panels, errors) = parse_panels(name, &ext.namespace, &ext.page_files, v);
        ext.panels = panels;
        let lines = item_lines(&manifest, "panels");
        ext.errors.extend(errors.into_iter().map(|(i, e)| {
            let line = i.and_then(|i| lines.get(i).copied());
            at(
                "manifest.invalid_panel",
                man,
                line.or(key_line(&manifest, "panels")),
                e,
            )
        }));
    }
    check_config_reads(&mut ext);
    ext.permissions = m.permissions.clone();
    // Another tool's folder (`home`, `agent:`) is a permission a person
    // approves by name (`folders:<root>/<path>`).
    for folder in storage::outside_folders(&ext.storage.folders) {
        if !ext.permissions.folders.contains(&folder) {
            ext.permissions.folders.push(folder);
        }
    }
    check_permissions(&mut ext, files, man, &manifest);
    check_credentials_declared(&mut ext, man, &manifest);
    ext.contributions = descriptors::describe(&ext, &manifest);
    descriptors::check_ids(&mut ext);
    public_contracts::prepare(&mut ext);
    ext
}

/// What a contribution's declared `needs` ask beyond the baseline: a
/// model (`ai.compute`, `ai.discover`), its own SQL (`sql.read`), the
/// project's files (`tree.read`).
/// Whether collector `c` reads repo files: what it needs (`tree.read`,
/// `files.read`, and a fact collector's implied `tree.read`), or a report it
/// parses with its own script. What it writes is file-derived.
pub fn collector_reads_files(c: &oxplow_config::collectors::CollectorSpec) -> bool {
    needs_permissions(&c.service_needs()).files.is_some()
        || (c.records.is_some() && c.bundled_parser().is_none())
}

fn needs_permissions(needs: &[String]) -> Permissions {
    let mut p = Permissions::default();
    for need in needs {
        match oxplow_domain::service::need_scope(need) {
            "ai.compute" | "ai.discover" => p.ai = true,
            "sql.read" => p.sql = Some(oxplow_domain::permissions::SqlAccess::Read),
            "tree.read" | "files.read" => {
                p.files = p
                    .files
                    .max(Some(oxplow_domain::permissions::FilesAccess::Read))
            }
            _ => {}
        }
    }
    p
}

/// Each of `ext`'s contributions that needs a permission, with the
/// manifest line it is declared at and what it is.
fn needed_permissions(
    ext: &Extension,
    files: &dyn ExtensionFiles,
    manifest: &str,
) -> Vec<(Option<usize>, String, Permissions)> {
    let mut out = Vec::new();
    let lines = manifest_v2::ManifestLines::new(manifest);
    let line = |kind: &str, i: usize| lines.item(kind, i);
    for (i, p) in ext.providers.iter().enumerate() {
        let runs = p.entry.is_some();
        let needed = Permissions {
            process: runs,
            network: p.network.clone(),
            secrets: p.credentials.iter().map(|c| c.name.clone()).collect(),
            ..Permissions::default()
        };
        out.push((line("providers", i), format!("provider `{}`", p.id), needed));
    }
    for (i, c) in ext.collectors.iter().enumerate() {
        // Its declared needs and what its kind implies: a Starlark fact
        // collector reads the project's code (`tree.read`).
        let mut needed = needs_permissions(&c.service_needs());
        // A report collector that parses with its own script reads a project
        // file and can keep its text: it reads files. A parser oxplow ships
        // only turns the file into report rows.
        if collector_reads_files(c) {
            needed.files = needed
                .files
                .max(Some(oxplow_domain::permissions::FilesAccess::Read));
        }
        if c.runtime == oxplow_config::collectors::CollectorRuntime::Exec
            && c.bundled_parser().is_none()
        {
            needed.process = true;
            needed.network = c.network.clone();
            needed.secrets = c.credentials.clone();
        }
        if c.runtime == oxplow_config::collectors::CollectorRuntime::Starlark
            && c.entry
                .as_deref()
                .and_then(|entry| files.read(entry))
                .is_some_and(|script| oxplow_script::ai::calls_ai(&script))
        {
            needed.ai = true;
        }
        out.push((
            line("collectors", i),
            format!("collector `{}`", c.id),
            needed,
        ));
    }
    for (i, e) in ext.effects.iter().enumerate() {
        out.push((
            line("effects", i),
            format!("effect `{}`", e.id),
            needs_permissions(&e.needs),
        ));
    }
    for (i, j) in ext.jobs.iter().enumerate() {
        out.push((
            line("jobs", i),
            format!("job `{}`", j.id),
            needs_permissions(&j.needs),
        ));
    }
    for (i, c) in ext.commands.iter().enumerate() {
        out.push((
            line("commands", i),
            format!("command `{}`", c.name),
            needs_permissions(&c.needs),
        ));
    }
    for (i, imp) in ext.implementations.iter().enumerate() {
        let mut needed = needs_permissions(&imp.needs);
        needed.ai |= imp.capability == "ai_provider";
        needed.agent |= !imp.skills.is_empty();
        out.push((
            line("implementations", i),
            format!("implementation `{}`", imp.id),
            needed,
        ));
    }
    for (i, a) in ext.advisories.iter().enumerate() {
        let needed = Permissions {
            agent: true,
            ..needs_permissions(&a.needs)
        };
        out.push((
            line("advisories", i),
            format!("advisory `{}`", a.id),
            needed,
        ));
    }
    for (i, skill) in ext.skills.iter().enumerate() {
        let needed = Permissions {
            agent: true,
            ..needs_permissions(&skill.needs)
        };
        out.push((line("skills", i), format!("skill `{}`", skill.name), needed));
    }
    for (i, c) in ext.contexts.iter().enumerate() {
        let needed = Permissions {
            agent: true,
            ..needs_permissions(&c.needs)
        };
        out.push((line("context", i), format!("context `{}`", c.id), needed));
    }
    for page in &ext.page_files {
        if let Some(decl) = page.loaders.iter().find(|d| d.loader.reads_repo_files()) {
            out.push((
                None,
                format!(
                    "page `{}` ({}), whose loader `{}` reads repo files,",
                    page.id,
                    page.file(),
                    decl.name
                ),
                Permissions {
                    files: Some(oxplow_domain::permissions::FilesAccess::Read),
                    ..Permissions::default()
                },
            ));
        }
    }
    for (i, c) in ext.custom_components.iter().enumerate() {
        let needed = Permissions {
            commands: c
                .commands
                .iter()
                .filter(|cmd| !Permissions::default().command_allowed(&ext.namespace, cmd))
                .cloned()
                .collect(),
            sql: c.sql,
            ..Permissions::default()
        };
        out.push((
            line("custom_components", i),
            format!("component `{}`", c.id),
            needed,
        ));
    }
    out
}

/// Each contribution that needs a permission `ext` doesn't declare is an
/// error at its line, naming what to declare: the extension doesn't load
/// until its manifest says what it reaches.
fn check_permissions(ext: &mut Extension, files: &dyn ExtensionFiles, file: &str, manifest: &str) {
    let fallback = key_line(manifest, "permissions").or(Some(1));
    let errors: Vec<Diagnostic> = needed_permissions(ext, files, manifest)
        .into_iter()
        .filter_map(|(line, what, needed)| {
            let missing = ext.permissions.missing(&needed);
            (!missing.is_empty()).then(|| {
                at(
                    "manifest.missing_permission",
                    file,
                    line.or(fallback),
                    format!("{what} needs {} in `permissions:`", missing.join(", ")),
                )
            })
        })
        .collect();
    ext.errors.extend(errors);
}

/// Each credential a collector or provider names is a secret setting the
/// extension declares: the one way to declare a secret.
fn check_credentials_declared(ext: &mut Extension, file: &str, manifest: &str) {
    use super::extension_settings::credential_problem;
    let lines = manifest_v2::ManifestLines::new(manifest);
    let mut errors = Vec::new();
    for (i, c) in ext.collectors.iter().enumerate() {
        for problem in c
            .credentials
            .iter()
            .filter_map(|n| credential_problem(ext, n))
        {
            errors.push(at(
                "manifest.undeclared_credential",
                file,
                lines.item("collectors", i),
                format!("collector `{}`: {problem}", c.id),
            ));
        }
    }
    for (i, p) in ext.providers.iter().enumerate() {
        for problem in p
            .pasted_credentials()
            .filter_map(|n| credential_problem(ext, n))
        {
            errors.push(at(
                "manifest.undeclared_credential",
                file,
                lines.item("providers", i),
                format!("provider `{}`: {problem}", p.id),
            ));
        }
    }
    ext.errors.extend(errors);
}

/// The SQL of `ext` that may read its own configuration — a dataset, a page's
/// loader, an advisory — with where each is declared.
fn config_sql(ext: &Extension) -> Vec<(String, Option<String>, &str)> {
    let datasets = ext
        .datasets
        .iter()
        .map(|m| (m.file.clone(), None, m.sql.as_str()));
    let pages = ext.page_files.iter().flat_map(|p| {
        p.loaders.iter().filter_map(|d| match &d.loader {
            crate::pages::schema::Loader::Sql { sql, .. } => {
                Some((p.origin.running.clone(), None, sql.as_str()))
            }
            _ => None,
        })
    });
    let advisories = ext.advisories.iter().map(|a| {
        (
            "extension.yaml".to_string(),
            Some(format!("advisory `{}`", a.id)),
            a.query.as_str(),
        )
    });
    let contexts = ext.contexts.iter().map(|c| {
        (
            "extension.yaml".to_string(),
            Some(format!("context `{}`", c.id)),
            c.query.as_str(),
        )
    });
    datasets
        .chain(pages)
        .chain(advisories)
        .chain(contexts)
        .collect()
}

/// A `config('/pointer')` read names a key the extension's own
/// `configuration.schema` declares (a scalar reads as its literal, an object
/// or array as its JSON text), or the extension fails to load saying which:
/// an unknown key, or a read in an extension that declares no configuration.
fn check_config_reads(ext: &mut Extension) {
    let mut problems = Vec::new();
    for (place, what, sql) in config_sql(ext) {
        let file = relative_to(&ext.path, &place).to_string();
        let problem = |code: &str, message: String| {
            let message = match &what {
                Some(what) => format!("{what}: {message}"),
                None => message,
            };
            Diagnostic::error(code, message).at(&file, None)
        };
        let reads = match oxplow_db::datasets::config_reads(sql) {
            Ok(reads) => reads,
            Err(e) => {
                problems.push(problem("config.unreadable_sql", e.to_string()));
                continue;
            }
        };
        for read in reads {
            let Some(declaration) = &ext.configuration else {
                problems.push(problem(
                    "config.undeclared",
                    format!(
                        "config('{}') reads the extension's own configuration, which it \
                             doesn't declare (`configuration:` in extension.yaml)",
                        read.pointer
                    ),
                ));
                continue;
            };
            match config_key_type(&declaration.schema, &read.pointer) {
                Some("integer" | "number" | "string" | "boolean" | "object" | "array") => {}
                Some(other) => problems.push(problem(
                    "config.not_scalar",
                    format!(
                        "config('{}') is a `{other}` in the configuration schema; \
                         SQL reads a number, string, boolean, object or array",
                        read.pointer
                    ),
                )),
                None => problems.push(
                    problem(
                        "config.unknown_key",
                        format!(
                            "config('{}') names no key of `configuration.schema`",
                            read.pointer
                        ),
                    )
                    .fix("declare it under `properties` with a `type`"),
                ),
            }
        }
    }
    // A report path read from a setting names a string setting of the
    // extension's own `configuration:`.
    for spec in &ext.collectors {
        let Some(pointer) = spec.report.as_ref().and_then(|r| r.setting.as_deref()) else {
            continue;
        };
        let known = ext
            .configuration
            .as_ref()
            .and_then(|declaration| config_key_type(&declaration.schema, pointer));
        if known != Some("string") {
            problems.push(
                Diagnostic::error(
                    "config.unknown_key",
                    format!(
                        "collector `{}`: report setting `{pointer}` isn't a string key of \
                         `configuration.schema`",
                        spec.id
                    ),
                )
                .at("extension.yaml", None)
                .fix("declare it under `properties` with `type: string`"),
            );
        }
    }
    ext.errors.extend(problems);
}

/// The `type` of the schema property at JSON pointer `pointer`, following
/// `properties`; `None` when the schema declares no such property or type.
fn config_key_type<'a>(schema: &'a serde_json::Value, pointer: &str) -> Option<&'a str> {
    config_schema::schema_key(schema, pointer)?
        .get("type")?
        .as_str()
}

/// Name each page file `page` refers to — a param's `options_from`, a
/// column's `expand`, a form's `from` and `choices`, an `embed`, a `{ page,
/// loader }` loader, a `see_also` link (`pages::refs`, the one list) —
/// whole, as one of its own namespace's: `<namespace>/<slug>`, what every
/// reader looks it up by. A bare `#<loader>` is the page's own.
pub(crate) fn qualify_page_refs(page: &mut crate::pages::schema::Page) {
    let own = page.id.clone();
    let namespace = page.namespace().to_string();
    crate::pages::refs::for_each_ref(page, |_, id| {
        if id.starts_with('#') {
            *id = format!("{own}{id}");
        } else if !id.contains('/') {
            *id = format!("{namespace}/{id}");
        }
    });
}

/// The diagnostic codes that drop a page file from `page_files`. A draft
/// run of a dropped page answers with its diagnostic, never with the
/// deployed copy of the same page (`PageRunner::draft`).
pub(crate) const PAGE_DROP_CODES: [&str; 4] = [
    "page.invalid",
    "page.invalid_icon",
    "page.invalid_ref",
    "page.slug_in_two_folders",
];

/// Resolve every icon `page` names (`pages::refs::for_each_icon`): an
/// `assets/<name>.svg` becomes the extension's svg as a data URI. The first
/// that can't be drawn (a name oxplow doesn't draw, a missing svg) is why
/// the page doesn't load.
fn page_icon_problem(
    page: &mut crate::pages::schema::Page,
    files: &dyn ExtensionFiles,
) -> Option<String> {
    let mut problem = None;
    crate::pages::refs::for_each_icon(page, |place, icon| {
        if problem.is_some() {
            return;
        }
        match crate::extension::extension_resources::resolve_icon(icon, files) {
            Ok(resolved) => *icon = resolved,
            Err(why) => problem = Some(format!("{place}: {why}")),
        }
    });
    problem
}

/// What `page` names that it can't: a page file of its own extension
/// that isn't there, the page itself where that isn't allowed (only a
/// form's own loader may list a field's choices), or one of the wrong
/// kind for the place (`pages::refs::kind_problem`). Another extension's
/// is checked once every extension is loaded (`check_cross_refs`).
fn page_ref_problem(
    page: &crate::pages::schema::Page,
    pages: &[crate::pages::schema::Page],
) -> Option<String> {
    crate::pages::refs::refs(page)
        .into_iter()
        .find_map(|(site, target)| {
            // Qualified at load (`qualify_page_refs`): `<namespace>/<slug>`.
            let (id, loader) = crate::pages::refs::split(&target);
            let (namespace, slug) = id.split_once('/')?;
            if namespace != page.namespace() {
                return None;
            }
            if slug == page.slug {
                // A form's own loader may list a field's choices; a param's
                // options may be a loader of the page (`options_from: '#x'`).
                let own_loader = loader.is_some()
                    && matches!(site, crate::pages::refs::RefSite::OptionsFrom { .. });
                if !(site.self_ok() || own_loader) {
                    return Some(format!("{} names the page itself", site.what()));
                }
                return loader.filter(|l| page.loader(l).is_none()).map(|l| {
                    format!(
                        "{} names `#{l}`, which isn't a loader of the page (loaders: {})",
                        site.what(),
                        page.loaders
                            .iter()
                            .map(|d| d.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                });
            }
            match pages.iter().find(|p| p.slug == slug) {
                // `oxplow` is shared: a page it names may be a sibling's,
                // checked once every extension is loaded (`check_cross_refs`).
                None if namespace == CORE_NAMESPACE => None,
                None => Some(format!(
                    "{} names `{id}`, which isn't one of this extension's pages, parts or queries",
                    site.what()
                )),
                Some(found) => crate::pages::refs::kind_problem(&site, found),
            }
        })
}

/// A page's `component` node or `viz: custom` naming a component its
/// extension doesn't declare (`custom_components:`). One of another
/// extension's (`<extension>/<id>`) is that one's to have.
fn component_problem(
    page: &crate::pages::schema::Page,
    components: &[custom_components::CustomComponent],
) -> Result<(), String> {
    use crate::pages::schema::NodeKind;
    for node in page.nodes() {
        let named = match &node.kind {
            NodeKind::Component { component, .. } => Some(component.clone()),
            NodeKind::Viz { config, .. } if config.viz == Viz::Custom => {
                match config.custom.as_ref().and_then(|c| c.component.clone()) {
                    Some(c) => Some(c),
                    None => {
                        return Err(format!(
                            "node `{}`: viz `custom` needs `custom: {{ component: <id> }}`",
                            node.id
                        ))
                    }
                }
            }
            _ => None,
        };
        if let Some(id) = named.filter(|id| !id.contains('/')) {
            if !components.iter().any(|c| c.id == id) {
                return Err(format!(
                    "node `{}`: `{id}` isn't one of this extension's `custom_components`",
                    node.id
                ));
            }
        }
    }
    Ok(())
}

/// What's wrong with a page's `for`, `accepts`, `default` and `pinned`:
/// each resource it renders is a scheme oxplow renders (`https`), one this
/// extension declares, one of foundation's (`oxplow/*`) or another
/// extension's (`<namespace>/<name>`); `accepts` names a param of each
/// (when they're known) with `present`, `absent` or an id pattern; it
/// takes no resource param the resource hasn't (it is run with the URI's
/// params);
/// `default` is for a resource of this extension's, one page per resource;
/// `pinned` and `accepts` are a renderer's.
fn renderer_problem(
    namespace: &str,
    resources: &[crate::extension::extension_resources::ExtensionResource],
    p: &crate::pages::schema::Page,
    pages: &[crate::pages::schema::Page],
) -> Result<(), String> {
    let renders = p.renders.clone();
    // What it takes from the URI it is run for: its resource params but
    // the URI itself and the context's.
    let takes: Vec<&str> = p
        .params
        .iter()
        .filter(|q| !q.role.is_some_and(ParamRole::rides_view))
        .map(|q| q.name.as_str())
        .filter(|n| !matches!(*n, "uri" | "stream_id" | "thread_id"))
        .collect();
    let refs = label_refs(p.label.as_deref())?;
    let named: Vec<String> = refs
        .iter()
        .filter(|(from, _)| *from == LabelFrom::Param)
        .map(|(_, n)| n.clone())
        .collect();
    if renders.is_empty() {
        if p.default || p.pinned || !p.accepts.is_empty() || p.accepts_content.is_some() {
            return Err(
                "`default`, `pinned` and `accepts` are for a renderer: give it `for`".into(),
            );
        }
        if let Some(name) = named
            .iter()
            .find(|n| !p.params.iter().any(|q| &&q.name == n))
        {
            return Err(format!(
                "`label` names `{name}`, which isn't one of its `params`"
            ));
        }
        return Ok(());
    }
    let segment = namespace;
    let foundation = oxplow_domain::uri::resources::foundation();
    for r in &renders {
        let scheme = RENDERED_SCHEMES.contains(&r.as_str());
        let own = |name: &str| resources.iter().find(|x| x.decl.name.to_string() == name);
        let decl = if scheme {
            None
        } else {
            let Ok(name) = r.parse::<oxplow_domain::uri::oxplow_uri::ResourceName>() else {
                return Err(format!(
                    "`for: {r}` isn't a resource (`<namespace>/<name>`) or a scheme oxplow renders ({})",
                    RENDERED_SCHEMES.join(", ")
                ));
            };
            match own(r) {
                Some(x) => Some(&x.decl),
                None if name.namespace() == CORE_NAMESPACE => match foundation.get(&name) {
                    Some(d) => Some(d),
                    None => {
                        return Err(format!(
                            "`for: {r}` isn't a resource oxplow-foundation declares"
                        ))
                    }
                },
                None if name.namespace() == segment => {
                    return Err(format!(
                        "`for: {r}` isn't one of this extension's `resources:`"
                    ))
                }
                // Another extension's: checked when the vocabulary is.
                None => None,
            }
        };
        let has = |name: &str| match decl {
            Some(d) => d.additional || d.params.contains_key(name),
            // A web page's viz takes the page as its `uri`.
            None => !scheme || name == "uri",
        };
        if let Some(name) = named.iter().find(|n| !has(n)) {
            return Err(format!(
                "`label` names `{name}`, which isn't a param of `{r}`"
            ));
        }
        if let Some(name) = takes.iter().find(|n| !has(n)) {
            return Err(format!(
                "it takes `{name}`, which isn't a param of `{r}`: a renderer is run with its URI's params"
            ));
        }
        for (key, rule) in &p.accepts {
            if let Some(d) = decl {
                if !d.additional && !d.params.contains_key(key) {
                    return Err(format!("`accepts: {key}` isn't a param of `{r}`"));
                }
            }
            if !matches!(rule.as_str(), "present" | "absent") {
                crate::param_pattern::param_pattern(rule).map_err(|e| {
                    format!("`accepts: {key}: {rule}` is `present`, `absent` or an id pattern: {e}")
                })?;
            }
        }
        if p.default {
            let ours = if scheme {
                namespace == CORE_NAMESPACE
            } else {
                r.split('/').next() == Some(segment)
            };
            if !ours {
                return Err(format!(
                    "`default` is for a resource this extension declares; `{r}` is another's (a page of yours is one of its renderers to pick)"
                ));
            }
            // Two defaults may share a resource only when each decides
            // by content (`accepts.content`): then one applies where the
            // other doesn't (a text file's editor, an image's viewer),
            // and the list's order picks between them where both do.
            if let Some(other) = pages.iter().find(|q| {
                q.default
                    && q.renders.contains(r)
                    && (q.accepts_content.is_none() || p.accepts_content.is_none())
            }) {
                return Err(format!(
                    "`{r}` has another default renderer, `{}`: two defaults each decide by `accepts: {{ content: <loader> }}`, so one applies where the other doesn't",
                    other.slug
                ));
            }
        }
    }
    Ok(())
}

/// Check the manifest's `panels:` against the extension's viz nodes: a panel
/// id is kebab-case and unique, its viz nodes exist, a badge declares an
/// `alert`, and a `stream` / `thread` data scope's viz nodes declare `stream_id` /
/// `thread_id` (what the nav binds). Each error names the entry's index.
fn parse_panels(
    extension: &str,
    namespace: &str,
    pages: &[crate::pages::schema::Page],
    raw: serde_yaml::Value,
) -> (Vec<ExtensionPanel>, Vec<(Option<usize>, String)>) {
    let mut panels: Vec<ExtensionPanel> = Vec::new();
    let mut errors = Vec::new();
    let Some(list) = raw.as_sequence() else {
        return (panels, vec![(None, "`panels` must be a list".into())]);
    };
    for (i, v) in list.iter().enumerate() {
        let p = match serde_yaml::from_value::<PanelFile>(v.clone()) {
            Ok(p) => p,
            Err(e) => {
                errors.push((Some(i), format!("panels: {e} (a panel is `{{ id, title, icon?, data_scope: project | stream | thread, body, badge?, open?, collapsed?, count?, dock? }}`)")));
                continue;
            }
        };
        let err = |e: String| (Some(i), format!("panel `{}`: {e}", p.id));
        if !oxplow_domain::contribution::valid_local(
            oxplow_domain::contribution::ContributionKind::Panel,
            &p.id,
        ) {
            errors.push(err("a panel id is lowercase letters, digits and `-`".into()));
            continue;
        }
        if panels
            .iter()
            .any(|q| q.id == format!("{namespace}/{}", p.id))
        {
            errors.push(err("declared twice".into()));
            continue;
        }
        let needs = match p.data_scope {
            PanelDataScope::Project => None,
            PanelDataScope::Stream => Some("stream_id"),
            PanelDataScope::Thread => Some("thread_id"),
        };
        let mut ok = true;
        if let Some(open) = &p.open {
            let page = oxplow_domain::uri::build::parse_resource(
                open,
                oxplow_domain::uri::resources::PAGE,
            )
            .is_ok();
            if !page {
                errors.push(err(format!(
                    "`open` must be a page URI (`oxplow:oxplow/page?page=<page>`), not `{open}`"
                )));
                ok = false;
            }
        }
        use crate::pages::refs::{kind_problem, RefSite};
        for (role, site, slug) in [
            ("body", RefSite::PanelBody, Some(&p.body)),
            ("badge", RefSite::PanelBadge, p.badge.as_ref()),
            ("collapsed", RefSite::PanelCollapsed, p.collapsed.as_ref()),
            ("count", RefSite::PanelCount, p.count.as_ref()),
        ] {
            let Some(slug) = slug else { continue };
            let Some(page) = pages.iter().find(|pg| &pg.slug == slug) else {
                errors.push(err(format!(
                    "its {role} `{slug}` isn't one of this extension's pages or parts"
                )));
                ok = false;
                continue;
            };
            if let Some(why) = kind_problem(&site, page) {
                errors.push(err(why));
                ok = false;
                continue;
            }
            if role == "badge" && page.badge.is_none() && page.alert.is_none() {
                errors.push(err(format!(
                    "its badge page `{slug}` declares no `badge` or `alert` (the badge is its count)"
                )));
                ok = false;
            }
            if let Some(param) = needs {
                if !page.params.iter().any(|pp| pp.name == param) {
                    errors.push(err(format!(
                        "a panel whose data_scope is a stream or thread gives its pages `{param}`; page `{slug}` must declare it in `params`"
                    )));
                    ok = false;
                }
            }
        }
        if ok {
            panels.push(ExtensionPanel {
                id: format!("{namespace}/{}", p.id),
                extension: extension.to_string(),
                title: p.title,
                icon: p.icon,
                data_scope: p.data_scope,
                body: format!("{namespace}/{}", p.body),
                badge: p.badge.map(|b| format!("{namespace}/{b}")),
                open: p.open,
                collapsed: p.collapsed.map(|c| format!("{namespace}/{c}")),
                count: p.count.map(|c| format!("{namespace}/{c}")),
                dock: p.dock,
            });
        }
    }
    (panels, errors)
}

/// What's wrong with a form's `fields`, `mode` and their conditions.
fn form_fields_problem(f: &FormSpec) -> Option<String> {
    let Some(fields) = &f.fields else {
        return (f.mode == FormMode::Edit)
            .then(|| "form: `mode: edit` needs `fields`: the ones it edits".to_string());
    };
    let names: Vec<&str> = fields.iter().map(|x| x.name()).collect();
    if let Some(missing) = f
        .again
        .iter()
        .flat_map(|a| &a.keep)
        .find(|k| !names.contains(&k.as_str()))
    {
        return Some(format!(
            "form: `again.keep` names `{missing}`, which isn't one of its `fields`"
        ));
    }
    fields.iter().find_map(|field| {
        let name = field.name();
        if field.secret() && f.fixed.iter().any(|k| k == name) {
            return Some(format!("form: `{name}` can't be both fixed and secret"));
        }
        field.visible_if().keys().find_map(|on| {
            if on == name {
                Some(format!("form: `{name}` can't show by its own value"))
            } else if !names.contains(&on.as_str()) {
                Some(format!(
                    "form: `{name}`'s `visible_if` names `{on}`, which isn't one of its `fields`"
                ))
            } else {
                None
            }
        })
    })
}

/// What's wrong with a lazy tree (`tree.lazy` / `tree.branch`): the param
/// must be the viz's own, with a `default` (the top level) and not one
/// the context supplies; `branch` says which rows open; a column that
/// `select`s the lazy param would re-root the page instead of opening.
fn lazy_tree_problem(cfg: &VizConfig, t: &VizTree) -> Option<String> {
    let Some(lazy) = &t.lazy else {
        return t
            .branch
            .is_some()
            .then(|| "`tree.branch` is for a lazy tree (`tree.lazy: <param>`)".to_string());
    };
    if ViewContext::supplies(lazy) {
        return Some(format!(
            "`tree.lazy` can't be `{lazy}`: the context supplies it"
        ));
    }
    let Some(param) = cfg.params.iter().find(|p| p.name == *lazy) else {
        return Some(format!(
            "`tree.lazy` names param `{lazy}`, which the viz doesn't declare"
        ));
    };
    if param.default.is_none() {
        return Some(format!(
            "`tree.lazy` param `{lazy}` needs a `default`: the top level"
        ));
    }
    if t.branch.is_none() {
        return Some("`tree.lazy` needs `tree.branch: <column>` (the rows that open)".to_string());
    }
    cfg.columns
        .iter()
        .find(|c| c.select.as_deref() == Some(lazy.as_str()))
        .map(|c| {
            format!(
                "column `{}`: `select` names the tree's `lazy` param; a click opens the branch instead",
                c.key
            )
        })
}

pub(crate) fn shape_problem(cfg: &VizConfig, components: &[String]) -> Option<String> {
    // `block` names the viz key the missing columns go under.
    let need = |block: &str, fields: &[(&str, &Option<String>)]| -> Option<String> {
        let missing: Vec<&str> = fields
            .iter()
            .filter(|(_, v)| v.is_none())
            .map(|(n, _)| *n)
            .collect();
        (!missing.is_empty()).then(|| {
            format!(
                "viz `{}` needs `{block}: {{ {} }}`",
                format!("{:?}", cfg.viz).to_lowercase(),
                missing
                    .iter()
                    .map(|m| format!("{m}: <column>"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    };
    if let Some(problem) = row_style_problem(cfg)
        .or_else(|| param_problem(&cfg.params))
        .or_else(|| highlight_problem(cfg))
        .or_else(|| markdown_problem(cfg))
    {
        return Some(problem);
    }
    let chart = cfg.chart.clone().unwrap_or_default();
    if chart.targets.is_some() && cfg.viz != Viz::Line {
        return Some("chart: `targets` draws target lines on viz `line` only".to_string());
    }
    if chart.select_range.is_some() && cfg.viz != Viz::Line {
        return Some("chart: `select_range` is for viz `line` only".to_string());
    }
    let spans = cfg.spans.clone().unwrap_or_default();
    for (block, name) in [
        ("chart", &chart.select_range),
        ("spans", &spans.select_range),
    ] {
        if let Some(problem) = name
            .as_deref()
            .and_then(|n| select_range_problem(cfg, block, n))
        {
            return Some(problem);
        }
    }
    match cfg.viz {
        Viz::Bar | Viz::Line => need("chart", &[("x", &chart.x), ("y", &chart.y)]),
        Viz::Treemap | Viz::Flame => {
            let h = cfg.hierarchy.clone().unwrap_or_default();
            need("hierarchy", &[("size", &h.size)]).or_else(|| match (&h.path, &h.id, &h.parent) {
                (Some(_), Some(_), _) | (Some(_), _, Some(_)) => {
                    Some("`hierarchy` nests by `path` or by `id`, not both".to_string())
                }
                (None, None, Some(_)) => Some(
                    "`hierarchy.parent` names the parent's `id`: give `hierarchy.id` too".to_string(),
                ),
                (None, None, None) => Some(
                    "`hierarchy` nests by `path`, or by `id` and `parent`: give one".to_string(),
                ),
                _ => None,
            })
        }
        Viz::Tree => {
            let t = cfg.tree.clone().unwrap_or_default();
            // Over paths, the path is the id, the parent and the label.
            let shape = if t.path.is_some() {
                [&t.id, &t.parent, &t.label].iter().any(|k| k.is_some()).then(|| {
                    "`tree.path` names the id, the parent and the label: give it, or `id`/`parent`/`label`, not both".to_string()
                })
            } else {
                need(
                    "tree",
                    &[("id", &t.id), ("parent", &t.parent), ("label", &t.label)],
                )
            };
            shape.or_else(|| lazy_tree_problem(cfg, &t))
        }
        Viz::Timeline => {
            let t = cfg.timeline.clone().unwrap_or_default();
            need("timeline", &[("at", &t.at), ("label", &t.label)])
        }
        Viz::Spans => need("spans", &[("start", &spans.start), ("label", &spans.label)])
            .or_else(|| {
                (spans.parent.is_some() && spans.id.is_none()).then(|| {
                    "`spans.parent` names the parent's `id`: give `spans.id` too".to_string()
                })
            }),
        Viz::Graph => {
            let g = cfg.graph.clone().unwrap_or_default();
            need("graph", &[("source", &g.source), ("target", &g.target)]).or_else(|| {
                g.select
                    .as_deref()
                    .filter(|s| !cfg.params.iter().any(|p| p.name == *s))
                    .map(|s| format!("`graph.select: {s}` names a param the viz doesn't declare"))
            })
        }
        Viz::Matrix => {
            let m = cfg.matrix.clone().unwrap_or_default();
            need(
                "matrix",
                &[("row", &m.row), ("column", &m.column), ("value", &m.value)],
            )
        }
        Viz::Walkthrough => {
            let w = cfg.walkthrough.clone().unwrap_or_default();
            need("walkthrough", &[("title", &w.title)]).or_else(|| {
                w.step
                    .as_deref()
                    .filter(|s| !cfg.params.iter().any(|p| p.name == *s))
                    .map(|s| {
                        format!("`walkthrough.step: {s}` names a param the viz doesn't declare")
                    })
            })
        }
        Viz::Pager => match &cfg.pager {
            None => Some("viz `pager` needs `pager: { param: <page param>, total: <column> }`".to_string()),
            Some(p) => need("pager", &[("total", &p.total)]).or_else(|| {
                (!cfg
                    .params
                    .iter()
                    .any(|q| q.name == p.param && q.kind() == crate::pages::spec::ParamType::Page))
                .then(|| {
                    format!("`pager.param: {}` names no `type: page` param of the page", p.param)
                })
            }),
        },
        Viz::Steps => {
            let s = cfg.steps.clone().unwrap_or_default();
            need("steps", &[("label", &s.label)])
        }
        Viz::Sections => {
            let s = cfg.sections.clone().unwrap_or_default();
            need("sections", &[("title", &s.title)])
        }
        Viz::Code => {
            let c = cfg.code.clone().unwrap_or_default();
            need("code", &[("path", &c.path), ("revision", &c.revision)])
        }
        Viz::Media => {
            let m = cfg.media.clone().unwrap_or_default();
            need("media", &[("path", &m.path)])
        }
        Viz::Editor => {
            let e = cfg.editor.clone().unwrap_or_default();
            need("editor", &[("path", &e.path)])
        }
        Viz::Terminal => {
            let t = cfg.terminal.clone().unwrap_or_default();
            need("terminal", &[("of", &t.of)])
        }
        Viz::Diff => {
            let d = cfg.diff.clone().unwrap_or_default();
            need(
                "diff",
                &[("path", &d.path), ("from", &d.from), ("to", &d.to)],
            )
        }
        Viz::Hunks => {
            let h = cfg.hunks.clone().unwrap_or_default();
            need(
                "hunks",
                &[("path", &h.path), ("from", &h.from), ("to", &h.to)],
            )
        }
        Viz::Form => {
            let f = cfg.form.clone().unwrap_or_default();
            need("form", &[("command", &f.command)])
                .or_else(|| {
                    let command = f.command.as_deref().unwrap_or_default();
                    oxplow_domain::CommandSpec::validate_id(command)
                        .err()
                        .map(|e| format!("form: {e}"))
                })
                .or_else(|| {
                    f.fixed
                        .iter()
                        .find(|k| {
                            f.defaults
                                .as_ref()
                                .and_then(|d| d.get(k.as_str()))
                                .is_none()
                        })
                        .map(|k| format!("form: fixed field `{k}` needs a value in `defaults`"))
                })
                .or_else(|| form_fields_problem(&f))
        }
        Viz::Custom => match cfg.custom.as_ref().and_then(|c| c.component.as_ref()) {
            None => Some("viz `custom` needs `custom: { component: <id> }`".into()),
            Some(c) if !components.contains(c) => Some(format!(
                "viz `custom`: `{c}` isn't one of this extension's `custom_components`"
            )),
            Some(_) => None,
        },
        Viz::Board if cfg.group.is_none() => {
            Some("`board` needs `group: { by: <column> }` (its columns)".to_string())
        }
        Viz::Icons
            if cfg
                .columns
                .first()
                .is_none_or(|c| c.icon.is_none()) =>
        {
            Some(
                "`icons` draws each row as its first column's `icon`: give `columns: [{ key, icon, link? }]`"
                    .to_string(),
            )
        }
        Viz::Table
        | Viz::List
        | Viz::Icons
        | Viz::Number
        | Viz::Markdown
        | Viz::Detail
        | Viz::Board
        | Viz::Approvals | Viz::Settings => None,
    }
}

/// A `markdown` block off its viz, or an edit action that doesn't save the
/// text the viz shows: a markdown viz's text, or a row-tile dashboard's
/// text tiles (`tile.text`, edited in place).
fn markdown_problem(cfg: &VizConfig) -> Option<String> {
    let viz = format!("{:?}", cfg.viz).to_lowercase();
    if cfg.markdown.is_some() && cfg.viz != Viz::Markdown {
        return Some(format!("`markdown` is for viz `markdown`, not `{viz}`"));
    }
    let edit = cfg.actions.iter().find(|a| a.edit)?;
    if cfg.viz != Viz::Markdown {
        return Some(format!(
            "an edit action (`{}`) is a `markdown` viz's, not `{viz}`'s",
            edit.id
        ));
    }
    let saved = edit_column(edit)?;
    match cfg.markdown.as_ref().and_then(|m| m.text.as_deref()) {
        None => Some(format!(
            "`{}` saves the text: give the viz `markdown: {{ text: {saved} }}`",
            edit.id
        )),
        Some(shown) if shown != saved => Some(format!(
            "`{}` saves `{saved}`, but the viz shows `{shown}`",
            edit.id
        )),
        Some(_) => None,
    }
}

/// A column that highlights a param the viz doesn't declare.
/// A `select_range: <name>` in `block` that names no `date_range` param
/// of the viz: a drag across the chart sets that param to `<from>..<to>`.
fn select_range_problem(cfg: &VizConfig, block: &str, name: &str) -> Option<String> {
    match cfg.params.iter().find(|p| p.name == name) {
        None => Some(format!(
            "{block}: `select_range: {name}` names a param the viz doesn't declare"
        )),
        Some(p) if p.kind != Some(crate::pages::spec::ParamType::DateRange) => Some(format!(
            "{block}: `select_range: {name}` names a param that isn't a `date_range`"
        )),
        Some(_) => None,
    }
}

fn highlight_problem(cfg: &VizConfig) -> Option<String> {
    cfg.columns.iter().find_map(|c| {
        [("highlight", &c.highlight), ("select", &c.select)]
            .into_iter()
            .find_map(|(field, name)| {
                let name = name.as_deref()?;
                (!cfg.params.iter().any(|p| p.name == name)).then(|| {
                    format!(
                        "column `{}`: `{field}: {name}` names a param the viz doesn't declare",
                        c.key
                    )
                })
            })
    })
}

/// Row styling on a viz that doesn't draw rows that way: `group` and
/// `depth` and `edge` are for `list` / `table`, `emphasis` also for `tree`.
fn row_style_problem(cfg: &VizConfig) -> Option<String> {
    let rows = matches!(cfg.viz, Viz::List | Viz::Table);
    let viz = format!("{:?}", cfg.viz).to_lowercase();
    if cfg.group.is_some() && !rows && cfg.viz != Viz::Board {
        return Some(format!(
            "`group` is only for `list`, `table` and `board`, not `{viz}`"
        ));
    }
    if cfg
        .group
        .as_ref()
        .is_some_and(|g| !g.compact.is_empty() || !g.grown.is_empty())
        && cfg.viz != Viz::List
    {
        return Some(format!(
            "`group.compact` and `group.grown` are only for `list`, not `{viz}`"
        ));
    }
    if cfg.depth.is_some() && !rows {
        return Some(format!(
            "`depth` is only for `list` and `table`, not `{viz}`"
        ));
    }
    if cfg.edge.is_some() && !rows {
        return Some(format!(
            "`edge` is only for `list` and `table`, not `{viz}`"
        ));
    }
    if cfg.emphasis.is_some() && !rows && cfg.viz != Viz::Tree {
        return Some(format!(
            "`emphasis` is only for `list`, `table` and `tree`, not `{viz}`"
        ));
    }
    if cfg.reveal.is_some() && !rows && cfg.viz != Viz::Tree {
        return Some(format!(
            "`reveal` is only for `list`, `table` and `tree`, not `{viz}`"
        ));
    }
    if cfg.single_line && cfg.viz != Viz::Table {
        return Some(format!("`single_line` is only for `table`, not `{viz}`"));
    }
    if cfg.chartable && cfg.viz != Viz::Table {
        return Some(format!("`chartable` is only for `table`, not `{viz}`"));
    }
    lanes_problem(cfg, &viz)
}

/// A `lanes` column and its `parents` go together, on a `table` that draws
/// its rows in the order given (a list has no column cells to line up).
fn lanes_problem(cfg: &VizConfig, viz: &str) -> Option<String> {
    use crate::pages::spec::ColumnFormat;
    for c in &cfg.columns {
        let lanes = c.format == Some(ColumnFormat::Lanes);
        if lanes && c.parents.is_none() {
            return Some(format!(
                "column `{}`: `format: lanes` needs `parents: <column>`",
                c.key
            ));
        }
        if !lanes && c.parents.is_some() {
            return Some(format!(
                "column `{}`: `parents` is for a `format: lanes` column",
                c.key
            ));
        }
        if lanes && cfg.viz != Viz::Table {
            return Some(format!("`format: lanes` is only for `table`, not `{viz}`"));
        }
        if lanes && (cfg.group.is_some() || cfg.depth.is_some()) {
            return Some(
                "`format: lanes` draws the rows in their order: not with `group` or `depth`"
                    .to_string(),
            );
        }
    }
    None
}

/// Clear what a disabled extension contributes; it stays listed so
/// Settings can turn it back on.
fn apply_disabled(mut ext: Extension, settings: &oxplow_config::ExtensionSettings) -> Extension {
    // A listed-only one runs nothing; one oxplow relies on is never off.
    let runs = !matches!(ext.deployment, Deployment::Undeployed | Deployment::NotHere);
    if !runs || is_off(settings, &ext.name) {
        ext.enabled = false;
        clear_contributions(&mut ext);
    }
    ext
}

pub(crate) fn clear_contributions(ext: &mut Extension) {
    ext.ui = ExtensionUi::default();
    ext.collectors.clear();
    ext.providers.clear();
    ext.custom_components.clear();
    ext.event_types = Default::default();
    ext.shared_models = Default::default();
    ext.resources.clear();
    ext.effects.clear();
    ext.implementations.clear();
    ext.skills.clear();
    ext.contexts.clear();
    ext.run_patterns.clear();
    ext.file_kinds.clear();
    ext.links.clear();
    ext.test_conventions.clear();
    ext.subscriptions.clear();
    ext.advisories.clear();
    ext.measures.clear();
    ext.dimensions.clear();
    ext.metrics.clear();
    ext.datasets.clear();
    ext.panels.clear();
    ext.commands.clear();
    ext.jobs.clear();
    ext.ai_profiles.clear();
    ext.storage = Default::default();
    ext.action_points.clear();
    ext.contributions.clear();
}

pub(crate) fn disabled_error(name: &str) -> DomainError {
    DomainError::Invalid(format!(
        "extension `{name}` is disabled (`oxplow.extensions.{name}.enabled` is false at the local, project or global level); enable it in Settings → Extensions"
    ))
}

/// The HEAD commit of stream `stream_id`, when it is known.
pub(crate) async fn stream_head(
    layer: &crate::sql_gateway::SqlGateway,
    stream_id: i64,
) -> Result<Option<String>, DomainError> {
    let rows = layer
        .run(
            oxplow_db::SqlQuery::new("SELECT head_sha FROM v_stream WHERE id = :id")
                .named(vec![("id".into(), SqlCell::Int(stream_id))])
                .limit(Some(1)),
        )
        .await?;
    Ok(match rows.rows.first().and_then(|r| r.first()) {
        Some(SqlCell::Text(sha)) => Some(sha.clone()),
        _ => None,
    })
}

/// Load one extension and dry-run every page with default params,
/// reporting query failures and `columns` keys the query doesn't
/// return as errors.
pub async fn validate_extension(
    layer: &crate::sql_gateway::SqlGateway,
    catalog: &crate::extension::extension_catalog::ExtensionCatalog,
    root: &Path,
    name: &str,
    commands: Option<CommandSchemas<'_>>,
) -> Result<Extension, DomainError> {
    // A check reads the source whether or not the extension is on: it is
    // how an extension is made ready to deploy.
    let project = catalog.project_of(root);
    let settings = oxplow_config::extension_settings(&project);
    let mut declared = load_sources(root, &project, &settings);
    let index = declared
        .iter()
        .position(|ext| ext.name == name)
        .ok_or(DomainError::NotFound)?;
    let mut ext = declared.swap_remove(index);
    let path = ext.path.clone();
    let read = |rel: &str| files_at(root, &path).ok().and_then(|f| f.read(rel));
    prepare(layer, catalog, root, &mut ext, &read, commands).await;
    if let Ok(files) = files_at(root, &path) {
        check_credentials(&mut ext, files.as_ref());
        check_measures(&mut ext, &declared, files.as_ref());
        check_dependencies(&mut ext, &declared, files.as_ref());
    }
    let points: std::collections::BTreeSet<String> = declared
        .iter()
        .chain(std::iter::once(&ext))
        .flat_map(|e| e.action_points.iter().map(|p| p.id.clone()))
        .collect();
    let found = unknown_action_points(&ext, &points);
    ext.warnings.extend(found);
    Ok(ext)
}

/// A metric's source measure and a collector's fact measures are normally
/// ones `ext` declares, or ones an extension it may use declares: the
/// required foundation, or one it `requires:`. Any other resolves only if
/// something else happens to declare it when the catalog is assembled, so
/// it is a warning, not an error — but a typo would be silent otherwise.
/// The `oxplow` namespace is shared by the extensions that ship with
/// oxplow, so one of them may name a measure a sibling declares.
fn check_measures(ext: &mut Extension, others: &[Extension], files: &dyn ExtensionFiles) {
    let shares = ext.namespace == oxplow_config::OXPLOW_NAMESPACE;
    let usable: Vec<&str> = others
        .iter()
        .filter(|o| {
            crate::bundled_extensions::is_required(&o.name) || ext.requires.contains(&o.name)
        })
        .flat_map(|o| o.measures.iter().filter_map(|m| m.key.as_deref()))
        .chain(ext.measures.iter().filter_map(|m| m.key.as_deref()))
        .collect();
    let known = |key: &str| usable.contains(&key) || (shares && key.starts_with("oxplow."));
    let manifest = files.read("extension.yaml").unwrap_or_default();
    let warn_at = |code: &str, key: &str, e: String| {
        Diagnostic::warning(code, e).at("extension.yaml", key_line(&manifest, key))
    };
    let mut found = Vec::new();
    for spec in &ext.metrics {
        if let Some(sm) = spec.source_measure.as_deref().filter(|sm| !known(sm)) {
            found.push(warn_at(
                "metric.unknown_measure",
                "metrics",
                format!(
                    "metric `{}`: measure `{sm}` isn't declared by this extension, foundation \
                     or an extension it requires",
                    spec.key.clone().unwrap_or_default()
                ),
            ));
        }
    }
    for c in &ext.collectors {
        for fact in c.facts.iter().filter(|f| !known(f)) {
            found.push(warn_at(
                "collector.unknown_measure",
                "collectors",
                format!(
                    "collector `{}`: facts `{fact}`, which isn't declared by this extension, \
                     foundation or an extension it requires",
                    c.id
                ),
            ));
        }
    }
    ext.warnings.extend(found.into_iter().map(|d| {
        d.fix("declare it under `measures:`, or add the extension that declares it to `requires:`")
    }));
}

/// Another extension `ext` uses but doesn't declare — reads its dataset
/// (`v_<namespace>_…` in a page or a dataset), mounts at or names its page
/// (`<namespace>/…`), runs its command (`<namespace>.…`) — is an error at the
/// first place it does: a test runs `ext` with only what it declares
/// (`requires:`, or the extension an import names), and a person may turn
/// the other off. The required foundation, and a command in a namespace it
/// shares, need no declaration.
fn check_dependencies(ext: &mut Extension, others: &[Extension], files: &dyn ExtensionFiles) {
    use oxplow_domain::contribution::RefPart;
    let declared: std::collections::BTreeSet<&str> =
        ext.requires.iter().map(String::as_str).collect();
    // An import names its producer by namespace.
    let imported: std::collections::BTreeSet<&str> = ext
        .public_contracts
        .imports
        .iter()
        .map(|i| i.contribution.namespace.as_str())
        .collect();
    // A command namespace the required foundation, or `ext` itself, holds
    // too is no one other extension's to declare.
    let shared: Vec<String> = others
        .iter()
        .filter(|o| crate::bundled_extensions::is_required(&o.name))
        .map(|o| o.namespace.clone())
        .chain([ext.namespace.clone()])
        .collect();
    let others: Vec<&Extension> = others
        .iter()
        .filter(|o| {
            o.name != ext.name
                && !crate::bundled_extensions::is_required(&o.name)
                && !declared.contains(o.name.as_str())
                && !imported.contains(o.namespace.as_str())
        })
        .collect();
    let mut found: Vec<(String, String, String, usize)> = Vec::new();
    let mut note = |owner: &str, what: String, file: String, line: usize| {
        if !found.iter().any(|(o, _, _, _)| o == owner) {
            found.push((owner.to_string(), what, file, line));
        }
    };
    // A slot it mounts at.
    for mount in &ext.ui.page_slots {
        // The host is the page of whichever extension declares it.
        if let Some(owner) = others.iter().find(|o| {
            o.namespace != ext.namespace && o.page_files.iter().any(|p| p.id == mount.host)
        }) {
            note(
                &owner.name,
                format!("its slot `{}.{}`", mount.host, mount.slot),
                "extension.yaml".to_string(),
                1,
            );
        }
    }
    // What its pages, datasets and scripts name.
    let mut paths = files.paths().unwrap_or_default();
    paths.sort();
    for rel in paths.iter().filter(|p| {
        (p.ends_with(".yaml")
            && PageKind::ALL
                .iter()
                .any(|k| p.starts_with(&format!("{}/", k.folder()))))
            || (p.starts_with("datasets/") && p.ends_with(".sql"))
            || p.ends_with(".star")
    }) {
        let Some(text) = files.read(rel) else {
            continue;
        };
        for (n, line) in text.lines().enumerate() {
            let line_no = n + 1;
            for owner in &others {
                // Ids and names are the namespace's, so extensions sharing
                // one (oxplow's own shipped ones) can't be told apart.
                if owner.namespace == ext.namespace {
                    continue;
                }
                let refs = oxplow_domain::contribution::own_references(line, &owner.namespace);
                // The namespace may be shared with core's names (`oxplow`:
                // `oxplow/file` is a resource): only what `owner` itself
                // declares is its.
                let declares = |part: RefPart, token: &str| match part {
                    RefPart::Dataset => owner.datasets.iter().any(|d| {
                        oxplow_db::datasets::extension_view(&owner.namespace, &d.decl.name) == token
                    }),
                    RefPart::Page => {
                        let id = token.split('#').next().unwrap_or(token);
                        owner.page_files.iter().any(|p| p.id == id)
                    }
                    RefPart::Command => true,
                };
                let word = |part: RefPart| {
                    refs.iter()
                        .filter(|r| r.part == part)
                        .map(|r| line[r.token.clone()].to_string())
                        .find(|token| declares(part, token))
                };
                if let Some(name) = word(RefPart::Dataset) {
                    note(
                        &owner.name,
                        format!("its dataset `{name}`"),
                        rel.clone(),
                        line_no,
                    );
                } else if let Some(name) = word(RefPart::Page) {
                    note(
                        &owner.name,
                        format!("its page `{name}`"),
                        rel.clone(),
                        line_no,
                    );
                } else if !shared.contains(&owner.namespace) {
                    if let Some(name) = word(RefPart::Command) {
                        note(
                            &owner.name,
                            format!("its command `{name}`"),
                            rel.clone(),
                            line_no,
                        );
                    }
                }
            }
        }
    }
    for (owner, what, file, line) in found {
        ext.errors.push(
            Diagnostic::error(
                "requires.undeclared",
                format!(
                    "uses `{owner}` ({what}) without declaring it — a test runs `{}` without \
                     `{owner}`, and a person may turn it off",
                    ext.name
                ),
            )
            .at(file, Some(line))
            .fix(format!(
                "`requires: [{owner}]` in extension.yaml (or import what it reads)"
            )),
        );
    }
}

/// An extension's manifest, scripts and fixtures, read for what looks like
/// a credential (`credential_lint`): warnings, never the value — a source
/// is one `share` away from a commit.
fn check_credentials(ext: &mut Extension, files: &dyn ExtensionFiles) {
    let Ok(mut paths) = files.paths() else { return };
    paths.sort_unstable();
    for rel in paths {
        let scanned =
            rel == "extension.yaml" || rel.ends_with(".star") || rel.starts_with("fixtures/");
        if !scanned {
            continue;
        }
        if let Some(text) = files.read(&rel) {
            ext.warnings
                .extend(crate::credential_lint::suspects(&text).into_iter().map(|s| {
                    Diagnostic::warning(
                        "manifest.credential",
                        format!(
                            "looks like {} in a shared extension, which travels with the repository",
                            s.what
                        ),
                    )
                    .at(&rel, Some(s.line))
                    .fix(
                        "keep it out of the files (a collector's `credentials:` holds one in the \
                         keychain) and rotate it if it was ever real",
                    )
                }));
        }
    }
}

/// A fixture file is an example: each `fixtures/<name>.yaml` no intent
/// example names joins `intent.examples` (by name, after the listed ones),
/// so writing a test is writing one file and everything that runs or reads
/// the examples sees it. `dataset-*` and `provider-*` fixtures belong to a
/// dataset or a provider, not to an example. An extension with neither is
/// a warning: nothing tests it. (An intent example with no fixture is
/// `extension test`'s warning: a fresh scaffold has such examples.)
fn fixtures_are_examples(ext: &mut Extension, files: &dyn ExtensionFiles) {
    let Some(intent) = &mut ext.intent else {
        return;
    };
    let fixtures = files.list("fixtures");
    let mut unlisted: Vec<&str> = fixtures
        .iter()
        .filter_map(|f| f.strip_suffix(".yaml"))
        .filter(|n| !n.starts_with("dataset-") && !n.starts_with("provider-"))
        .filter(|n| !intent.examples.iter().any(|e| e.name == *n))
        .collect();
    unlisted.sort_unstable();
    intent
        .examples
        .extend(unlisted.into_iter().map(|name| manifest_v2::IntentExample {
            name: name.to_string(),
            input: serde_json::Value::Null,
            expect: serde_json::Value::Null,
        }));
    if intent.examples.is_empty() {
        let line = files
            .read("extension.yaml")
            .and_then(|text| manifest_v2::key_line(&text, "intent"));
        ext.warnings.push(
            Diagnostic::warning("intent.examples_empty", "`intent.examples` is empty")
                .at("extension.yaml", line)
                .fix(
                    "add a fixture (`fixtures/<example>.yaml`) so the extension can be tested \
                     and regenerated",
                ),
        );
    }
}

/// What a check asks the running oxplow's command registry (the
/// `CommandBus`): a command's input schema by name — what an example's or
/// a component's command is checked against — and who holds a
/// command namespace. A plain schema closure is one with no namespaces.
/// `None` where there's no running app to ask (the CLI).
pub trait RunningCommands: Sync {
    fn input_schema(&self, name: &str) -> Option<serde_json::Value>;
    /// Who holds `namespace` (`oxplow`, `oxplow:oxplow/extension?name=<name>`,
    /// `provider:<instance>`), `None` when it's free.
    fn namespace_owner(&self, _namespace: &str) -> Option<String> {
        None
    }
}

impl<F: Fn(&str) -> Option<serde_json::Value> + Sync> RunningCommands for F {
    fn input_schema(&self, name: &str) -> Option<serde_json::Value> {
        self(name)
    }
}

/// The registry a check is given.
pub type CommandSchemas<'a> = &'a dyn RunningCommands;

/// A form action's `fields` are fields of its command's input: one the
/// schema doesn't have is refused where the page loads, not met as a form
/// that quietly shows nothing for it. Where the registry can't be asked
/// (the CLI), or the command isn't in it, nothing is checked.
fn check_action_fields(ext: &mut Extension, commands: Option<CommandSchemas<'_>>) {
    let Some(schema_of) = commands else { return };
    let mut problems = Vec::new();
    for page in &ext.page_files {
        let node_actions = page.nodes().into_iter().filter_map(|n| match &n.kind {
            crate::pages::schema::NodeKind::Viz { config, .. } => Some(&config.actions),
            _ => None,
        });
        for actions in std::iter::once(&page.actions).chain(node_actions) {
            for a in actions.iter().filter(|a| !a.fields.is_empty()) {
                let Some(schema) = a.command.as_deref().and_then(|c| schema_of.input_schema(c))
                else {
                    continue;
                };
                let Some(props) = schema.get("properties").and_then(|p| p.as_object()) else {
                    continue;
                };
                for field in &a.fields {
                    if !props.contains_key(field.name()) {
                        problems.push(
                            Diagnostic::error(
                                "page.unknown_action_field",
                                format!(
                                    "page `{}`: action `{}`: `fields` names `{}`, which isn't an input of `{}` (inputs: {})",
                                    page.slug,
                                    a.id,
                                    field.name(),
                                    a.command.as_deref().unwrap_or_default(),
                                    props.keys().cloned().collect::<Vec<_>>().join(", ")
                                ),
                            )
                            .at(relative_to(&ext.path, &page.origin.running), None),
                        );
                    }
                }
            }
        }
    }
    ext.errors.extend(problems);
}

/// A custom component's declared commands must exist; a `custom` viz
/// that also fills a kit role block gets a nudge — the kit may already
/// render it (the honest extent of a "this reimplements the kit" lint).
fn check_components(
    ext: &mut Extension,
    read: &dyn Fn(&str) -> Option<String>,
    commands: Option<CommandSchemas<'_>>,
) {
    let pages = custom_components::bundle_problems(ext, read);
    ext.errors.extend(pages);
    let warnings = custom_components::bundle_warnings(ext, read);
    ext.warnings.extend(warnings);
    if let Some(schema_of) = commands {
        let missing: Vec<(String, String)> = ext
            .custom_components
            .iter()
            .flat_map(|c| {
                c.commands
                    .iter()
                    .filter(|n| schema_of.input_schema(n).is_none())
                    .map(|n| (c.id.clone(), n.clone()))
            })
            .collect();
        for (component, command) in missing {
            ext.errors.push(
                Diagnostic::error(
                    "component.unregistered_command",
                    format!(
                        "custom component `{component}` declares command `{command}`, \
                         which isn't registered"
                    ),
                )
                .at("extension.yaml", None)
                .contribution(format!("{}/{component}", ext.namespace)),
            );
        }
    }
    let lookalikes: Vec<(String, &'static str)> = ext
        .page_files
        .iter()
        .flat_map(|p| p.nodes().into_iter().map(move |n| (p, n)))
        .filter_map(|(p, n)| match &n.kind {
            crate::pages::schema::NodeKind::Viz { config: cfg, .. } if cfg.viz == Viz::Custom => {
                Some((p, cfg))
            }
            _ => None,
        })
        .flat_map(|(p, l)| {
            [
                ("chart", l.chart.is_some()),
                ("tree", l.tree.is_some()),
                ("timeline", l.timeline.is_some()),
                ("spans", l.spans.is_some()),
                ("hierarchy", l.hierarchy.is_some()),
                ("walkthrough", l.walkthrough.is_some()),
                ("pager", l.pager.is_some()),
                ("graph", l.graph.is_some()),
                ("matrix", l.matrix.is_some()),
                ("steps", l.steps.is_some()),
                ("sections", l.sections.is_some()),
                ("hunks", l.hunks.is_some()),
                ("code", l.code.is_some()),
                ("diff", l.diff.is_some()),
                ("editor", l.editor.is_some()),
                ("terminal", l.terminal.is_some()),
            ]
            .into_iter()
            .filter(|(_, set)| *set)
            .map(|(block, _)| (p.origin.running.clone(), block))
        })
        .collect();
    for (path, block) in lookalikes {
        ext.warnings.push(
            Diagnostic::warning(
                "page.custom_viz_lookalike",
                format!("a custom viz that fills `{block}`: the kit's `{block}` viz may already cover it"),
            )
            .at(relative_to(&ext.path, &path), None)
            .fix("prefer the kit where it does"),
        );
    }
}

/// The empty stand-ins a check gives `ext`'s declared entities (P7.C6) and
/// the views of the shared models it declares: a dataset reading one
/// resolves before the first activation, and when a failed activation
/// rolled the models back, so one dataset's failure doesn't show as a
/// "names no dataset" on every dataset that reads a model.
fn entity_stubs(ext: &Extension) -> Vec<oxplow_db::datasets::EntityStub> {
    use oxplow_db::collector_store::StoredType;
    let entities =
        ext.collectors
            .iter()
            .flat_map(|c| &c.entities)
            .map(|e| oxplow_db::datasets::EntityStub {
                owner: ext.name.clone(),
                namespace: ext.namespace.clone(),
                name: e.name.clone(),
                view: e.view.clone(),
                columns: e
                    .columns
                    .iter()
                    .map(|c| (c.name.clone(), crate::collector_runner::stored(c.col_type)))
                    .collect(),
            });
    let models = ext
        .shared_models
        .models
        .iter()
        .flat_map(|m| oxplow_db::model_store::view_shapes(&m.decl))
        .map(|(view, shape)| oxplow_db::datasets::EntityStub {
            owner: ext.name.clone(),
            namespace: ext.namespace.clone(),
            name: view.clone(),
            view,
            columns: shape
                .into_iter()
                .map(|(name, ty)| {
                    let ty = match ty {
                        "INTEGER" => StoredType::Integer,
                        "REAL" => StoredType::Real,
                        _ => StoredType::Text,
                    };
                    (name, ty)
                })
                .collect(),
        });
    entities.chain(models).collect()
}

/// Dry-run a loaded extension's datasets, commands, advisories and viz nodes,
/// appending what's wrong to its `errors`. `root` names sources for an
/// unsynced view. What it declares but hasn't published — its collectors'
/// entities (empty), its datasets, the other enabled extensions' — is an
/// overlay of temp views every query reads through (P7.C6), so a fresh
/// extension checks clean before its first sync.
/// An extension version checked against a layer (P8.C2): its viz nodes, run
/// through its own datasets, and that overlay — the temp views its datasets
/// (and the other enabled extensions') compile to, published nowhere —
/// for whatever else reads this version (a review's row counts).
pub struct Prepared {
    pub pages: crate::pages::checks::PageChecks,
    pub overlay: Vec<oxplow_db::TempView>,
}

/// The temp views `ext`'s datasets compile to — beside the other enabled
/// extensions' — and what's wrong with them.
async fn dataset_overlay(
    layer: &crate::sql_gateway::SqlGateway,
    candidate: &candidates::CandidateCatalog,
) -> (Vec<oxplow_db::TempView>, Vec<Diagnostic>) {
    let datasets = candidate
        .extensions
        .iter()
        .filter(|ext| ext.enabled && !ext.datasets.is_empty())
        .map(|ext| ext.compiled_datasets(ext.default_configuration()))
        .collect();
    let stubs = candidate
        .extensions
        .iter()
        .filter(|ext| ext.enabled)
        .flat_map(entity_stubs)
        .collect();
    match layer.check_extension_datasets(datasets, stubs).await {
        Ok(checked) => {
            let target = &candidate.candidate().name;
            let errors = checked
                .errors
                .into_iter()
                .filter(|(owner, _)| candidate.dependents.contains(owner))
                .flat_map(|(owner, errors)| {
                    errors.into_iter().map(move |error| {
                        if &owner == target {
                            Diagnostic::error("dataset.invalid", error)
                        } else {
                            Diagnostic::error(
                                "dataset.consumer_invalid",
                                format!("consumer `{owner}`: {error}"),
                            )
                        }
                    })
                })
                .collect();
            (checked.views, errors)
        }
        Err(e) => (
            Vec::new(),
            vec![Diagnostic::error(
                "dataset.invalid",
                format!("datasets: {e}"),
            )],
        ),
    }
}

/// The temp views `draft`'s datasets (and the other enabled extensions')
/// compile to, read from `root`: what a draft page's queries read through,
/// published nowhere.
pub(crate) async fn draft_overlay(
    layer: &crate::sql_gateway::SqlGateway,
    catalog: &crate::extension::extension_catalog::ExtensionCatalog,
    root: &Path,
    draft: Extension,
) -> Vec<oxplow_db::TempView> {
    let candidate = catalog.candidate(root, draft);
    dataset_overlay(layer, &candidate).await.0
}

async fn read_side(
    layer: &crate::sql_gateway::SqlGateway,
    catalog: &crate::extension::extension_catalog::ExtensionCatalog,
    root: &Path,
    ext: &mut Extension,
) -> Prepared {
    let candidate = catalog.candidate(root, ext.clone());
    *ext = candidate.candidate().clone();
    let (overlay, _) = dataset_overlay(layer, &candidate).await;
    let pages = crate::pages::checks::dry_run_all(&layer.with_overlay(overlay.clone()), ext).await;
    Prepared { pages, overlay }
}

/// Check `ext` — its commands, components, datasets, advisories and viz nodes —
/// reading through its own datasets' overlay, and report what's wrong in
/// `ext.errors`. `read` gives the files of the version under check (a
/// component's page is linted as that version has it). Each side of a review prepares its own, so a viz renders
/// against its version's datasets, whichever are published.
async fn prepare(
    layer: &crate::sql_gateway::SqlGateway,
    catalog: &crate::extension::extension_catalog::ExtensionCatalog,
    root: &Path,
    ext: &mut Extension,
    read: &(dyn Fn(&str) -> Option<String> + Sync),
    commands: Option<CommandSchemas<'_>>,
) -> Prepared {
    let candidate = catalog.candidate(root, ext.clone());
    *ext = candidate.candidate().clone();
    check_components(ext, read, commands);
    check_action_fields(ext, commands);
    let (overlay, errors) = dataset_overlay(layer, &candidate).await;
    ext.errors.extend(errors);
    let layer = &layer.with_overlay(overlay.clone());
    crate::extension::extension_commands::check_extension_commands(layer, ext, commands).await;
    for a in ext.advisories.clone() {
        // A check reads no stored settings: the declared defaults.
        let query = match oxplow_db::datasets::substitute_config(
            &a.query,
            ext.default_configuration().as_ref(),
        ) {
            Ok(query) => query,
            Err(e) => {
                ext.errors.push(
                    Diagnostic::error(
                        "advisory.invalid_query",
                        format!(
                            "advisory {}: {}",
                            a.id,
                            e.to_string().replacen("invalid value: ", "", 1)
                        ),
                    )
                    .at("extension.yaml", None)
                    .contribution(format!("{}/{}", ext.namespace, a.id)),
                );
                continue;
            }
        };
        let run = layer
            .run(
                oxplow_db::SqlQuery::new(&query)
                    .named(
                        crate::advisories::PARAMS
                            .iter()
                            .map(|p| (p.to_string(), SqlCell::Null(())))
                            .collect(),
                    )
                    .limit(None),
            )
            .await;
        match run {
            Err(e) => ext.errors.push(
                Diagnostic::error(
                    "advisory.invalid_query",
                    format!(
                        "advisory {}: {}",
                        a.id,
                        e.to_string().replacen("invalid value: ", "", 1)
                    ),
                )
                .at("extension.yaml", None)
                .contribution(format!("{}/{}", ext.namespace, a.id)),
            ),
            Ok(r) => {
                let mut need = vec!["message"];
                if a.once_per == AdvisoryOncePer::Row {
                    need.push("key");
                }
                for col in need {
                    if !r.columns.iter().any(|c| c == col) {
                        ext.errors.push(
                            Diagnostic::error(
                                "advisory.missing_column",
                                format!(
                                    "advisory {}: the query must return a `{col}` column (columns: {})",
                                    a.id,
                                    r.columns.join(", ")
                                ),
                            )
                            .at("extension.yaml", None)
                            .contribution(format!("{}/{}", ext.namespace, a.id)),
                        );
                    }
                }
            }
        }
    }
    check_contexts(layer, ext).await;
    check_collector_inputs(layer, ext, read).await;
    let pages = crate::pages::checks::dry_run_all(layer, ext).await;
    // Another extension's page files a reference reads, dry-run once each.
    let mut foreign: BTreeMap<String, crate::pages::checks::LoaderChecks> = BTreeMap::new();
    for page in ext.page_files.clone() {
        let Some(loaders) = pages.get(&page.slug) else {
            continue;
        };
        for (name, result) in loaders {
            if let Err(e) = result {
                ext.errors.push(
                    Diagnostic::error("page.loader_failed", format!("loader `{name}`: {e}"))
                        .at(relative_to(&ext.path, &page.origin.running), None),
                );
            }
        }
        // A whole-page action reads the first loader's row.
        if let Some(Ok(first)) = page.first_loader().and_then(|l| loaders.get(&l.name)) {
            for problem in action_column_problems(&page.actions, &first.columns) {
                ext.errors.push(
                    Diagnostic::error("page.action_column", format!("page {problem}"))
                        .at(relative_to(&ext.path, &page.origin.running), None),
                );
            }
        }
        // A page's `label` reads the same first row.
        if let Some(Ok(first)) = page.first_loader().and_then(|l| loaders.get(&l.name)) {
            if let Ok(refs) = label_refs(page.label.as_deref()) {
                for (_, column) in refs.iter().filter(|(from, _)| *from == LabelFrom::Row) {
                    if !first.columns.contains(column) {
                        ext.warnings.push(
                            Diagnostic::warning(
                                "page.label_column",
                                format!(
                                    "`label` names `{{{{row.{column}}}}}`, which the first loader \
                                     `{}` doesn't return (columns: {})",
                                    page.first_loader()
                                        .map(|l| l.name.as_str())
                                        .unwrap_or_default(),
                                    first.columns.join(", ")
                                ),
                            )
                            .fix(
                                "have the first loader return that column: a loader reads only \
                                 the ones declared before it, so the label's loader cannot move",
                            )
                            .at(relative_to(&ext.path, &page.origin.running), None),
                        );
                    }
                }
            }
        }
        for entry in &page.see_also {
            let crate::pages::schema::SeeAlsoDecl::Rows { from } = entry else {
                continue;
            };
            if let Some(Ok(result)) = loaders.get(from) {
                for col in ["title", "uri"] {
                    if !result.columns.iter().any(|c| c == col) {
                        ext.errors.push(
                            Diagnostic::error(
                                "page.see_also_column",
                                format!(
                                    "see_also `from: {from}`: the loader must return a `{col}` column (columns: {})",
                                    result.columns.join(", ")
                                ),
                            )
                            .at(relative_to(&ext.path, &page.origin.running), None),
                        );
                    }
                }
            }
        }
        for (node, viz, result) in crate::pages::checks::viz_nodes(&page, loaders) {
            let Ok(result) = result else { continue };
            for problem in viz_column_problems(viz, &result.columns) {
                ext.errors.push(
                    Diagnostic::error("page.viz_column", format!("node `{node}`: {problem}"))
                        .at(relative_to(&ext.path, &page.origin.running), None),
                );
            }
        }
        // A reference that reads rows of a shape gets them: an option
        // list's `value` and `label`, a field's sub-fields' `name`, `title`
        // and `kind` (`pages::refs::Shape`), from the target's dry run.
        let text = read(&page.file());
        for (site, target) in crate::pages::refs::refs(&page) {
            let shape = site.shape();
            if shape == crate::pages::refs::Shape::None {
                continue;
            }
            let (id, loader) = crate::pages::refs::split(&target);
            let Some((_, slug)) = id.split_once('/') else {
                continue;
            };
            let columns = if let Some(target_page) = ext.page_files.iter().find(|p| p.id == id) {
                let name = loader
                    .map(str::to_string)
                    .or_else(|| target_page.default_loader().map(|l| l.name.clone()));
                name.and_then(|n| pages.get(slug).and_then(|l| l.get(&n).cloned()))
            } else {
                let Ok(target_page) = catalog.find_page(root, id) else {
                    continue;
                };
                let name = loader
                    .map(str::to_string)
                    .or_else(|| target_page.default_loader().map(|l| l.name.clone()));
                if !foreign.contains_key(id) {
                    let checks = crate::pages::checks::dry_run(layer, &target_page).await;
                    foreign.insert(id.to_string(), checks);
                }
                name.and_then(|n| foreign.get(id).and_then(|l| l.get(&n).cloned()))
            };
            let Some(Ok(result)) = columns else {
                continue;
            };
            if let Some(why) = shape.problem(&result.columns) {
                let line = match &site {
                    crate::pages::refs::RefSite::OptionsFrom { param } => text
                        .as_deref()
                        .and_then(|t| entry_line(t, "params", "name", param)),
                    _ => None,
                };
                ext.errors.push(
                    Diagnostic::error(
                        "page.ref_shape",
                        format!("{} names `{target}`: {why}", site.what()),
                    )
                    .at(relative_to(&ext.path, &page.origin.running), line),
                );
            }
        }
    }
    Prepared { pages, overlay }
}

/// Dry-run each agent context's query with its params NULL and the
/// declared configuration defaults: it must run and return a `text`
/// column.
async fn check_contexts(layer: &crate::sql_gateway::SqlGateway, ext: &mut Extension) {
    for c in ext.contexts.clone() {
        let problem = |code: &str, message: String| {
            Diagnostic::error(code, format!("context `{}`: {message}", c.id))
                .at("extension.yaml", None)
                .contribution(format!("{}/{}", ext.namespace, c.id))
        };
        let shown = |e: &dyn std::fmt::Display| e.to_string().replacen("invalid value: ", "", 1);
        let query = match oxplow_db::datasets::substitute_config(
            &c.query,
            ext.default_configuration().as_ref(),
        ) {
            Ok(query) => query,
            Err(e) => {
                ext.errors.push(problem("context.invalid_query", shown(&e)));
                continue;
            }
        };
        let run = layer
            .run(
                oxplow_db::SqlQuery::new(&query)
                    .named(
                        agent_contexts::PARAMS
                            .iter()
                            .map(|p| (p.to_string(), SqlCell::Null(())))
                            .collect(),
                    )
                    .limit(Some(1)),
            )
            .await;
        match run {
            Err(e) => ext.errors.push(problem("context.invalid_query", shown(&e))),
            Ok(r)
                if !r
                    .columns
                    .iter()
                    .any(|col| col == agent_contexts::TEXT_COLUMN) =>
            {
                ext.errors.push(problem(
                    "context.missing_column",
                    format!(
                        "the query must return a `{}` column (columns: {})",
                        agent_contexts::TEXT_COLUMN,
                        r.columns.join(", ")
                    ),
                ))
            }
            Ok(_) => {}
        }
    }
}

/// A collector's `input` query reads published views only: a physical table
/// is no part of the contract an extension reads through, and the read refuses
/// it. Named at its collector's line in `extension.yaml`.
async fn check_collector_inputs(
    layer: &crate::sql_gateway::SqlGateway,
    ext: &mut Extension,
    read: &(dyn Fn(&str) -> Option<String> + Sync),
) {
    let manifest = read("extension.yaml").unwrap_or_default();
    for c in ext.collectors.clone() {
        let Some(input) = &c.input else { continue };
        let line = manifest_v2::entry_line(&manifest, "collectors", "id", &c.id);
        let problem = match oxplow_db::datasets::substitute_config(
            &input.sql,
            ext.default_configuration().as_ref(),
        ) {
            Err(e) => Some(e.to_string().replacen("invalid value: ", "", 1)),
            Ok(sql) => match layer.check(&sql).await {
                Err(e) => Some(e.to_string().replacen("invalid value: ", "", 1)),
                Ok(reads) => {
                    let tables: Vec<&String> = reads
                        .tables
                        .iter()
                        .filter(|t| !t.starts_with("temp."))
                        .collect();
                    (!tables.is_empty()).then(|| {
                        format!(
                            "reads {tables:?}, which {} not published datasets — fix: read the `v_` views (`oxplow_catalog` lists them)",
                            if tables.len() == 1 { "is" } else { "are" }
                        )
                    })
                }
            },
        };
        if let Some(problem) = problem {
            ext.errors.push(
                manifest_v2::at(
                    "collector.invalid_input",
                    "extension.yaml",
                    line,
                    format!("collector `{}` input: {problem}", c.id),
                )
                .contribution(format!("{}/{}", ext.namespace, c.id)),
            );
        }
    }
}

/// What actions name that the result they read lacks: a `when`, an `open`
/// column, a row placeholder.
fn action_column_problems(
    actions: &[crate::pages::spec::PageAction],
    cols: &[String],
) -> Vec<String> {
    let mut problems: Vec<String> = Vec::new();
    for a in actions {
        if let Some(current) = a.current.as_ref().filter(|c| !cols.contains(c)) {
            problems.push(format!(
                "action `{}` reads its row's option from `current: {current}`, which isn't in \
                     the query result (columns: {})",
                a.id,
                cols.join(", ")
            ));
        }
        if let Some(when) = a.when.as_ref().filter(|w| !cols.contains(w)) {
            problems.push(format!(
                "action `{}` is offered `when: {when}`, which isn't in the \
                     query result (columns: {})",
                a.id,
                cols.join(", ")
            ));
        }
        if let Some(about) = a.about.as_ref().filter(|c| !cols.contains(c)) {
            problems.push(format!(
                "action `{}` is `about: {about}`, which isn't in the \
                     query result (columns: {})",
                a.id,
                cols.join(", ")
            ));
        }
        if let Some(open) = a.open.as_ref().filter(|o| !cols.contains(o)) {
            problems.push(format!(
                "action `{}` opens `{open}`, which isn't in the \
                     query result (columns: {})",
                a.id,
                cols.join(", ")
            ));
        }
        for (scope, name) in action_templates(&a.input) {
            // A drop's neighbours and its order are rows of the
            // same result.
            let a_row = matches!(
                scope.as_str(),
                "row" | "before" | "after" | "onto" | "order"
            );
            if a_row && !cols.contains(&name) {
                problems.push(format!(
                    "action `{}` uses `{{{{{scope}.{name}}}}}`, which isn't in \
                         the query result (columns: {})",
                    a.id,
                    cols.join(", ")
                ));
            }
        }
    }
    problems
}

/// What a viz names that its loader's columns lack: a role block's
/// column, an action's `when` or row placeholder, a column's key, unit,
/// icon, tone or link column.
fn viz_column_problems(cfg: &VizConfig, cols: &[String]) -> Vec<String> {
    let mut problems: Vec<String> = Vec::new();
    for (block, k) in cfg.role_columns() {
        if !cols.contains(k) {
            problems.push(format!(
                "{block} column `{k}` isn't in the query result (columns: {})",
                cols.join(", ")
            ));
        }
    }
    problems.extend(action_column_problems(&cfg.actions, cols));
    for c in &cfg.columns {
        let mut keys = vec![&c.key];
        keys.extend(c.unit.iter());
        keys.extend(c.icon.iter());
        keys.extend(c.tone.iter());
        keys.extend(c.badges.iter());
        keys.extend(c.parents.iter());
        if let Some(link) = c.link.as_ref() {
            keys.extend(link.from.iter());
            keys.extend(link.line.iter());
            keys.extend(link.base.iter());
            keys.extend(link.head.iter());
        }
        for k in keys {
            if !cols.contains(k) {
                problems.push(format!(
                    "column `{k}` isn't in the query result (columns: {})",
                    cols.join(", ")
                ));
            }
        }
    }
    problems
}

/// A lowercase letter, then lowercase letters, digits and single dashes —
/// safe as a folder name, a page-id prefix and (dashes as underscores) a
/// command namespace.
pub fn is_valid_name(name: &str) -> bool {
    oxplow_domain::contribution::valid_extension_name(name)
}

/// A viz slug from a title: lowercase letters and digits, runs of
/// anything else one dash.
pub fn slug_of(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "viz".into()
    } else {
        out
    }
}

/// The source folder of extension `name` in the checkout at `root` (where
/// `project`'s settings say it is), if oxplow may write viz files into it:
/// a valid name, not a bundled extension. The one check every writer of an
/// extension's files (a page save, `extension.deploy`) runs first, so a
/// path or a reserved name never reaches the filesystem.
pub fn writable_extension_dir(
    root: &Path,
    project: &Layout,
    name: &str,
) -> Result<PathBuf, DomainError> {
    if !is_valid_name(name) {
        return Err(DomainError::Invalid(format!(
            "extension name `{name}` must start with a letter and be lowercase letters, digits and single dashes"
        )));
    }
    if crate::bundled_extensions::is_reserved(name) {
        return Err(DomainError::Invalid(format!(
            "`{name}` is a bundled extension (read-only); save to another extension"
        )));
    }
    Ok(oxplow_config::extension_settings(project).source(root, name))
}

/// What a scaffolded `extension.yaml` says. One template for
/// `oxplow extension new` and `extension.deploy`, so every new extension starts
/// with an intent and passes `check`.
pub struct ManifestScaffold<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub purpose: &'a str,
    /// The thread or request ref that asked for it, when known.
    pub origin: Option<&'a str>,
    pub example_name: &'a str,
    /// YAML flow text for the example's input (`{ page: demo }`).
    pub example_input: &'a str,
    pub example_expect: &'a str,
}

/// A v2 manifest with an `intent` and one example, naming its schema on the
/// first line.
pub fn scaffold_manifest(m: &ManifestScaffold<'_>) -> String {
    let quote = |s: &str| {
        serde_yaml::to_string(s)
            .expect("string serializes")
            .trim_end()
            .to_string()
    };
    format!(
        "{modeline}manifest: 2\nname: {name}\ndescription: {description}\nintent:\n  purpose: {purpose}\n  origin: {origin}\n  examples:\n    - name: {example_name}\n      input: {input}\n      expect: {expect}\n",
        modeline = schema::modeline(schema::MANIFEST_SCHEMA_URL),
        name = m.name,
        description = quote(m.description),
        purpose = quote(m.purpose),
        origin = m.origin.unwrap_or("null"),
        example_name = m.example_name,
        input = m.example_input,
        expect = quote(m.example_expect),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_missing_page_named_by_extension_name_says_the_namespace() {
        let exts = [("oxplow-custom", "oxplow_custom"), ("review", "review")];
        let msg = no_page_message("oxplow-custom/x", exts);
        assert!(msg.contains("`oxplow_custom/x`"), "{msg}");
        assert!(msg.contains("namespace"), "{msg}");
        let plain = no_page_message("review/x", exts);
        assert!(!plain.contains("probably"), "{plain}");
        assert!(plain.contains("no page `review/x`"), "{plain}");
        assert!(no_page_message("nope", exts).contains("no page `nope`"));
    }

    /// A `lanes` column's `parents`, a column's `badges` and a `reveal`
    /// column must be in the loader's result, as any column a viz names.
    #[test]
    fn a_lanes_columns_parents_badges_and_reveal_are_result_columns() {
        let page = crate::pages::schema::parse_page(
            "acme",
            "acme",
            "p",
            "pages/p.yaml",
            "title: T\nloaders:\n  q: { rows: [{ id: a }] }\nview:\n  viz: table\n  from: q\n  reveal: shown\n  columns:\n    - { key: id, format: lanes, parents: parents, badges: refs }\n",
            crate::pages::schema::PageKind::Page,
        )
        .unwrap();
        let crate::pages::schema::NodeKind::Viz { config, .. } = &page.view.kind else {
            panic!("a viz");
        };
        let problems = viz_column_problems(config, &["id".to_string()]);
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with("column `parents` isn't in the query result")),
            "{problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with("column `refs` isn't in the query result")),
            "{problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with("reveal column `shown` isn't in the query result")),
            "{problems:?}"
        );
    }

    /// A Settings category id is one namespace's: the first by name keeps
    /// it; a later one's declaration of it is dropped, with a load error.
    #[test]
    fn a_category_id_is_one_namespaces() {
        let with_notes = |name: &str| {
            let mut e = empty_extension(name, "", "project");
            e.configuration = Some(config_schema::ConfigurationFile {
                version: 1,
                schema: serde_json::json!({"type":"object","properties":{}}),
                categories: [(
                    "notes".to_owned(),
                    config_schema::CategoryDeclaration {
                        title: format!("{name} notes"),
                        description: String::new(),
                        order: 0,
                    },
                )]
                .into(),
            });
            e
        };
        let mut extensions = vec![with_notes("zeta"), with_notes("alpha")];
        share_configuration(&mut extensions);
        let alpha = extensions.iter().find(|e| e.name == "alpha").unwrap();
        let zeta = extensions.iter().find(|e| e.name == "zeta").unwrap();
        assert!(alpha
            .configuration
            .as_ref()
            .unwrap()
            .categories
            .contains_key("notes"));
        assert!(!zeta
            .configuration
            .as_ref()
            .unwrap()
            .categories
            .contains_key("notes"));
        assert!(
            zeta.errors.iter().any(|d| d.message.contains("`notes`")),
            "{:?}",
            zeta.errors
        );
    }
    /// An undeclared type in an extension's own namespace is no type,
    /// except in `oxplow`, which everything oxplow ships shares: there it
    /// is a sibling's, known when that one is here.
    #[test]
    fn a_type_in_the_shared_oxplow_namespace_is_a_siblings() {
        use super::{subscribes, Subscribes};
        assert_eq!(subscribes("acme", &[], "acme.closed"), Subscribes::Unknown);
        assert_eq!(subscribes("acme", &[], "other.closed"), Subscribes::Foreign);
        assert_eq!(
            subscribes("oxplow", &[], "oxplow.tasks.finished_cleared"),
            Subscribes::Foreign
        );
        assert_eq!(
            subscribes("oxplow", &[], "thread.nope"),
            Subscribes::Unknown
        );
    }

    /// An extension's errors as the lines a person reads, one per line.
    fn shown_errors(ext: &Extension) -> String {
        ext.errors
            .iter()
            .map(|e| ext.shown(e))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Whether the line a diagnostic reads as (its file relative to the
    /// extension's folder, then its message and fix) holds `text`.
    trait Says {
        fn contains(&self, text: &str) -> bool;
    }

    impl Says for Diagnostic {
        fn contains(&self, text: &str) -> bool {
            self.render("").contains(text)
        }
    }

    /// A malformed list entry is reported on its own line — the shape
    /// error too, which has no name to find it by — in every list block.
    #[test]
    fn a_broken_list_entry_is_an_error_at_its_own_line() {
        for (block, says) in [
            ("commands:\n  - name: a.b\n    summary: S.\n    entry: h.star\n  - name: c.d\n    bogus: 1\n", "command"),
            ("effects:\n  - id: a\n    summary: S.\n    on: [thread.closed]\n    entry: e.star\n  - id: b\n    bogus: 1\n", "effect"),
            ("collectors:\n  - id: a\n    runtime: starlark\n    entry: c.star\n  - id: b\n    bogus: 1\n", "collector"),
            ("skills:\n  - name: a\n    file: a.md\n  - name: b\n    bogus: 1\n", "skill"),
            ("implementations:\n  - id: a\n    capability: snapshots\n  - id: b\n    bogus: 1\n", "implementation"),
        ] {
            let d = tempfile::tempdir().unwrap();
            let manifest = format!("manifest: 2\nname: x\nintent:\n  purpose: p\n{block}");
            let second = manifest
                .lines()
                .position(|l| l.contains("bogus"))
                .expect("a broken entry")
                // Its `- ` line is the one before.
                ;
            std::fs::create_dir_all(d.path().join(".oxplow/extensions/x")).unwrap();
            std::fs::write(d.path().join(".oxplow/extensions/x/extension.yaml"), &manifest).unwrap();
            let ext = load_extensions(d.path())
                .into_iter()
                .find(|e| e.name == "x")
                .unwrap();
            let errors = shown_errors(&ext);
            assert!(
                errors.contains(&format!("extension.yaml:{second}:")) && errors.contains("bogus"),
                "{says}: want line {second}\n{errors}"
            );
        }
    }

    /// A broken entry inside the manifest's own nested lists — a slot, an
    /// intent example — is that entry's error: the rest of the extension
    /// still loads.
    #[test]
    fn a_broken_nested_entry_doesnt_sink_the_manifest() {
        let d = tempfile::tempdir().unwrap();
        let manifest = "manifest: 2\nname: x\nintent:\n  purpose: p\n  examples:\n    - { name: a }\n    - { name: b, bogus: 1 }\nui:\n  mounts:\n    - { page: l, at: diff.file.header, bogus: 1 }\nskills:\n  - name: s\n    file: s.md\n";
        std::fs::create_dir_all(d.path().join(".oxplow/extensions/x")).unwrap();
        std::fs::write(
            d.path().join(".oxplow/extensions/x/extension.yaml"),
            manifest,
        )
        .unwrap();
        std::fs::write(
            d.path().join(".oxplow/extensions/x/s.md"),
            "---\nname: s\ndescription: S.\n---\n# s\n",
        )
        .unwrap();
        let ext = load_extensions(d.path())
            .into_iter()
            .find(|e| e.name == "x")
            .unwrap();
        let errors = shown_errors(&ext);
        assert!(
            errors.contains("extension.yaml:7:") && errors.contains("bogus"),
            "{errors}"
        );
        assert!(errors.contains("extension.yaml:10:"), "{errors}");
        assert_eq!(ext.skills.len(), 1, "{errors}");
        assert_eq!(
            ext.intent.as_ref().map(|i| i.examples.len()),
            Some(1),
            "the good example stays"
        );
    }

    /// The user guide's hand-written extension loads as written, page and
    /// all: following it never makes a dead extension.
    #[test]
    fn the_guides_hand_written_extension_loads() {
        let guide = include_str!("../../../../docs/guide/pages.md");
        let section = &guide[guide.find("## Writing one by hand").expect("the section")..];
        let blocks: Vec<&str> = section
            .split("```yaml\n")
            .skip(1)
            .take(2)
            .map(|b| b.split("```").next().unwrap())
            .collect();
        let d = tempfile::tempdir().unwrap();
        for block in blocks {
            let path = block
                .lines()
                .next()
                .unwrap()
                .trim_start_matches("# ")
                .trim();
            let file = d.path().join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, block).unwrap();
        }
        let ext = load_extensions(d.path())
            .into_iter()
            .find(|e| e.name == "review")
            .expect("it loads");
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        assert!(ext.page_files.iter().any(|p| p.slug == "blocked"));
    }

    /// An action's placeholders are read by the domain's one
    /// tokenizer (`oxplow_domain::template`), a stray opener included.
    #[test]
    fn action_templates_read_the_one_tokenizer() {
        assert_eq!(
            action_templates(&serde_json::json!({ "t": ["{{param.x}}", "{{{{row.a}}"] })),
            vec![
                ("param".to_string(), "x".to_string()),
                ("{{row".to_string(), "a".to_string())
            ]
        );
    }
    use super::*;
    use crate::pages::spec::{FormField, FormFieldSpec, PageParam};
    use oxplow_db::Database;
    use std::fs;

    fn cat() -> crate::extension::extension_catalog::ExtensionCatalog {
        crate::extension::extension_catalog::ExtensionCatalog::with_state_in_checkout()
    }

    fn write(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    /// A shipped oxplow runs the copy of its own extensions built into it:
    /// a project folder with a shipped name loads nothing in its place and
    /// says it is ignored (settings with nothing from source, as a release
    /// build's always are). Each name is one entry, so a lookup by name
    /// needs no tie-break. A dev build runs that folder as the source.
    #[test]
    fn a_project_folder_stands_in_for_a_shipped_extension_only_in_a_dev_build() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/oxplow-bundled/extension.yaml",
            "manifest: 2\nname: oxplow-bundled\nintent:\n  purpose: p\n",
        );
        let released = oxplow_config::ExtensionSettings {
            from_source: Default::default(),
            ..oxplow_config::extension_settings(&oxplow_config::layout::Layout::in_checkout(
                dir.path(),
            ))
        };
        let all = load_sources_with_settings(
            dir.path(),
            &oxplow_config::layout::Layout::in_checkout(dir.path()),
            released,
        );
        let named: Vec<&Extension> = all.iter().filter(|e| e.name == "oxplow-bundled").collect();
        assert_eq!(named.len(), 1, "{named:#?}");
        let ext = named[0];
        assert!(
            matches!(ext.deployment, Deployment::Shipped { .. }),
            "{:?}",
            ext.deployment
        );
        assert!(
            ext.warnings
                .iter()
                .any(|w| w.contains(".oxplow/extensions/oxplow-bundled")
                    && w.contains("ships with oxplow")),
            "{:?}",
            ext.warnings
        );
        assert_eq!(
            owner(&all, "oxplow-bundled").map(|e| &e.deployment),
            Some(&ext.deployment)
        );

        let preview = source_or_shipped(
            &oxplow_config::layout::Layout::in_checkout(dir.path()),
            dir.path(),
            "oxplow-bundled",
        );
        let dev = load_extensions(dir.path());
        let named: Vec<&Extension> = dev.iter().filter(|e| e.name == "oxplow-bundled").collect();
        assert_eq!(named.len(), 1, "{named:#?}");
        if cfg!(debug_assertions) {
            assert_eq!(named[0].deployment, Deployment::Source);
            assert_eq!(preview, ".oxplow/extensions/oxplow-bundled");
        } else {
            assert!(matches!(named[0].deployment, Deployment::Shipped { .. }));
            assert!(!preview.starts_with(".oxplow/extensions"), "{preview}");
        }
    }

    /// `when` names a column a row action is offered on; it means nothing
    /// without `row: true`.
    #[test]
    fn when_needs_a_row_action() {
        let parse = |action: &str| {
            parse_actions(
                vec![serde_yaml::from_str(action).unwrap()],
                &[],
                false,
                false,
            )
        };
        assert!(parse("{ id: a, label: A, command: x.y.z, row: true, when: open }").is_ok());
        let err = parse("{ id: a, label: A, command: x.y.z, when: open }").unwrap_err();
        assert!(err.contains("`when` is for a row action"), "{err}");
    }

    /// `all: true` is a whole-viz action over every row the viz shows (a
    /// Clear): the app offers it only while there are rows. A row, group,
    /// drag or edit action acts on one row, so it can't be `all`.
    #[test]
    fn all_is_a_whole_viz_action_over_the_rows() {
        let parse = |action: &str| {
            parse_actions(
                vec![serde_yaml::from_str(action).unwrap()],
                &[],
                true,
                false,
            )
        };
        let ok = parse("{ id: clear, label: Clear, command: x.y.z, all: true }").unwrap();
        assert!(ok[0].all && !ok[0].row && !ok[0].one_row);
        assert!(!parse("{ id: a, label: A, command: x.y.z }").unwrap()[0].all);
        for action in [
            "{ id: a, label: A, command: x.y.z, all: true, row: true }",
            "{ id: a, label: A, command: x.y.z, all: true, group: x }",
            "{ id: a, label: A, command: x.y.z, all: true, drag: true }",
            "{ id: a, label: A, command: x.y.z, all: true, edit: true }",
        ] {
            let err = parse(action).unwrap_err();
            assert!(
                err.contains("`all` is for a whole-viz action"),
                "{action}: {err}"
            );
        }
    }

    /// `options_from` makes a row action one entry per option: it binds
    /// `{{option.value}}` or `{{option.label}}`, and nothing else names
    /// `option`; `current` needs options.
    #[test]
    fn an_action_with_options_is_a_row_action_that_binds_the_option() {
        let parse = |action: &str| {
            parse_actions(
                vec![serde_yaml::from_str(action).unwrap()],
                &[],
                false,
                false,
            )
        };
        let ok = parse(
            "{ id: m, label: Mark, command: x.y.z, row: true, options_from: stages, current: stage, input: { to: '{{option.value}}', why: '{{option.label}}' } }",
        )
        .unwrap();
        assert_eq!(ok[0].options_from.as_deref(), Some("stages"));
        assert_eq!(ok[0].current.as_deref(), Some("stage"));
        for (action, says) in [
            ("{ id: m, label: M, command: x.y.z, options_from: s, input: { to: '{{option.value}}' } }", "`options_from` is for a row action"),
            ("{ id: m, label: M, command: x.y.z, row: true, drag: true, options_from: s, input: { to: '{{option.value}}' } }", "`options_from` is for a row action"),
            ("{ id: m, label: M, command: x.y.z, row: true, options_from: s, input: { to: done } }", "use `{{option.value}}`"),
            ("{ id: m, label: M, command: x.y.z, row: true, options_from: s, input: { to: '{{option.id}}' } }", "isn't `{{option.value}}`"),
            ("{ id: m, label: M, command: x.y.z, row: true, input: { to: '{{option.value}}' } }", "needs `options_from`"),
            ("{ id: m, label: M, command: x.y.z, row: true, current: stage, input: { to: x } }", "needs `options_from`"),
            ("{ id: m, label: M, command: x.y.z, row: true, key: m, options_from: s, input: { to: '{{option.value}}' } }", "a `key` can't run it"),
        ] {
            let err = parse(action).unwrap_err();
            assert!(err.contains(says), "{action}: {err}");
        }
    }

    /// A viz that holds one row (detail, form, markdown) — and a page's
    /// own actions, over its first loader's row — lets an action that isn't
    /// a row action name `when` and `{{row.*}}`: that one row. Derived at
    /// load as `one_row`, not declared; any other viz refuses both.
    #[test]
    fn an_action_over_one_row_may_name_when_and_the_row() {
        let parse = |action: &str, holds_one_row: bool| {
            parse_actions(
                vec![serde_yaml::from_str(action).unwrap()],
                &[],
                false,
                holds_one_row,
            )
        };
        let named =
            "{ id: a, label: A, command: x.y.z, when: open, input: { t: '{{row.title}}' } }";
        let ok = parse(named, true).unwrap();
        assert!(ok[0].one_row && !ok[0].row);
        let plain = parse("{ id: a, label: A, command: x.y.z }", true).unwrap();
        assert!(!plain[0].one_row, "naming neither is an ordinary button");
        let only_when = parse("{ id: a, label: A, command: x.y.z, when: open }", true).unwrap();
        assert!(only_when[0].one_row);
        let err = parse(named, false).unwrap_err();
        assert!(err.contains("holds one row"), "{err}");
        // A row action stays what it was, on any viz.
        let row = parse(
            "{ id: a, label: A, command: x.y.z, row: true, when: open }",
            false,
        )
        .unwrap();
        assert!(row[0].row && !row[0].one_row);
    }

    /// `primary` marks a row action a click on the row (and Enter) runs: it
    /// is a row action.
    #[test]
    fn primary_is_the_one_row_action_a_click_runs() {
        let parse = |actions: &[&str]| {
            parse_actions(
                actions
                    .iter()
                    .map(|a| serde_yaml::from_str(a).unwrap())
                    .collect(),
                &[],
                false,
                false,
            )
        };
        let ok = parse(&["{ id: a, label: A, command: x.y.z, row: true, primary: true }"]).unwrap();
        assert!(ok[0].primary);
        let err = parse(&["{ id: a, label: A, command: x.y.z, primary: true }"]).unwrap_err();
        assert!(err.contains("`primary` is for a row action"), "{err}");
    }

    /// `also` puts other actions of the viz in a form action's form, as
    /// buttons beside its own (a Remove in an Edit form): they run on the
    /// form's row, and are shown only there (`in_form`). Each must be an
    /// action of the viz that runs at once, a row action when the form is
    /// one, and in one form only.
    #[test]
    fn also_puts_actions_in_a_forms_footer_and_only_there() {
        let parse = |actions: &[&str]| {
            parse_actions(
                actions
                    .iter()
                    .map(|a| serde_yaml::from_str(a).unwrap())
                    .collect(),
                &[],
                false,
                false,
            )
        };
        let edit =
            "{ id: edit, label: Edit…, command: x.y.set, row: true, form: true, also: [remove] }";
        let remove = "{ id: remove, label: Remove, command: x.y.remove, row: true }";
        let ok = parse(&[edit, remove]).unwrap();
        assert_eq!(ok[0].also, vec!["remove".to_string()]);
        assert_eq!(ok[0].in_form, None);
        assert_eq!(ok[1].in_form.as_deref(), Some("edit"));
        for (actions, why) in [
            (vec![edit], "names `remove`, which isn't an action of this viz"),
            (vec!["{ id: edit, label: Edit, command: x.y.set, row: true, also: [remove] }", remove], "`also` is for a form action"),
            (vec![edit, "{ id: remove, label: Remove, command: x.y.remove }"], "a row action's form shows row actions"),
            (vec![edit, "{ id: remove, label: Remove…, command: x.y.remove, row: true, form: true }"], "runs at once"),
            (vec!["{ id: edit, label: Edit…, command: x.y.set, row: true, form: true, also: [edit] }"], "names itself"),
            (vec![edit, "{ id: other, label: Other…, command: x.y.set, row: true, form: true, also: [remove] }", remove], "already in `edit`'s form"),
        ] {
            let err = parse(&actions).unwrap_err();
            assert!(err.contains(why), "{actions:?}: {err}");
        }
    }

    /// `submit` names a form's button when the action's label is the wrong
    /// verb for it (an Edit… saves): only on a form action, never blank.
    #[test]
    fn submit_names_a_forms_button_only_on_a_form_action() {
        let parse =
            |a: &str| parse_actions(vec![serde_yaml::from_str(a).unwrap()], &[], false, false);
        let ok =
            parse("{ id: e, label: Edit…, command: x.y.z, row: true, form: true, submit: Save }")
                .unwrap();
        assert_eq!(ok[0].submit.as_deref(), Some("Save"));
        for (action, why) in [
            (
                "{ id: e, label: Edit, command: x.y.z, row: true, submit: Save }",
                "`submit` is for a form action",
            ),
            (
                "{ id: e, label: Edit…, command: x.y.z, row: true, form: true, submit: ' ' }",
                "`submit` is blank",
            ),
        ] {
            let err = parse(action).unwrap_err();
            assert!(err.contains(why), "{action}: {err}");
        }
    }

    /// A choice source's `params` bind like the form's input: `{{row.*}}`
    /// only on an action that has a row; a page action's form binds
    /// `{{param.*}}`.
    #[test]
    fn a_choice_sources_params_bind_the_row_only_on_a_row_action() {
        let parse =
            |a: &str| parse_actions(vec![serde_yaml::from_str(a).unwrap()], &[], false, false);
        let ok = parse("{ id: a, label: A…, command: x.y.z, row: true, form: true, choices: { m: { from: e/p#m, params: { p: '{{row.id}}' }, open: true } } }").unwrap();
        assert!(ok[0].choices["m"].open());
        let err = parse("{ id: a, label: A…, command: x.y.z, form: true, choices: { m: { from: e/p#m, params: { p: '{{row.id}}' } } } }").unwrap_err();
        assert!(
            err.contains("bind `{{row.id}}`, but the action has no row"),
            "{err}"
        );
    }

    /// `prominent` keeps a page action a button in the page's nav bar
    /// instead of its ☰ menu; several may be. A row, group or edit action
    /// isn't in the nav bar, so it can't be.
    #[test]
    fn prominent_keeps_page_actions_in_the_bar() {
        // Over a grouped viz, so a group action is declared as it may be.
        let parse = |actions: &[&str]| {
            parse_actions(
                actions
                    .iter()
                    .map(|a| serde_yaml::from_str(a).unwrap())
                    .collect(),
                &[],
                true,
                false,
            )
        };
        let ok = parse(&[
            "{ id: a, label: A, command: x.y.z, prominent: true }",
            "{ id: b, label: B, command: x.y.z, prominent: true }",
            "{ id: c, label: C, command: x.y.z }",
        ])
        .unwrap();
        assert_eq!(
            ok.iter().map(|a| a.prominent).collect::<Vec<_>>(),
            [true, true, false]
        );
        for (action, said) in [
            (
                "{ id: a, label: A, command: x.y.z, row: true, prominent: true }",
                "`prominent` is for a page action",
            ),
            (
                "{ id: a, label: A, command: x.y.z, group: open, prominent: true }",
                "`prominent` is for a page action",
            ),
            (
                "{ id: a, label: A, command: x.y.z, drag: true, prominent: true }",
                "`prominent` is for a page action",
            ),
        ] {
            let err = parse(&[action]).unwrap_err();
            assert!(err.contains(said), "{action}: {err}");
        }
    }

    /// An action may name an icon oxplow draws (`ICONS`): alone on its
    /// button in the bar, beside its label in a menu.
    #[test]
    fn an_action_names_an_icon_oxplow_draws() {
        let parse = |actions: &[&str]| {
            parse_actions(
                actions
                    .iter()
                    .map(|a| serde_yaml::from_str(a).unwrap())
                    .collect(),
                &[],
                false,
                false,
            )
        };
        let ok = parse(&[
            "{ id: a, label: A, command: x.y.z, icon: plus, prominent: true }",
            "{ id: b, label: B, command: x.y.z, row: true, icon: pencil }",
        ])
        .unwrap();
        assert_eq!(ok[0].icon.as_deref(), Some("plus"));
        assert_eq!(ok[1].icon.as_deref(), Some("pencil"));
        let err = parse(&["{ id: a, label: A, command: x.y.z, icon: unicorn }"]).unwrap_err();
        assert!(
            err.contains("`icon: unicorn` isn't one oxplow draws"),
            "{err}"
        );
    }

    /// `submenu` puts a page action in a submenu of that name in the
    /// page's ☰ menu. A row, group, drag or edit action isn't in the ☰,
    /// and a prominent one is a button in the bar, so neither can be.
    #[test]
    fn submenu_groups_page_actions_in_the_menu() {
        let parse = |actions: &[&str]| {
            parse_actions(
                actions
                    .iter()
                    .map(|a| serde_yaml::from_str(a).unwrap())
                    .collect(),
                &[],
                true,
                false,
            )
        };
        let ok = parse(&[
            "{ id: a, label: A, command: x.y.z, submenu: Export }",
            "{ id: b, label: B, command: x.y.z }",
        ])
        .unwrap();
        assert_eq!(ok[0].submenu.as_deref(), Some("Export"));
        assert_eq!(ok[1].submenu, None);
        for (action, said) in [
            (
                "{ id: a, label: A, command: x.y.z, row: true, submenu: Export }",
                "`submenu` is for a page action",
            ),
            (
                "{ id: a, label: A, command: x.y.z, group: open, submenu: Export }",
                "`submenu` is for a page action",
            ),
            (
                "{ id: a, label: A, command: x.y.z, prominent: true, submenu: Export }",
                "a prominent action is a button in the bar",
            ),
            (
                "{ id: a, label: A, command: x.y.z, submenu: '  ' }",
                "`submenu` needs a name",
            ),
        ] {
            let err = parse(&[action]).unwrap_err();
            assert!(err.contains(said), "{action}: {err}");
        }
    }

    /// An `open` action opens the URI a column of its row holds: it runs no
    /// command, so it has exactly one of `command` or `open`, and none of
    /// what a command's input or form needs.
    #[test]
    fn open_actions_name_a_column_and_run_no_command() {
        let parse = |actions: &[&str], one_row: bool| {
            parse_actions(
                actions
                    .iter()
                    .map(|a| serde_yaml::from_str(a).unwrap())
                    .collect(),
                &[],
                false,
                one_row,
            )
        };
        let ok = parse(
            &["{ id: o, label: Open, open: current_uri, when: current_uri }"],
            true,
        )
        .unwrap();
        assert_eq!(ok[0].command, None);
        assert_eq!(ok[0].open.as_deref(), Some("current_uri"));
        assert!(ok[0].one_row, "an open action reads the viz's row");
        let row = parse(&["{ id: o, label: Open, open: uri, row: true }"], false).unwrap();
        assert!(row[0].row && !row[0].one_row);
        for (action, one_row, said) in [
            (
                "{ id: o, label: O }",
                true,
                "needs a `command` or an `open`",
            ),
            (
                "{ id: o, label: O, command: x.y.z, open: uri }",
                true,
                "`command` or `open`, not both",
            ),
            (
                "{ id: o, label: O, open: uri }",
                false,
                "`open` names a column of a row",
            ),
            (
                "{ id: o, label: O, open: uri, row: true, form: true }",
                false,
                "an `open` action runs no command",
            ),
            (
                "{ id: o, label: O, open: uri, row: true, input: { a: b } }",
                false,
                "an `open` action runs no command",
            ),
            (
                "{ id: o, label: O, open: uri, row: true, bulk: true }",
                false,
                "an `open` action runs no command",
            ),
            (
                "{ id: o, label: O, open: uri, row: true, drag: true }",
                false,
                "an `open` action runs no command",
            ),
        ] {
            let err = parse(&[action], one_row).unwrap_err();
            assert!(err.contains(said), "{action}: {err}");
        }
    }

    /// A drag action is a row action a drop runs, binding where the row
    /// landed (`{{before.*}}`, `{{after.*}}`, `{{onto.*}}`, `{{group.value}}`);
    /// a bulk action runs per marked row; a key action from the keyboard.
    /// Each refuses what it can't mean.
    #[test]
    fn drag_bulk_and_key_actions_say_what_they_mean() {
        let parse = |actions: &[&str], grouped: bool| {
            parse_actions(
                actions
                    .iter()
                    .map(|a| serde_yaml::from_str(a).unwrap())
                    .collect(),
                &[],
                grouped,
                false,
            )
        };
        let ok = parse(
            &[
                "{ id: move, label: Move, command: x.y.z, drag: true, input: { uri: '{{row.uri}}', to: '{{group.value}}' } }",
                "{ id: put, label: Put, command: x.y.z, drag: true, input: { uri: '{{row.uri}}', before: '{{before.uri}}', after: '{{after.uri}}', parent: '{{onto.uri}}' } }",
                "{ id: done, label: Done, command: x.y.z, row: true, bulk: true, key: f, input: { uri: '{{row.uri}}' } }",
                "{ id: del, label: Delete, command: x.y.z, row: true, key: Delete }",
                "{ id: order, label: Reorder, command: x.y.z, drag: true, input: { order: '{{order.uri}}' } }",
            ],
            true,
        )
        .unwrap();
        assert!(ok[0].drag && ok[0].row, "a drag action is a row action");
        assert!(ok[2].bulk && ok[2].key.as_deref() == Some("f"));
        assert_eq!(ok[3].key.as_deref(), Some("Delete"));

        for (actions, grouped, says) in [
            (vec!["{ id: a, label: A, command: x.y.z, drag: true, form: true }"], true, "a drag action can't be a form"),
            (vec!["{ id: a, label: A, command: x.y.z, drag: true, primary: true }"], true, "a drag action can't be `primary`"),
            (vec!["{ id: a, label: A, command: x.y.z, drag: true, key: f }"], true, "a drag action can't have a `key`"),
            (vec!["{ id: a, label: A, command: x.y.z, drag: true, bulk: true }"], true, "a drag action can't be `bulk`"),
            (vec!["{ id: a, label: A, command: x.y.z, row: true, input: { b: '{{before.uri}}' } }"], true, "`{{before.uri}}` needs `drag: true`"),
            (vec!["{ id: a, label: A, command: x.y.z, row: true, input: { o: '{{order.uri}}' } }"], true, "`{{order.uri}}` needs `drag: true`"),
            (vec!["{ id: a, label: A, command: x.y.z, drag: true, input: { g: '{{group.value}}' } }"], false, "`{{group.value}}` needs the viz to have a `group`"),
            (vec!["{ id: a, label: A, command: x.y.z, drag: true, input: { g: '{{group.by}}' } }"], true, "`{{group.by}}` isn't `{{group.value}}`"),
            (vec!["{ id: a, label: A, command: x.y.z, bulk: true }"], true, "`bulk` is for a row action"),
            (vec!["{ id: a, label: A, command: x.y.z, key: f }"], true, "`key` is for a row action"),
            (vec!["{ id: a, label: A, command: x.y.z, row: true, key: Enter }"], true, "`Enter` is the kit's"),
            (vec!["{ id: a, label: A, command: x.y.z, row: true, key: ff }"], true, "`ff` isn't one key"),
            (
                vec![
                    "{ id: a, label: A, command: x.y.z, row: true, key: f }",
                    "{ id: b, label: B, command: x.y.z, row: true, key: f }",
                ],
                true,
                "key `f` is already `a`'s",
            ),
        ] {
            let err = parse(&actions, grouped).unwrap_err();
            assert!(err.contains(says), "{actions:?}: {err}");
        }
    }

    /// An edit action is the markdown viz's Save: a form over the first
    /// row, its edited field the one bound exactly to a row column and
    /// not fixed. It refuses what can't be an editor's save.
    #[test]
    fn an_edit_action_is_the_save_of_a_markdown_editor() {
        let parse = |actions: &[&str]| {
            parse_actions(
                actions
                    .iter()
                    .map(|a| serde_yaml::from_str(a).unwrap())
                    .collect(),
                &[],
                true,
                false,
            )
        };
        let ok = parse(&["{ id: save, label: Save, command: x.y.z, edit: true, fixed: [uri], input: { uri: '{{row.uri}}', body: '{{row.body}}' } }"]).unwrap();
        assert!(
            ok[0].edit && ok[0].row && ok[0].form,
            "an edit action is a form over a row"
        );
        assert_eq!(ok[0].edit_field.as_deref(), Some("body"));

        for (actions, says) in [
            (vec!["{ id: a, label: A, command: x.y.z, edit: true, fixed: [uri], input: { uri: '{{row.uri}}' } }"], "`a` edits nothing: bind one input field to `{{row.<the text column>}}`"),
            (vec!["{ id: a, label: A, command: x.y.z, edit: true, input: { uri: '{{row.uri}}', body: '{{row.body}}' } }"], "`a` edits `uri` and `body`: fix all but one"),
            (vec!["{ id: a, label: A, command: x.y.z, edit: true, drag: true, input: { body: '{{row.body}}' } }"], "an edit action is the editor's Save"),
            (vec!["{ id: a, label: A, command: x.y.z, edit: true, bulk: true, input: { body: '{{row.body}}' } }"], "an edit action is the editor's Save"),
            (vec!["{ id: a, label: A, command: x.y.z, edit: true, primary: true, input: { body: '{{row.body}}' } }"], "an edit action is the editor's Save"),
            (
                vec![
                    "{ id: a, label: A, command: x.y.z, edit: true, input: { body: '{{row.body}}' } }",
                    "{ id: b, label: B, command: x.y.z, edit: true, input: { body: '{{row.body}}' } }",
                ],
                "`b`: the viz already saves with `a`",
            ),
        ] {
            let err = parse(&actions).unwrap_err();
            assert!(err.contains(says), "{actions:?}: {err}");
        }
    }

    /// A markdown viz names the column it shows; an edit action saves that
    /// column, on a markdown viz only.
    #[test]
    fn a_markdown_editor_saves_the_column_it_shows() {
        let save = "actions: [{ id: save, label: Save, command: x.y.z, edit: true, fixed: [slug], input: { slug: '{{row.slug}}', body: '{{row.body}}' } }]\n";
        let rows = "SELECT 'a' AS slug, 'hi' AS body";
        let (_d, ext) = load_x(
            &[
                (
                    "ok",
                    &viz_page(
                        "",
                        rows,
                        &format!("viz: markdown\nmarkdown: {{ text: body }}\n{save}"),
                    ),
                ),
                (
                    "view",
                    &viz_page(
                        "",
                        "SELECT 'hi' AS body",
                        "viz: markdown\nmarkdown: { text: body }\n",
                    ),
                ),
                (
                    "notext",
                    &viz_page("", rows, &format!("viz: markdown\n{save}")),
                ),
                (
                    "other",
                    &viz_page(
                        "",
                        "SELECT 'a' AS slug, 'hi' AS slug2",
                        &format!("viz: markdown\nmarkdown: {{ text: slug2 }}\n{save}"),
                    ),
                ),
                ("table", &viz_page("", rows, &format!("viz: table\n{save}"))),
                (
                    "block",
                    &viz_page(
                        "",
                        "SELECT 'hi' AS body",
                        "viz: table\nmarkdown: { text: body }\n",
                    ),
                ),
            ],
            "",
        );
        let viz = |slug: &str| node(&ext, slug);
        let ok = viz("ok").expect("ok loads");
        assert_eq!(ok.markdown.as_ref().unwrap().text.as_deref(), Some("body"));
        assert!(viz("view").is_some());
        for slug in ["notext", "other", "table", "block"] {
            assert!(viz(slug).is_none(), "{slug} is refused");
        }
        let errs = shown_errors(&ext);
        for says in [
            "`save` saves the text: give the viz `markdown: { text: body }`",
            "`save` saves `body`, but the viz shows `slug2`",
            "an edit action (`save`) is a `markdown` viz's",
            "`markdown` is for viz `markdown`, not `table`",
        ] {
            assert!(errs.contains(says), "{says}\n{errs}");
        }
    }

    /// A board draws its groups as columns, so it needs a `group`; its
    /// `values` fix their order.
    #[test]
    fn a_board_needs_a_group_and_its_values_fix_the_order() {
        let (_d, ext) = load_x(
            &[
                (
                    "b",
                    &viz_page(
                        "",
                        "SELECT 'a' AS uri, 'todo' AS state",
                        "viz: board\ngroup: { by: state, values: [todo, done] }\n",
                    ),
                ),
                ("nob", &viz_page("", "SELECT 'a' AS uri", "viz: board\n")),
            ],
            "",
        );
        let viz = |slug: &str| node(&ext, slug);
        let b = viz("b").expect("b loads");
        assert_eq!(b.group.as_ref().unwrap().values, vec!["todo", "done"]);
        assert!(viz("nob").is_none());
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("`board` needs `group: { by: <column> }`"),
            "{errs}"
        );
    }

    /// An `icons` viz draws each row as its icon alone, so its first column
    /// must name the icon column; a toggle's option may name an icon.
    #[test]
    fn an_icons_viz_needs_its_first_columns_icon() {
        let (_d, ext) = load_x(
            &[
                (
                    "strip",
                    &viz_page(
                        "",
                        "SELECT 'Git' AS title, 'git-branch' AS kind, 'oxplow:x' AS uri",
                        "viz: icons
columns: [{ key: title, icon: kind, link: { kind: page, from: uri } }]
",
                    ),
                ),
                (
                    "bare",
                    &viz_page(
                        "",
                        "SELECT 'Git' AS title",
                        "viz: icons
columns: [{ key: title }]
",
                    ),
                ),
            ],
            "",
        );
        assert!(node(&ext, "strip").is_some());
        assert!(node(&ext, "bare").is_none());
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("`icons` draws each row as its first column's `icon`"),
            "{errs}"
        );
    }

    /// `acme` at `dir` with `manifest` (and the files it names): loaded as
    /// a deployment is, its permission errors alone.
    fn permission_errors(dir: &Path, manifest: &str) -> Vec<String> {
        write(dir, "extension.yaml", manifest);
        let ext = load_extension_at(dir, "acme");
        ext.errors
            .iter()
            .filter(|e| e.contains("in `permissions:`"))
            .map(|e| ext.shown(e))
            .collect()
    }

    fn load_named(root: &Path, exts: &[(&str, &str)]) -> Vec<Extension> {
        for (name, body) in exts {
            let dir = root.join(".oxplow/extensions").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("extension.yaml"),
                format!("manifest: 2\nname: {name}\nintent:\n  purpose: p\n{body}"),
            )
            .unwrap();
        }
        load_extensions(root)
    }

    fn errors_of(exts: &[Extension], name: &str) -> String {
        shown_errors(exts.iter().find(|e| e.name == name).unwrap())
    }

    /// `requires` names other extensions: a bad name or the extension's
    /// own is an error at its line.
    #[test]
    fn a_requires_entry_must_name_another_valid_extension() {
        let d = tempfile::tempdir().unwrap();
        let exts = load_named(
            d.path(),
            &[
                ("good", "requires: [other]\n"),
                ("bad", "requires: [Not_A_Name]\n"),
                ("selfish", "requires: [selfish]\n"),
            ],
        );
        assert_eq!(errors_of(&exts, "good"), "");
        let good = exts.iter().find(|e| e.name == "good").unwrap();
        assert_eq!(good.requires, vec!["other".to_string()]);
        let bad = errors_of(&exts, "bad");
        assert!(
            bad.contains("extension.yaml:5:") && bad.contains("`Not_A_Name`"),
            "{bad}"
        );
        let selfish = errors_of(&exts, "selfish");
        assert!(
            selfish.contains("extension.yaml:5:") && selfish.contains("itself"),
            "{selfish}"
        );
    }

    /// A `build:` needs a command, and its output and excluded folders are
    /// relative folders inside the extension that leave its manifest alone.
    #[test]
    fn a_build_block_is_checked_for_shape() {
        let d = tempfile::tempdir().unwrap();
        let exts = load_named(
            d.path(),
            &[
                (
                    "good",
                    "build: { run: make, output: dist, exclude: [node_modules] }\n",
                ),
                ("norun", "build: { run: \"\", output: dist }\n"),
                ("escape", "build: { run: make, output: ../dist }\n"),
                ("dot", "build: { run: make, output: . }\n"),
                (
                    "same",
                    "build: { run: make, output: dist, exclude: [dist] }\n",
                ),
                ("unknown", "build: { run: make, output: dist, bogus: 1 }\n"),
            ],
        );
        assert_eq!(errors_of(&exts, "good"), "");
        let good = exts.iter().find(|e| e.name == "good").unwrap();
        assert_eq!(good.build.as_ref().map(|b| b.run.as_str()), Some("make"));
        for (name, says) in [
            ("norun", "build: `run` is empty"),
            (
                "escape",
                "build: `../dist` isn't a folder inside the extension",
            ),
            ("dot", "build: `.` isn't a folder inside the extension"),
            (
                "same",
                "build: `dist` is the output; it can't be excluded too",
            ),
            ("unknown", "bogus"),
        ] {
            let errors = errors_of(&exts, name);
            assert!(
                errors.contains("extension.yaml:5:") && errors.contains(says),
                "{name}: {errors}"
            );
        }
    }

    /// A component bundle under the build's output isn't there until it is
    /// built: the source loads with it taken as declared.
    #[test]
    fn a_bundle_under_the_build_output_loads_as_declared_before_it_is_built() {
        let d = tempfile::tempdir().unwrap();
        let exts = load_named(
            d.path(),
            &[
                ("built", "build: { run: make, output: dist }\ncustom_components:\n  - { id: w, bundle: dist/w }\n"),
                ("unbuilt", "custom_components:\n  - { id: w, bundle: dist/w }\n"),
            ],
        );
        assert_eq!(errors_of(&exts, "built"), "");
        assert!(!errors_of(&exts, "unbuilt").is_empty());
    }

    /// Two extensions that require each other could never be turned on:
    /// each is an error naming the other.
    #[test]
    fn a_requires_cycle_is_an_error_on_each_member() {
        let d = tempfile::tempdir().unwrap();
        let exts = load_named(
            d.path(),
            &[
                ("a", "requires: [b]\n"),
                ("b", "requires: [a]\n"),
                ("c", "requires: [a]\n"),
            ],
        );
        let a = errors_of(&exts, "a");
        assert!(a.contains("it requires `b`, which requires it back"), "{a}");
        let b = errors_of(&exts, "b");
        assert!(b.contains("it requires `a`, which requires it back"), "{b}");
        assert_eq!(errors_of(&exts, "c"), "");
    }

    /// A provider runs a program with the person's authority and reaches
    /// its hosts: without `process` and those hosts declared, the
    /// extension doesn't load, and the error is at the provider's line.
    #[test]
    fn a_provider_without_process_permission_is_a_load_error_at_its_line() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "provider.json",
            &serde_json::to_string(&oxplow_provider_fake::declarations()).unwrap(),
        );
        let body = "providers:\n  - id: tracker\n    capability: snapshots\n    entry: bin/provider\n    declarations: provider.json\n    network: [api.example.com]\n";
        let errors = permission_errors(
            dir.path(),
            &format!("manifest: 2\nname: acme\nintent:\n  purpose: x\n{body}"),
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("extension.yaml:6:")
                && errors[0].contains("`process.run`")
                && errors[0].contains("`network:api.example.com`")
                && errors[0].contains("provider `tracker`"),
            "{errors:?}"
        );
        let errors = permission_errors(
            dir.path(),
            &format!("manifest: 2\nname: acme\npermissions: [process.run, network:api.example.com]\nintent:\n  purpose: x\n{body}"),
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    /// A component may invoke its own extension's commands; any other
    /// command a `commands:<pattern>` permission must name.
    #[test]
    fn a_component_may_invoke_only_its_own_or_a_declared_command() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "components/board/index.html", "<!doctype html>");
        let body = "custom_components:\n  - { id: board, commands: [oxplow.task.transition, acme.item.tidy] }\n";
        let errors = permission_errors(
            dir.path(),
            &format!("manifest: 2\nname: acme\nintent:\n  purpose: x\n{body}"),
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("`commands:oxplow.task.transition`")
                && errors[0].contains("component `board`"),
            "{errors:?}"
        );
        let errors = permission_errors(
            dir.path(),
            &format!("manifest: 2\nname: acme\npermissions: [commands:oxplow.task.*]\nintent:\n  purpose: x\n{body}"),
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    /// A component that runs its own SQL (`sql: read`) needs
    /// `sql.read`, as a script's `sql.read` does.
    #[test]
    fn a_component_that_runs_sql_needs_the_sql_permission() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "components/board/index.html", "<!doctype html>");
        let body = "custom_components:\n  - { id: board, sql: read }\n";
        let errors = permission_errors(
            dir.path(),
            &format!("manifest: 2\nname: acme\nintent:\n  purpose: x\n{body}"),
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("`sql.read`") && errors[0].contains("component `board`"),
            "{errors:?}"
        );
        let errors = permission_errors(
            dir.path(),
            &format!(
                "manifest: 2\nname: acme\npermissions: [sql.read]\nintent:\n  purpose: x\n{body}"
            ),
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    /// A Starlark collector that asks a model spends the person's key.
    #[test]
    fn an_ai_calling_starlark_collector_needs_ai() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "sum.star",
            "def transform(x):\n    return {\"notes\": [{\"n\": 1, \"s\": ai_summarize(\"x\")}]}\n",
        );
        let body = "collectors:\n  - id: sum\n    runtime: starlark\n    entry: sum.star\n    needs: [ai.compute]\n    entities:\n      - { name: notes, key: n, columns: { n: int, s: text } }\n";
        let errors = permission_errors(
            dir.path(),
            &format!("manifest: 2\nname: acme\nintent:\n  purpose: x\n{body}"),
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("`ai.compute`") && errors[0].contains("collector `sum`"),
            "{errors:?}"
        );
        let errors = permission_errors(
            dir.path(),
            &format!(
                "manifest: 2\nname: acme\npermissions: [ai.compute]\nintent:\n  purpose: x\n{body}"
            ),
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    /// A collector's `input:` query is declared and reviewable: baseline.
    /// A script's own SQL (`needs: [sql.read]`) is `sql: read`.
    #[test]
    fn a_collector_input_query_is_baseline_but_needs_sql_read_is_not() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "sum.star",
            "def transform(x):\n    return {\"notes\": []}\n",
        );
        let collector = |needs: &str| {
            format!("manifest: 2\nname: acme\nintent:\n  purpose: x\ncollectors:\n  - id: sum\n    runtime: starlark\n    entry: sum.star\n    input: SELECT 1 AS n\n{needs}    entities:\n      - {{ name: notes, key: n, columns: {{ n: int }} }}\n")
        };
        let errors = permission_errors(dir.path(), &collector(""));
        assert!(errors.is_empty(), "{errors:?}");
        let errors = permission_errors(dir.path(), &collector("    needs: [sql.read]\n"));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("`sql.read`"), "{errors:?}");
    }

    /// A report collector that parses with its own script reads a project
    /// file and can keep its text, so it is `files: read` (the approval says
    /// so); one that uses a parser oxplow ships turns the file into report
    /// rows only, and is baseline.
    #[test]
    fn a_report_collector_with_its_own_parser_is_files_read() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "parse.star",
            "def transform(x):\n    return {\"findings\": []}\n",
        );
        let collector = |entry: &str, permissions: &str| {
            format!("manifest: 2\nname: acme\nintent:\n  purpose: x\n{permissions}collectors:\n  - id: lint\n    records: tests\n    on: {{ run: test }}\n{entry}\n")
        };
        let bundled = "    report: { path: out/lint.json }\n    entry: oxplow:junit";
        let own = "    report: { path: out/lint.json, format: json }\n    entry: parse.star\n    runtime: starlark";
        let errors = permission_errors(dir.path(), &collector(bundled, ""));
        assert!(errors.is_empty(), "{errors:?}");
        let errors = permission_errors(dir.path(), &collector(own, ""));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("files"), "{errors:?}");
        let errors = permission_errors(dir.path(), &collector(own, "permissions: [files.read]\n"));
        assert!(errors.is_empty(), "{errors:?}");
    }

    const EXT: &str =
        "manifest: 2\nname: review\nintent:\n  purpose: test\ndescription: Review helpers\n";
    const PAGE: &str = r#"
title: Items by state
description: Every task in a given state.
params:
  - { name: state, label: State, default: in_progress }
loaders:
  items:
    sql: |
      SELECT uri, title FROM v_thread WHERE mark = :state ORDER BY title
view:
  viz: table
  from: items
  columns:
    - { key: title, label: Item, link: { kind: page, from: uri } }
  empty: No items.
"#;

    async fn layer() -> crate::sql_gateway::SqlGateway {
        crate::sql_gateway::SqlGateway::new(Database::in_memory())
    }

    /// Project extensions only (bundled ones are always present).
    fn project_extensions(root: &Path) -> Vec<Extension> {
        load_extensions(root)
            .into_iter()
            .filter(|e| e.origin == "project")
            .collect()
    }

    /// A page whose view is one viz node over the `sql` loader `q`: `head`
    /// is its metadata (`title: T` unless it names one), `node` the node's
    /// keys beside `from: q`, a line each (`viz: table` unless it names one).
    fn viz_page(head: &str, sql: &str, node: &str) -> String {
        let title = if head.contains("title:") {
            ""
        } else {
            "title: T\n"
        };
        let viz = if node.contains("viz:") {
            ""
        } else {
            "  viz: table\n"
        };
        let node: String = node.lines().map(|l| format!("  {l}\n")).collect();
        format!("{title}{head}loaders:\n  q:\n    sql: {sql:?}\nview:\n  from: q\n{viz}{node}")
    }

    /// Page `slug` of `ext`, when it loaded.
    fn page_of<'a>(ext: &'a Extension, slug: &str) -> Option<&'a crate::pages::schema::Page> {
        ext.page_files.iter().find(|p| p.slug == slug)
    }

    /// The config of page `slug`'s view, when it loaded and its view is a
    /// viz node.
    fn node<'a>(ext: &'a Extension, slug: &str) -> Option<&'a VizConfig> {
        match &page_of(ext, slug)?.view.kind {
            crate::pages::schema::NodeKind::Viz { config, .. } => Some(config),
            _ => None,
        }
    }

    /// Services over a git project at `dir`, its extensions active.
    async fn services(dir: &Path) -> std::sync::Arc<crate::Services> {
        crate::test_fixtures::init_git_repo(dir);
        let svc = crate::Services::in_memory(dir).await.unwrap();
        crate::test_fixtures::activate(&svc).await;
        svc
    }

    /// Run page `id` with `params` as the person, from `ctx`.
    async fn run_page(
        svc: &crate::Services,
        id: &str,
        params: BTreeMap<String, SqlCell>,
        ctx: ViewContext,
    ) -> Result<crate::pages::runner::PageRun, DomainError> {
        use crate::pages::runner::{PageRunner, RunRequest, RunTarget};
        PageRunner::of(svc)
            .run(RunRequest {
                target: RunTarget::Page(id.into()),
                params,
                ctx,
                viewer: oxplow_domain::Actor::Human,
            })
            .await
    }

    /// Loader `loader`'s rows in `run`, as JSON.
    fn rows_of(run: &crate::pages::runner::PageRun, loader: &str) -> serde_json::Value {
        serde_json::to_value(&run.loaders[loader].result.rows).unwrap()
    }

    #[test]
    fn no_extensions_dir_means_no_project_extensions() {
        let dir = tempfile::tempdir().unwrap();
        assert!(project_extensions(dir.path()).is_empty());
    }

    #[test]
    fn loads_an_extension_and_its_pages() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".oxplow/extensions/review/extension.yaml", EXT);
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/by-status.yaml",
            PAGE,
        );

        let exts = project_extensions(dir.path());
        assert_eq!(exts.len(), 1);
        let e = &exts[0];
        assert_eq!(e.name, "review");
        assert_eq!(e.description, "Review helpers");
        assert_eq!(e.path, ".oxplow/extensions/review");
        assert!(e.errors.is_empty(), "{:?}", e.errors);
        assert_eq!(e.page_files.len(), 1);
        let p = &e.page_files[0];
        assert_eq!(p.id, "review/by-status");
        assert_eq!(p.slug, "by-status");
        assert_eq!(p.title, "Items by state");
        assert_eq!(
            p.origin.running,
            ".oxplow/extensions/review/pages/by-status.yaml"
        );
        assert_eq!(
            p.params[0].default,
            Some(SqlCell::Text("in_progress".into()))
        );
        let l = node(e, "by-status").unwrap();
        assert_eq!(l.viz, Viz::Table);
        assert_eq!(
            l.columns[0].link,
            Some(ColumnLink {
                kind: LinkKind::Page,
                from: Some("uri".into()),
                line: None,
                base: None,
                head: None,
            })
        );
    }

    /// An extension still holding a `lenses/` folder is told to rewrite it
    /// as pages; nothing in it loads.
    #[test]
    fn a_lenses_folder_is_an_error_naming_pages() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".oxplow/extensions/review/extension.yaml", EXT);
        write(
            dir.path(),
            ".oxplow/extensions/review/lenses/old.yaml",
            "title: Old\nquery: SELECT 1\n",
        );
        let e = &project_extensions(dir.path())[0];
        let errs = shown_errors(e);
        assert!(
            errs.contains("review/lenses/") && errs.contains("pages/<slug>.yaml"),
            "{errs}"
        );
        assert!(e.page_files.is_empty());
    }

    #[test]
    fn a_broken_extension_reports_errors_without_hiding_others() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".oxplow/extensions/review/extension.yaml", EXT);
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/good.yaml",
            PAGE,
        );
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/bad.yaml",
            "title: x\nveiw: { markdown: hi }\n",
        );
        write(
            dir.path(),
            ".oxplow/extensions/nomanifest/pages/a.yaml",
            PAGE,
        );
        write(
            dir.path(),
            ".oxplow/extensions/misnamed/extension.yaml",
            "manifest: 2\nname: other\nintent:\n  purpose: test\n",
        );

        let exts = project_extensions(dir.path());
        let by = |n: &str| {
            exts.iter()
                .find(|e| e.name == n)
                .unwrap_or_else(|| panic!("{n} missing"))
        };

        let review = by("review");
        assert_eq!(
            review
                .page_files
                .iter()
                .map(|p| p.slug.as_str())
                .collect::<Vec<_>>(),
            vec!["good"]
        );
        assert_eq!(review.errors.len(), 1);
        assert!(
            review.errors[0].contains("pages/bad.yaml"),
            "{:?}",
            review.errors
        );

        let nm = by("nomanifest");
        assert!(nm.errors[0].contains("extension.yaml"), "{:?}", nm.errors);
        assert!(nm.page_files.is_empty());

        let mis = by("misnamed");
        assert!(
            mis.errors[0].contains("must match its folder"),
            "{:?}",
            mis.errors
        );
    }

    #[test]
    fn find_page_by_id() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".oxplow/extensions/review/extension.yaml", EXT);
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/by-status.yaml",
            PAGE,
        );
        assert_eq!(
            cat()
                .find_page(dir.path(), "review/by-status")
                .unwrap()
                .title,
            "Items by state"
        );
        assert!(matches!(
            cat().find_page(dir.path(), "review/nope"),
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            cat().find_page(dir.path(), "nope"),
            Err(DomainError::NotFound)
        ));
    }

    #[tokio::test]
    async fn a_page_run_binds_defaults_and_overrides() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".oxplow/extensions/review/extension.yaml", EXT);
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/echo.yaml",
            &viz_page(
                "title: Echo\nparams:\n  - { name: a, default: 1 }\n  - { name: b, default: two }\n",
                "SELECT :a AS a, :b AS b",
                "",
            ),
        );
        let svc = services(dir.path()).await;

        let run = run_page(&svc, "review/echo", BTreeMap::new(), ViewContext::default())
            .await
            .unwrap();
        assert_eq!(run.loaders["q"].result.columns, vec!["a", "b"]);
        assert_eq!(rows_of(&run, "q"), serde_json::json!([[1, "two"]]));
        assert_eq!(run.params.get("b"), Some(&SqlCell::Text("two".into())));

        let over = BTreeMap::from([("b".to_string(), SqlCell::Text("three".into()))]);
        let run = run_page(&svc, "review/echo", over, ViewContext::default())
            .await
            .unwrap();
        assert_eq!(rows_of(&run, "q"), serde_json::json!([[1, "three"]]));
    }

    /// A page declaring `stream_id` / `thread_id` gets the caller's
    /// current ones unless it's given others; a default applies only with
    /// no current value.
    #[tokio::test]
    async fn a_page_run_binds_the_current_stream_and_thread() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".oxplow/extensions/review/extension.yaml", EXT);
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/mine.yaml",
            &viz_page(
                "title: Mine\nparams:\n  - { name: stream_id }\n  - { name: thread_id, default: 9 }\n",
                "SELECT :stream_id AS s, :thread_id AS t",
                "",
            ),
        );
        let svc = services(dir.path()).await;
        let here = || ViewContext {
            stream_id: Some(2),
            thread_id: Some(5),
            device_id: None,
            active: None,
        };
        let run = run_page(&svc, "review/mine", BTreeMap::new(), here())
            .await
            .unwrap();
        assert_eq!(rows_of(&run, "q"), serde_json::json!([[2, 5]]));

        let over = BTreeMap::from([("thread_id".to_string(), SqlCell::Int(7))]);
        let run = run_page(&svc, "review/mine", over, here()).await.unwrap();
        assert_eq!(
            rows_of(&run, "q"),
            serde_json::json!([[2, 7]]),
            "an explicit value wins"
        );

        let run = run_page(&svc, "review/mine", BTreeMap::new(), ViewContext::default())
            .await
            .unwrap();
        assert_eq!(
            rows_of(&run, "q"),
            serde_json::json!([[null, 9]]),
            "no context: defaults"
        );
    }

    /// The viewer's context: the given stream (else the primary) and the
    /// given thread (else the stream's selected one).
    #[tokio::test]
    async fn view_context_defaults_to_the_primary_stream_and_its_thread() {
        let f = crate::test_fixtures::services_with_thread().await;
        use oxplow_domain::stores::ThreadStore as _;
        let thread = f.svc.thread_store.get(&f.thread).await.unwrap().unwrap();
        let expect = ViewContext {
            stream_id: Some(thread.stream_id.value()),
            thread_id: Some(f.thread.value()),
            device_id: None,
            active: Some(
                f.svc
                    .capabilities
                    .snapshot(&crate::config_service::read_config(&f.svc.config)),
            ),
        };
        assert_eq!(view_context(&f.svc, None, None, None).await, expect);
        assert_eq!(
            view_context(&f.svc, None, None, Some(f.thread)).await,
            expect
        );
        assert_eq!(
            view_context(&f.svc, None, Some(thread.stream_id), None).await,
            expect
        );
    }

    /// The viewing device rides in the context, as the `device_id` param.
    #[tokio::test]
    async fn view_context_carries_the_viewing_device() {
        let f = crate::test_fixtures::services_with_thread().await;
        let device = oxplow_domain::DeviceId::generate();
        let ctx = view_context(&f.svc, Some(&device), None, None).await;
        assert_eq!(ctx.device_id.as_deref(), Some(device.as_str()));
        assert_eq!(
            ctx.value("device_id"),
            Some(SqlCell::Text(device.as_str().to_string()))
        );
        assert!(ViewContext::supplies("device_id"));
        assert_eq!(view_context(&f.svc, None, None, None).await.device_id, None);
    }

    /// A misspelt param is refused, naming it; a loader whose query fails
    /// carries its error and the page still runs.
    #[tokio::test]
    async fn a_page_run_refuses_unknown_params_and_carries_query_errors() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".oxplow/extensions/review/extension.yaml", EXT);
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/by-status.yaml",
            PAGE,
        );
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/broken.yaml",
            &viz_page("title: Broken\n", "SELECT nope FROM v_nothing", ""),
        );
        let svc = services(dir.path()).await;

        let bad = BTreeMap::from([("stauts".to_string(), SqlCell::Text("done".into()))]);
        let err = run_page(&svc, "review/by-status", bad, ViewContext::default())
            .await
            .unwrap_err();
        assert!(
            matches!(err, DomainError::Invalid(ref m) if m.contains("stauts")),
            "{err:?}"
        );

        let run = run_page(
            &svc,
            "review/broken",
            BTreeMap::new(),
            ViewContext::default(),
        )
        .await
        .unwrap();
        let err = run.loaders["q"].error.as_deref().unwrap_or_default();
        assert!(err.contains("v_nothing"), "{err}");
    }

    #[tokio::test]
    async fn validate_dry_runs_every_page() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".oxplow/extensions/review/extension.yaml", EXT);
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/by-status.yaml",
            PAGE,
        );
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/broken.yaml",
            &viz_page("title: Broken\n", "SELECT nope FROM v_nothing", ""),
        );
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/badcol.yaml",
            &viz_page(
                "title: Bad column\n",
                "SELECT 1 AS n",
                "columns:\n  - { key: missing }\n",
            ),
        );
        let sl = layer().await;

        let e = validate_extension(&sl, &cat(), dir.path(), "review", None)
            .await
            .unwrap();
        assert_eq!(e.errors.len(), 2, "{:?}", e.errors);
        assert!(e
            .errors
            .iter()
            .any(|m| m.contains("pages/broken.yaml") && m.contains("loader `q`")));
        assert!(e
            .errors
            .iter()
            .any(|m| m.contains("pages/badcol.yaml") && m.contains("missing")));

        assert!(matches!(
            validate_extension(&sl, &cat(), dir.path(), "nope", None).await,
            Err(DomainError::NotFound)
        ));
    }

    /// What a scaffold writes points an editor at its schema on the first
    /// line.
    #[test]
    fn a_scaffolded_manifest_names_its_schema() {
        let manifest = scaffold_manifest(&ManifestScaffold {
            name: "mine",
            description: "d",
            purpose: "p",
            origin: None,
            example_name: "e",
            example_input: "{}",
            example_expect: "x",
        });
        assert!(
            manifest.starts_with(&schema::modeline(schema::MANIFEST_SCHEMA_URL)),
            "{manifest}"
        );
    }

    #[test]
    fn loads_declared_sources_and_reports_bad_ones_without_dropping_pages() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/review/extension.yaml",
            "manifest: 2\nname: review\nintent:\n  purpose: test\npermissions: [process.run]\ncollectors:\n  - id: gh\n    runtime: exec\n    entry: bin/sync.sh\n    entities:\n      - { name: pr, key: number, columns: { number: int, title: text } }\n  - id: bad\n    runtime: python\n    entry: x\n    entities: []\n",
        );
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/by-status.yaml",
            PAGE,
        );
        write(
            dir.path(),
            ".oxplow/extensions/review/bin/sync.sh",
            "#!/bin/sh\n",
        );
        let e = &project_extensions(dir.path())[0];
        assert_eq!(e.collectors.len(), 1, "{:?}", e.errors);
        assert_eq!(e.collectors[0].entities[0].view, "v_review_pr");
        assert_eq!(e.errors.len(), 1, "{:?}", e.errors);
        assert!(
            e.errors[0].contains("extension.yaml") && e.errors[0].contains("runtime"),
            "{:?}",
            e.errors
        );
        assert_eq!(e.page_files.len(), 1);
    }

    /// A check stands an empty view in for an entity no sync has filled
    /// yet: a page over it checks clean before its first sync.
    #[tokio::test]
    async fn a_check_stands_an_empty_view_in_for_an_uncollected_entity() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/gh/extension.yaml",
            "manifest: 2\nname: gh\nintent:\n  purpose: test\npermissions: [process.run]\ncollectors:\n  - id: prs\n    runtime: exec\n    entry: sync.sh\n    entities:\n      - { name: pr, key: number, columns: { number: int } }\n",
        );
        write(dir.path(), ".oxplow/extensions/gh/sync.sh", "#!/bin/sh\n");
        write(
            dir.path(),
            ".oxplow/extensions/gh/pages/all.yaml",
            &viz_page("title: All\n", "SELECT number FROM v_gh_pr", ""),
        );
        let e = validate_extension(&layer().await, &cat(), dir.path(), "gh", None)
            .await
            .unwrap();
        assert!(e.errors.is_empty(), "{:?}", e.errors);
    }
    const EXT_V2: &str = "manifest: 2\nname: review\ndescription: Review helpers\nintent:\n  purpose: Review agent work\n  examples:\n    - { name: one, input: {}, expect: {} }\n";

    fn only(root: &Path, name: &str) -> Extension {
        load_extensions(root)
            .into_iter()
            .find(|e| e.name == name && e.origin == "project")
            .unwrap()
    }

    /// A contribution is named by its extension's namespace, not its
    /// name: moving one between extensions that share a namespace keeps
    /// its id, and so what is stored under it. A bare ref is the
    /// namespace's.
    #[test]
    fn a_page_is_named_by_its_extensions_namespace() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/acme-tools/extension.yaml",
            "manifest: 2\nname: acme-tools\nintent:\n  purpose: test\n",
        );
        write(
            dir.path(),
            ".oxplow/extensions/acme-tools/pages/tasks.yaml",
            PAGE,
        );
        let e = only(dir.path(), "acme-tools");
        assert!(e.errors.is_empty(), "{}", shown_errors(&e));
        assert_eq!(e.page_files[0].id, "acme_tools/tasks");
        assert_eq!(e.page_files[0].extension, "acme-tools");
    }

    #[test]
    fn a_v2_manifest_needs_an_intent_and_says_where() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/review/extension.yaml",
            "manifest: 2\nname: review\n",
        );
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/tasks.yaml",
            PAGE,
        );
        let e = only(dir.path(), "review");
        assert_eq!(e.manifest_version, 2);
        assert!(
            e.errors.iter().any(|m| {
                let line = e.shown(m);
                line.starts_with(".oxplow/extensions/review/extension.yaml:1:")
                    && line.contains("`intent` is required")
            }),
            "{:?}",
            e.errors
        );
        // The pages still load: an intent problem is the manifest's.
        assert_eq!(e.page_files.len(), 1);
        // A clean v2 manifest has no errors and no warnings.
        write(
            dir.path(),
            ".oxplow/extensions/review/extension.yaml",
            EXT_V2,
        );
        let e = only(dir.path(), "review");
        assert!(
            e.errors.is_empty() && e.warnings.is_empty(),
            "{:?} {:?}",
            e.errors,
            e.warnings
        );
        assert_eq!(e.intent.as_ref().unwrap().purpose, "Review agent work");
    }

    /// A `see_also:` page of the page's own extension that isn't in `pages/`
    /// is an error and drops that page; one of another extension that is not
    /// loaded is a warning and the page stays. A bare slug is the extension's own.
    #[test]
    fn see_also_names_a_page_that_is_there() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/review/extension.yaml",
            EXT_V2,
        );
        let page = |see_also: &str| {
            format!("title: T\nloaders:\n  q: {{ rows: [{{ a: 1 }}] }}\nview: {{ viz: table, from: q }}\nsee_also:\n  - {see_also}\n")
        };
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/tasks.yaml",
            &page("{ page: tasks-too }"),
        );
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/tasks-too.yaml",
            &page("{ page: nope }"),
        );
        let e = only(dir.path(), "review");
        assert!(
            e.errors.iter().any(|m| m.contains("see_also names `review/nope`, which isn't one of this extension's pages, parts or queries")),
            "{:?}",
            e.errors
        );
        assert_eq!(
            e.page_files.len(),
            1,
            "the page that names a missing one is dropped"
        );
        assert!(
            matches!(
                &e.page_files[0].see_also[0],
                crate::pages::schema::SeeAlsoDecl::Page { page, .. } if page == "review/tasks-too"
            ),
            "a bare slug is qualified"
        );
    }

    #[test]
    fn a_slot_mount_to_a_missing_page_names_its_line() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = format!("{EXT_V2}ui:\n  mounts:\n    - {{ page: tasks, at: oxplow/diff.file-header }}\n    - {{ page: nope, at: oxplow/diff.file-header }}\n");
        write(
            dir.path(),
            ".oxplow/extensions/review/extension.yaml",
            &manifest,
        );
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/tasks.yaml",
            PAGE,
        );
        let e = only(dir.path(), "review");
        assert_eq!(e.ui.page_slots.len(), 1, "{:?}", e.errors);
        let err = e
            .errors
            .iter()
            .find(|m| {
                m.contains("mounts `nope`, which isn't one of this extension's pages or parts")
            })
            .unwrap_or_else(|| panic!("{:?}", e.errors));
        assert!(
            e.shown(err)
                .starts_with(".oxplow/extensions/review/extension.yaml:11:"),
            "{err:?}"
        );
    }

    /// A manifest says its version, or it doesn't load — there is
    /// no v1 reader any more.
    #[test]
    fn a_manifest_without_a_version_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/review/extension.yaml",
            "name: review\ndescription: Review helpers\n",
        );
        let e = only(dir.path(), "review");
        assert!(
            e.errors
                .iter()
                .any(|m| m.contains("extension.yaml:1") && m.contains("`manifest: 2` is required")),
            "{:?}",
            e.errors
        );
        assert!(e.intent.is_none());
    }

    /// The tally extension: a starlark collector declaring entity `thing`,
    /// a dataset over it, pages over both, and a command reading the dataset.
    fn write_tally(root: &Path, script: &str) {
        write(
            root,
            ".oxplow/extensions/tally/extension.yaml",
            "manifest: 2
name: tally
intent: { purpose: x, examples: [{ name: a }] }
collectors:
  - id: things
    runtime: starlark
    entry: collectors/things.star
    input: \"SELECT uri FROM v_thread\"
    entities:
      - { name: thing, key: id, columns: { id: int, label: text } }
datasets:
  - name: labelled
    version: 1
    description: Labelled things.
    fields:
      - { name: id, type: INTEGER, doc: The thing. }
      - { name: label, type: TEXT, doc: Its label. }
commands:
  - name: thing.note
    summary: Note a thing.
    input_schema: { type: object, required: [id], properties: { id: { type: integer } } }
    entry: handlers/note.star
",
        );
        write(
            root,
            ".oxplow/extensions/tally/collectors/things.star",
            script,
        );
        write(
            root,
            ".oxplow/extensions/tally/datasets/labelled.sql",
            "SELECT id, label FROM ref('thing') WHERE label IS NOT NULL\n",
        );
        write(
            root,
            ".oxplow/extensions/tally/handlers/note.star",
            "def transform(x):\n    return {\"commands\": []}\n",
        );
        write(
            root,
            ".oxplow/extensions/tally/pages/labelled.yaml",
            &viz_page(
                "title: Labelled\n",
                "SELECT id, label FROM v_tally_labelled",
                "",
            ),
        );
        write(
            root,
            ".oxplow/extensions/tally/pages/things.yaml",
            &viz_page("title: Things\n", "SELECT id, label FROM v_tally_thing", ""),
        );
    }

    /// P7.C6: a check sees what the extension declares before it ever ran
    /// or published — its collectors' entities (empty stand-ins) and its
    /// own datasets (compiled for the check) — from its pages (and its
    /// commands' examples' reads), on a database that has neither.
    #[tokio::test]
    async fn a_check_sees_the_extensions_own_datasets_and_unsynced_entities() {
        let dir = tempfile::tempdir().unwrap();
        write_tally(
            dir.path(),
            "def transform(x):\n    return {\"entities\": {\"thing\": []}}\n",
        );
        let v = validate_extension(&layer().await, &cat(), dir.path(), "tally", None)
            .await
            .unwrap();
        assert!(v.errors.is_empty(), "{:?}", v.errors);

        // Still a real check: a column the dataset doesn't have is an error.
        write(
            dir.path(),
            ".oxplow/extensions/tally/pages/labelled.yaml",
            &viz_page(
                "title: Labelled\n",
                "SELECT id, colour FROM v_tally_labelled",
                "",
            ),
        );
        let v = validate_extension(&layer().await, &cat(), dir.path(), "tally", None)
            .await
            .unwrap();
        let errs = shown_errors(&v);
        assert!(errs.contains("colour"), "{errs}");
    }

    /// P7.C6: a starlark collector's script is parsed at load — one that
    /// doesn't define `transform` is an error at the collector's line.
    #[test]
    fn a_collector_script_without_transform_is_an_error_at_its_line() {
        let dir = tempfile::tempdir().unwrap();
        write_tally(dir.path(), "def other(x):\n    return {}\n");
        let ext = only(dir.path(), "tally");
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("extension.yaml:5:")
                && errs.contains("collector `things`")
                && errs.contains("must define `transform`"),
            "{errs}"
        );
    }

    /// An effect or a command may declare `needs: [ai.discover]`: it loads
    /// and its script can ask whether a model serves a role.
    #[test]
    fn a_script_can_declare_ai_discover() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join(".oxplow/extensions/x");
        std::fs::create_dir_all(dir.join("effects")).unwrap();
        std::fs::create_dir_all(dir.join("commands")).unwrap();
        std::fs::write(
            dir.join("extension.yaml"),
            "manifest: 2\nname: x\nintent:\n  purpose: p\npermissions: [ai.compute]\neffects:\n  - { id: e, summary: s, on: [thread.closed], entry: effects/e.star, needs: [ai.discover] }\ncommands:\n  - { name: c.go, summary: s, entry: commands/c.star, needs: [ai.discover], input_schema: { type: object, additionalProperties: false } }\n",
        )
        .unwrap();
        let script = "def transform(x):\n    r = scope(\"ai.discover\", {\"role\": \"summarize\"})\n    if not r[\"dataset\"]:\n        return {\"skip\": r[\"problem\"]}\n    return {\"commands\": []}\n";
        std::fs::write(dir.join("effects/e.star"), script).unwrap();
        std::fs::write(dir.join("commands/c.star"), script).unwrap();
        let ext = load_extensions(d.path())
            .into_iter()
            .find(|e| e.name == "x")
            .unwrap();
        assert_eq!(ext.errors, Vec::<Diagnostic>::new());
        assert_eq!(ext.effects.len(), 1);
        assert_eq!(ext.commands.len(), 1);
    }

    /// `ai_profiles:` load into the extension, each as a contribution
    /// `<ext>/ai_profile/<id>`, and a mistake is an error at its line.
    #[test]
    fn ai_profiles_load_and_are_described() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".oxplow/extensions/x")).unwrap();
        let manifest = "manifest: 2\nname: x\nintent:\n  purpose: p\nai_profiles:\n  - { id: review, description: Reviews., fallback: summarize, features: [tool_calling] }\n  - { id: bad, description: x, fallback: huge }\n";
        std::fs::write(
            d.path().join(".oxplow/extensions/x/extension.yaml"),
            manifest,
        )
        .unwrap();
        let ext = load_extensions(d.path())
            .into_iter()
            .find(|e| e.name == "x")
            .unwrap();
        assert_eq!(ext.ai_profiles.len(), 1, "{:?}", ext.errors);
        assert_eq!(ext.ai_profiles[0].id, "review");
        assert!(
            ext.errors
                .iter()
                .any(|e| e.contains("extension.yaml:7:") && e.contains("`fallback` is `default`")),
            "{:?}",
            ext.errors
        );
        let described: Vec<String> = ext
            .contributions
            .iter()
            .map(|c| c.id.to_string())
            .filter(|id| id.contains("ai_profile"))
            .collect();
        assert_eq!(described, ["oxplow:oxplow/ai_profile?ai_profile=x/review"]);
    }

    /// Every command an agent is offered — core's, oxplow-foundation's and
    /// oxplow-bundled's — declares an example input beside its schema, and the
    /// example fits: an agent reads a whole right input instead of guessing a
    /// shape field by field (`.context/commands.md` "Exposure to agents").
    #[tokio::test(flavor = "multi_thread")]
    async fn every_command_an_agent_is_offered_has_an_example_that_fits() {
        let dir = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(dir.path()).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "test").unwrap();
        config.set_str("user.email", "test@example.com").unwrap();
        let services = crate::Services::in_memory(dir.path()).await.unwrap();
        let offered = services.commands.list(&oxplow_domain::Actor::Agent {
            session_id: None,
            thread_id: Some(oxplow_domain::ThreadId::new(7)),
            stream_id: None,
        });
        assert!(offered.len() > 40, "{}", offered.len());
        let mut missing = Vec::new();
        let mut misfit = Vec::new();
        for spec in &offered {
            match oxplow_domain::commands::schema_example(&spec.input_schema) {
                None => missing.push(spec.id.clone()),
                Some(example) => {
                    let validator =
                        oxplow_domain::InputValidator::compile(&spec.input_schema).unwrap();
                    if let Err(err) = validator.check(example) {
                        misfit.push(format!("{}: {err}", spec.id));
                    }
                }
            }
        }
        assert!(missing.is_empty(), "no example: {missing:#?}");
        assert!(misfit.is_empty(), "example doesn't fit: {misfit:#?}");
    }

    /// `oxplow-foundation` is oxplow's own commands over the scopes'
    /// operations; `oxplow-bundled` is what's been reviewed so far. Everything
    /// shipped loads clean and every page's SQL runs.
    #[tokio::test]
    async fn the_bundled_extensions_ship_and_load_clean() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::switch_on_always(dir.path());
        let exts = load_extensions(dir.path());
        let bundled: Vec<&Extension> = exts.iter().filter(|e| e.origin == "bundled").collect();
        let mut shipped: Vec<&str> = crate::bundled_extensions::BUNDLED
            .iter()
            .map(|b| b.name)
            .collect();
        shipped.sort_unstable();
        assert_eq!(
            bundled.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            shipped
        );
        let ext = |name: &str| *bundled.iter().find(|e| e.name == name).unwrap();
        let foundation = ext("oxplow-foundation");
        assert!(foundation.errors.is_empty(), "{:?}", foundation.errors);
        assert!(foundation.warnings.is_empty(), "{:?}", foundation.warnings);
        assert_eq!(foundation.namespace, "oxplow");
        // Foundation's commands are all core's ops: no script among them.
        let scripts: Vec<&str> = foundation
            .commands
            .iter()
            .filter(|c| {
                !matches!(
                    c.handler,
                    crate::extension::extension_commands::CommandHandler::Scope { .. }
                )
            })
            .map(|c| c.name.as_str())
            .collect();
        assert!(scripts.is_empty(), "{scripts:?}");
        // The agent harnesses and AI providers core runs are
        // foundation's declarations — many of each, all active.
        let declared = |capability: &str| {
            foundation
                .implementations
                .iter()
                .filter(|d| d.capability == capability)
                .map(|d| d.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(declared("agent_harness"), ["claude", "codex", "opencode"]);
        assert_eq!(
            declared("ai_provider"),
            [
                "anthropic",
                "openai",
                "openai_compatible",
                "openrouter",
                "gemini",
                "mistral",
                "groq",
                "deepseek",
                "xai",
                "ollama",
                "llamacpp",
                "typesafe"
            ]
        );
        let b = ext("oxplow-bundled");
        assert!(b.errors.is_empty(), "{:?}", b.errors);
        assert_eq!(b.namespace, "oxplow");
        let commands: Vec<&str> = b.commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            commands,
            [
                "oxplow.tasks.clear_finished",
                "oxplow.forge.github",
                "oxplow.forge.gitlab",
                "oxplow.forge.bitbucket",
                "oxplow.forge.copy_link",
                "oxplow.tasks.assign",
                "oxplow.tasks.reorder"
            ]
        );
        let mut datasets: Vec<&str> = b.datasets.iter().map(|m| m.decl.name.as_str()).collect();
        datasets.sort_unstable();
        assert_eq!(
            datasets,
            [
                "change_co_change",
                "change_interest",
                "co_change_pair",
                "commit_task",
                "contribution_repair",
                "deviation",
                "finished_cleared",
                "knowledge_page",
                "knowledge_read",
                "knowledge_ref",
                "knowledge_touch",
                "request_link",
                "review_change_name",
                "review_check",
                "review_signal",
                "review_signal_api",
                "review_signal_dependencies",
                "review_signal_duplication",
                "review_signal_findings",
                "review_signal_harness",
                "review_signal_history",
                "review_signal_scope",
                "review_signal_sensitive",
                "review_signal_shape",
                "review_signal_shown",
                "review_signal_tests",
                "review_signal_unused",
                "review_signal_verification",
                "search_knowledge",
                "search_task",
                "session_task_badge",
                "snapshot_work_badge",
                "struggle",
                "task",
                "task_comment",
                "task_link",
                "thread_tasks",
                "thread_work_badge"
            ]
        );
        // Every shipped page's SQL and advisory runs against a real schema
        // (a running oxplow's, whose live views read its services) — its
        // own datasets compiled for the check, nothing published — and every
        // viz node's columns are its loader's.
        let svc = services(dir.path()).await;
        for name in shipped {
            let v = validate_extension(&svc.sql, &svc.extension_catalog, dir.path(), name, None)
                .await
                .unwrap();
            assert!(v.errors.is_empty(), "{name}: {:#?}", v.errors);
        }
    }

    /// The task tracker and knowledge are foundation's data and the agent's
    /// tools, with no screens of its own: a task or knowledge link opens the
    /// generic resource page, and no menu offers a form that isn't there.
    #[test]
    fn foundation_has_no_task_or_knowledge_ui() {
        let dir = tempfile::tempdir().unwrap();
        let exts = load_extensions(dir.path());
        let ext = |name: &str| exts.iter().find(|e| e.name == name).unwrap();
        let foundation = ext("oxplow-foundation");
        for resource in ["oxplow/task", "oxplow/knowledge"] {
            let renders = |e: &Extension| {
                e.page_files
                    .iter()
                    .filter(|p| p.renders.iter().any(|r| r == resource))
                    .map(|p| p.id.clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(renders(foundation), Vec::<String>::new(), "{resource}");
        }
        let scope_of = |c: &crate::extension::extension_commands::ExtensionCommand| match &c.handler
        {
            crate::extension::extension_commands::CommandHandler::Scope { scope, .. } => {
                scope.clone()
            }
            _ => String::new(),
        };
        let person_facing = |e: &Extension| {
            e.commands
                .iter()
                .filter(|c| c.ui.is_some())
                .filter(|c| {
                    let scope = scope_of(c);
                    ["tasks.", "knowledge."]
                        .iter()
                        .any(|s| scope.starts_with(s))
                })
                .map(|c| c.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(person_facing(foundation), Vec::<String>::new());
        for slug in [
            "tasks",
            "board",
            "backlog",
            "knowledge-index",
            "hand-off",
            "new-task",
        ] {
            assert!(
                foundation.page_files.iter().all(|p| p.slug != slug),
                "foundation still has {slug}"
            );
        }
    }

    /// An extension sitting in `.oxplow/extensions/` that the project turned
    /// off loads empty, and what it declares (here, things it may not) stops
    /// nothing else: it is listed so Settings can turn it on.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_source_the_project_turned_off_stays_off() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/holder/extension.yaml",
            "manifest: 2\nname: holder\nnamespace: oxplow\nintent:\n  purpose: test\n\
             commands:\n  - { name: x.y, summary: A command., scope: nope.read, op: read }\n",
        );
        write(
            dir.path(),
            ".oxplow/project.yaml",
            "oxplow.extensions.holder.enabled: false\n",
        );
        let exts = load_extensions(dir.path());
        let holder = exts.iter().find(|e| e.name == "holder").unwrap();
        assert!(!holder.enabled);
        assert!(holder.commands.is_empty());
        let svc = services(dir.path()).await;
        crate::test_fixtures::activate(&svc).await;
    }

    /// Foundation keeps data, resource views, the basic git screens and the
    /// agent's tools. Screens a person opens by choice (Dashboards,
    /// Timeline, the Metrics list) aren't here, and the only custom component
    /// foundation keeps is the hand-written Integrations area.
    #[test]
    fn foundation_has_no_dashboards_index_timeline_or_metrics_list() {
        let dir = tempfile::tempdir().unwrap();
        let exts = load_extensions(dir.path());
        let ext = |name: &str| exts.iter().find(|e| e.name == name).unwrap();
        let foundation = ext("oxplow-foundation");
        for slug in [
            "dashboards",
            "timeline",
            "metrics-recorded",
            "metrics-slices",
        ] {
            assert!(
                foundation.page_files.iter().all(|p| p.slug != slug),
                "foundation still has {slug}"
            );
        }
        let components: Vec<&str> = foundation
            .custom_components
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(components, ["integrations"]);
        // Making a dashboard is the bare product; the launcher lists them.
        assert!(foundation
            .commands
            .iter()
            .any(|c| c.name == "oxplow.extension.new_dashboard" && c.ui.is_some()));
    }

    #[test]
    fn a_name_starts_with_a_letter() {
        for ok in ["review", "review-notes", "a1", "x"] {
            assert!(is_valid_name(ok), "{ok}");
        }
        // `1x` would be the command namespace `1x`, which no command
        // name can have.
        for bad in ["1x", "9-lives", "", "-a", "a-", "a--b", "A", "a_b"] {
            assert!(!is_valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn bundled_names_are_reserved() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/oxplow-bundled/extension.yaml",
            "manifest: 2\nname: oxplow-bundled\nintent:\n  purpose: test\n",
        );
        let exts = load_extensions(dir.path());
        let named: Vec<&Extension> = exts.iter().filter(|e| e.name == "oxplow-bundled").collect();
        // A source under a bundled name is never loaded: the bundled one
        // is the only one.
        assert_eq!(named.len(), 1);
        assert_eq!(named[0].origin, "bundled");
    }

    /// A mount's slot is `<extension>/<page>.<slot>`, and its page one of
    /// the extension's own.
    #[test]
    fn slots_must_name_a_known_slot_and_an_existing_page() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/mine/extension.yaml",
            "manifest: 2\nname: mine\nintent:\n  purpose: test\nui:\n  mounts:\n    - { page: nope, at: acme/host.sections }\n    - { page: a, at: sidebar }\n    - { page: a, at: acme/host.sections }\n",
        );
        write(
            dir.path(),
            ".oxplow/extensions/mine/pages/a.yaml",
            &viz_page("params: [{ name: path }]\n", "SELECT :path AS p", ""),
        );
        let e = load_extensions(dir.path())
            .into_iter()
            .find(|e| e.name == "mine")
            .unwrap();
        let mounted: Vec<(String, &str)> =
            e.ui.page_slots
                .iter()
                .map(|s| (format!("{}.{}", s.host, s.slot), s.page.as_str()))
                .collect();
        assert_eq!(mounted, [("acme/host.sections".to_string(), "mine/a")]);
        assert_eq!(e.errors.len(), 2, "{:?}", e.errors);
        assert!(e.errors.iter().any(|m| m.contains("nope")));
        assert!(e.errors.iter().any(|m| m.contains("sidebar")));
    }

    /// Another extension mounts its page at a page's slot
    /// (`<extension>/<page>.<slot>`), placed by its `at`; a slot named
    /// without its page is an unknown slot and goes.
    #[test]
    fn an_extension_mounts_a_page_at_another_extensions_page_slot() {
        let dir = tempfile::tempdir().unwrap();
        let ext_yaml = |name: &str, tail: &str| {
            format!("manifest: 2\nname: {name}\nintent:\n  purpose: x\n  examples: [{{ name: a }}]\n{tail}")
        };
        write(
            dir.path(),
            ".oxplow/extensions/base/extension.yaml",
            &ext_yaml("base", ""),
        );
        write(
            dir.path(),
            ".oxplow/extensions/base/pages/page.yaml",
            "title: Page\nparams: [{ name: stream_id }]\nloaders:\n  a: { sql: \"SELECT :stream_id AS n\" }\n  b: { sql: \"SELECT 2 AS n\" }\nview:\n  stack:\n    - { title: A, viz: number, from: a }\n    - { slot: sections }\n    - { title: B, viz: number, from: b }\n",
        );
        write(
            dir.path(),
            ".oxplow/extensions/addon/extension.yaml",
            &ext_yaml(
                "addon",
                "ui:\n  mounts:\n    - { page: extra, at: base/page.sections, position: { after: a }, title: More }\n    - { page: extra, at: page.sections }\n",
            ),
        );
        write(
            dir.path(),
            ".oxplow/extensions/addon/pages/extra.yaml",
            &viz_page(
                "title: Extra\nparams: [{ name: stream_id }]\n",
                "SELECT :stream_id AS n",
                "",
            ),
        );
        let base = only(dir.path(), "base");
        assert!(base.errors.is_empty(), "{:?}", base.errors);
        let addon = only(dir.path(), "addon");
        assert_eq!(
            addon.ui.page_slots,
            vec![PageSlot {
                host: "base/page".into(),
                slot: "sections".into(),
                page: "addon/extra".into(),
                at: Some(SlotAt::After { after: "a".into() }),
                title: Some("More".into()),
                size: None,
            }]
        );
        let errs = shown_errors(&addon);
        assert!(
            errs.contains("`at: page.sections` is neither a page's slot"),
            "{errs}"
        );
    }

    /// The documented examples in `examples/extensions/` load cleanly, so
    /// a format change can't silently break what the guide tells people to
    /// copy.
    #[test]
    fn documented_examples_load_without_errors() {
        let examples =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/extensions");
        let names: Vec<String> = std::fs::read_dir(&examples)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert!(!names.is_empty());
        for name in names {
            let ext = load_one(&Disk(examples.join(&name)), &name, &name, "project");
            assert!(ext.errors.is_empty(), "{name}: {:?}", ext.errors);
            // The github example's pull requests are a resource of its own.
            if name == "github" {
                let resources: Vec<String> = ext
                    .resources
                    .iter()
                    .map(|r| r.decl.name.to_string())
                    .collect();
                assert_eq!(resources, vec!["github/pr"]);
            }
        }
    }

    /// One project extension `x` with the given page files and
    /// extension.yaml tail; returns its load result.
    fn load_x(files: &[(&str, &str)], manifest_tail: &str) -> (tempfile::TempDir, Extension) {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/x/extension.yaml",
            &if manifest_tail.starts_with("manifest:") {
                format!("name: x\n{manifest_tail}")
            } else {
                format!("manifest: 2\nname: x\nintent:\n  purpose: test\n{manifest_tail}")
            },
        );
        for (slug, body) in files {
            write(
                dir.path(),
                &format!(".oxplow/extensions/x/pages/{slug}.yaml"),
                body,
            );
        }
        let ext = project_extensions(dir.path()).remove(0);
        (dir, ext)
    }

    /// Extension `x` with `files` at the given paths inside its folder (so
    /// a test can write `parts/` and `queries/` beside `pages/`).
    fn load_tree(files: &[(&str, &str)]) -> (tempfile::TempDir, Extension) {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/x/extension.yaml",
            "manifest: 2\nname: x\nintent:\n  purpose: test\n",
        );
        for (rel, body) in files {
            write(dir.path(), &format!(".oxplow/extensions/x/{rel}"), body);
        }
        let ext = project_extensions(dir.path()).remove(0);
        (dir, ext)
    }

    /// A page file is one of three kinds by its folder: `pages/` (a page
    /// with a tab), `parts/` (drawn only inside a host) and `queries/`
    /// (rows only). Each loads with its kind, and its file and source
    /// name the folder it is in.
    #[test]
    fn parts_and_queries_load_with_their_kind_and_file() {
        use crate::pages::schema::PageKind;
        let (_d, ext) = load_tree(&[
            ("pages/a.yaml", &viz_page("", "SELECT 1", "")),
            ("parts/b.yaml", &viz_page("", "SELECT 1", "")),
            (
                "queries/c.yaml",
                "title: C\nloaders:\n  rows:\n    sql: \"SELECT 1 AS value, 'one' AS label\"\n",
            ),
        ]);
        assert!(ext.errors.is_empty(), "{}", shown_errors(&ext));
        let kind = |slug: &str| page_of(&ext, slug).map(|p| p.kind);
        assert_eq!(kind("a"), Some(PageKind::Page));
        assert_eq!(kind("b"), Some(PageKind::Part));
        assert_eq!(kind("c"), Some(PageKind::Query));
        let b = page_of(&ext, "b").unwrap();
        assert!(
            b.origin.running.ends_with("parts/b.yaml"),
            "{}",
            b.origin.running
        );
        assert!(
            b.origin
                .source
                .as_deref()
                .is_some_and(|s| s.ends_with("parts/b.yaml")),
            "{:?}",
            b.origin.source
        );
        assert_eq!(b.file(), "parts/b.yaml");
        let c = page_of(&ext, "c").unwrap();
        assert!(
            c.origin.running.ends_with("queries/c.yaml"),
            "{}",
            c.origin.running
        );
        assert_eq!(c.id, "x/c");
        // The running copy's URI names the folder too.
        assert!(crate::filesystems::extensions::page_running_uri(
            "x",
            PageKind::Part,
            "b.yaml",
            "h"
        )
        .contains("path=x/parts/b.yaml"),);
    }

    /// One slug names one thing: a slug in two folders loads as neither,
    /// and the error names both files.
    #[test]
    fn a_slug_in_two_folders_loads_neither_and_says_so() {
        let (_d, ext) = load_tree(&[
            ("pages/dup.yaml", &viz_page("", "SELECT 1", "")),
            ("parts/dup.yaml", &viz_page("", "SELECT 1", "")),
            ("pages/fine.yaml", &viz_page("", "SELECT 1", "")),
        ]);
        assert!(page_of(&ext, "dup").is_none());
        assert!(page_of(&ext, "fine").is_some());
        let errs = shown_errors(&ext);
        assert!(errs.contains("pages/dup.yaml"), "{errs}");
        assert!(errs.contains("parts/dup.yaml"), "{errs}");
        assert!(errs.contains("one folder"), "{errs}");
        assert!(
            ext.errors
                .iter()
                .any(|e| e.code == "page.slug_in_two_folders"),
            "{errs}"
        );
    }

    /// Every place a page file is named from says what kind it takes
    /// (`pages::refs::RefSite`): a param's options come from a query, what
    /// is drawn inside a host is a part or a page, a link is a page, a
    /// borrowed loader may be any kind. The wrong kind is an error naming
    /// the place, the target, what it is and what the place takes.
    #[test]
    fn each_reference_site_needs_its_kind() {
        let part = viz_page("", "SELECT 1 AS value, 'a' AS label", "");
        let query = "title: Q\nloaders:\n  rows: { sql: \"SELECT 1 AS value, 'a' AS label\" }\n";
        let page = viz_page("", "SELECT 1 AS value, 'a' AS label", "");
        let cases: &[(&str, &str, Option<&str>)] = &[
            // (what the host page says, its view when not the default, the error it gets)
            ("params: [{ name: s, type: choice, options_from: part }]\n", "", Some("param `s`: `options_from` names `x/part`, a part (parts/part.yaml): it takes a query (queries/)")),
            ("params: [{ name: s, type: choice, options_from: query }]\n", "", None),
            ("params: [{ name: s, type: choice, options_from: page }]\n", "", Some("it takes a query (queries/)")),
            ("", "view:\n  stack:\n    - { id: t, title: T, viz: table, from: q }\n    - { id: e, title: E, embed: { page: query } }\n", Some("node `e`: `embed` names `x/query`, a query (queries/query.yaml): it takes a part (parts/) or a page (pages/)")),
            ("", "view:\n  stack:\n    - { id: t, title: T, viz: table, from: q }\n    - { id: e, title: E, embed: { page: part } }\n", None),
            ("", "view:\n  stack:\n    - { id: t, title: T, viz: table, from: q }\n    - { id: e, title: E, embed: { page: page } }\n", None),
            ("", "view: { viz: table, from: q, columns: [{ key: a, expand: query }] }\n", Some("column `a`: `expand` names `x/query`")),
            ("see_also: [{ page: part }]\n", "", Some("see_also names `x/part`, a part (parts/part.yaml): it takes a page (pages/)")),
            ("see_also: [{ page: page }]\n", "", None),
            ("", "view:\n  stack:\n    - { id: t, title: T, link: part, viz: table, from: q }\n", Some("node `t`: `link` names `x/part`")),
            ("", "view:\n  stack:\n    - { id: t, title: T, link: page, viz: table, from: q }\n", None),
            ("loaders:\n  q: { page: part, loader: q }\n  b: { page: query, loader: rows }\n  c: { page: page, loader: q }\n", "view: { viz: table, from: q }\n", None),
        ];
        for (head, body, want) in cases {
            let host = if body.is_empty() {
                viz_page(head, "SELECT 1 AS a", "")
            } else if head.starts_with("loaders:") {
                format!("title: T\n{head}{body}")
            } else {
                format!("title: T\n{head}loaders:\n  q: {{ sql: 'SELECT 1 AS a' }}\n{body}")
            };
            let (_d, ext) = load_tree(&[
                ("pages/host.yaml", &host),
                ("pages/page.yaml", &page),
                ("parts/part.yaml", &part),
                ("queries/query.yaml", query),
            ]);
            let errs = shown_errors(&ext);
            match want {
                Some(text) => {
                    assert!(
                        page_of(&ext, "host").is_none(),
                        "{head}{body}: loaded\n{errs}"
                    );
                    assert!(errs.contains(text), "{head}{body}:\n{errs}");
                    assert!(errs.contains("pages/host.yaml"), "{errs}");
                }
                None => assert!(page_of(&ext, "host").is_some(), "{head}{body}:\n{errs}"),
            }
        }
    }

    /// An `embed` and a `{ page, loader }` loader name a page file that
    /// must exist, as every other reference does; and a bare slug at any
    /// site is qualified as this extension's.
    #[test]
    fn an_embed_and_a_page_loader_must_name_a_page_that_exists() {
        let (_d, ext) = load_tree(&[
            (
                "pages/a.yaml",
                "title: A\nloaders:\n  q: { sql: 'SELECT 1 AS a' }\nview:\n  stack:\n    - { id: t, title: T, viz: table, from: q }\n    - { id: e, title: E, embed: { page: nowhere } }\n",
            ),
            (
                "pages/b.yaml",
                "title: B\nloaders:\n  q: { page: gone, loader: q }\nview: { viz: table, from: q }\n",
            ),
            (
                "pages/c.yaml",
                "title: C\nparams: [{ name: s, type: choice, options_from: opts }]\nloaders:\n  q: { page: c2, loader: q }\nview:\n  stack:\n    - { id: t, title: T, viz: table, from: q }\n    - { id: e, title: E, embed: { page: c2 } }\n    - { id: f, title: F, viz: form, form: { command: oxplow.task.create, choices: { state: opts } } }\n",
            ),
            ("pages/c2.yaml", &viz_page("", "SELECT 1 AS a", "")),
            ("queries/opts.yaml", "title: O\nloaders:\n  rows: { sql: \"SELECT 1 AS value, 'a' AS label\" }\n"),
        ]);
        let errs = shown_errors(&ext);
        assert!(
            page_of(&ext, "a").is_none() && page_of(&ext, "b").is_none(),
            "{errs}"
        );
        assert!(errs.contains("node `e`: `embed` names `x/nowhere`, which isn't one of this extension's pages, parts or queries"), "{errs}");
        assert!(errs.contains("loader `q`: `page` names `x/gone`, which isn't one of this extension's pages, parts or queries"), "{errs}");
        let c = page_of(&ext, "c").unwrap_or_else(|| panic!("{errs}"));
        // The page's params, its loaders, then each node's: a viz node carries
        // the page's params again, so `opts` is named once per viz node too.
        let refs: Vec<String> = crate::pages::refs::refs(c)
            .into_iter()
            .map(|(_, t)| t)
            .collect();
        assert_eq!(
            refs,
            ["x/opts", "x/c2", "x/opts", "x/c2", "x/opts", "x/opts"],
            "{refs:?}"
        );
    }

    /// A panel's body, collapsed, count and badge are drawn in the rail:
    /// a part or a page, never a query. A slot mount likewise.
    #[test]
    fn a_panel_and_a_mount_take_a_part_or_a_page_never_a_query() {
        let query = "title: Q\nloaders:\n  rows: { sql: \"SELECT 1 AS value, 'a' AS label\" }\n";
        let part = "title: P\nbadge: { loader: q }\nparams: [{ name: stream_id }]\nloaders:\n  q: { sql: 'SELECT :stream_id AS n' }\nview: { viz: number, from: q }\n";
        let (_d, ext) = load_tree(&[
            ("parts/body.yaml", part),
            ("pages/body-page.yaml", part),
            ("queries/count.yaml", query),
            ("parts/mounted.yaml", &viz_page("", "SELECT 1 AS a", "")),
            ("queries/q.yaml", query),
            (
                "extension.yaml",
                "manifest: 2\nname: x\nintent:\n  purpose: test\npanels:\n  - { id: one, title: One, data_scope: stream, body: body, count: body-page }\n  - { id: two, title: Two, data_scope: stream, body: body-page, count: count }\nui:\n  mounts:\n    - { page: mounted, at: oxplow/commit.sections }\n    - { page: q, at: oxplow/commit.sections }\n",
            ),
        ]);
        let errs = shown_errors(&ext);
        assert_eq!(ext.panels.len(), 1, "{errs}");
        assert!(errs.contains("panel `two`: its count names `x/count`, a query (queries/count.yaml): it takes a part (parts/) or a page (pages/)"), "{errs}");
        assert_eq!(ext.ui.page_slots.len(), 1, "{errs}");
        assert!(
            errs.contains("the mount names `x/q`, a query (queries/q.yaml)"),
            "{errs}"
        );
    }

    /// A reference into another extension is checked once every extension
    /// is loaded: the wrong kind drops the page with an error; a target no
    /// enabled extension has is a warning, since the other may only be off.
    #[test]
    fn a_reference_into_another_extension_is_checked_once_the_catalog_is_whole() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            ".oxplow/extensions/y/extension.yaml",
            "manifest: 2\nname: y\nintent:\n  purpose: test\n",
        );
        write(
            root,
            ".oxplow/extensions/y/queries/opts.yaml",
            "title: O\nloaders:\n  rows: { sql: \"SELECT 1 AS value, 'a' AS label\" }\n",
        );
        write(
            root,
            ".oxplow/extensions/y/parts/section.yaml",
            &viz_page("", "SELECT 1 AS a", ""),
        );
        write(
            root,
            ".oxplow/extensions/x/extension.yaml",
            "manifest: 2\nname: x\nintent:\n  purpose: test\n",
        );
        write(root, ".oxplow/extensions/x/pages/ok.yaml", &viz_page("params: [{ name: s, type: choice, options_from: y/opts }]\nsee_also: [{ page: oxplow/tasks }]\n", "SELECT 1 AS a", ""));
        write(
            root,
            ".oxplow/extensions/x/pages/wrong.yaml",
            &viz_page(
                "params: [{ name: s, type: choice, options_from: y/section }]\n",
                "SELECT 1 AS a",
                "",
            ),
        );
        write(
            root,
            ".oxplow/extensions/x/pages/gone.yaml",
            &viz_page(
                "params: [{ name: s, type: choice, options_from: y/nowhere }]\n",
                "SELECT 1 AS a",
                "",
            ),
        );
        let exts = project_extensions(root);
        let x = exts.iter().find(|e| e.name == "x").unwrap();
        let errs = shown_errors(x);
        assert!(page_of(x, "ok").is_some(), "{errs}");
        assert!(page_of(x, "gone").is_some(), "{errs}");
        assert!(page_of(x, "wrong").is_none(), "{errs}");
        assert!(errs.contains("pages/wrong.yaml") && errs.contains("param `s`: `options_from` names `y/section`, a part of another extension: it takes a query (queries/)"), "{errs}");
        let warns: Vec<String> = x.warnings.iter().map(|w| x.shown(w)).collect();
        assert!(
            warns.iter().any(|w| w.contains("pages/gone.yaml")
                && w.contains(
                    "`options_from` names `y/nowhere`, which isn't loaded; it shows nowhere"
                )),
            "{warns:?}"
        );
        assert!(x.warnings.iter().any(|w| w.code == "page.ref_not_loaded"));
    }

    /// A page that greps repo files needs `files.read` in its extension's
    /// `permissions:`: the extension doesn't load without it.
    #[test]
    fn a_page_that_greps_needs_files_read() {
        let grep = "title: T\nloaders:\n  hits: { grep: { files: \"src/*.rs\", match: TODO } }\nview: { viz: table, from: hits }\n";
        let (_d, ext) = load_tree(&[("pages/todos.yaml", grep)]);
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("manifest.missing_permission") || errs.contains("files.read"),
            "{errs}"
        );
        assert!(
            ext.errors
                .iter()
                .any(|e| e.code == "manifest.missing_permission"
                    && e.message.contains("x/todos")
                    && e.message.contains("files.read")),
            "{errs}"
        );
    }

    /// A page whose `parse` loader takes a `file` reads repo files too.
    #[test]
    fn a_page_that_parses_a_file_needs_files_read() {
        let parse = "title: T\nloaders:\n  doc: { parse: json, file: config/app.json }\nview: { viz: table, from: doc }\n";
        let (_d, ext) = load_tree(&[("pages/cfg.yaml", parse)]);
        assert!(
            ext.errors
                .iter()
                .any(|e| e.code == "manifest.missing_permission"
                    && e.message.contains("x/cfg")
                    && e.message.contains("files.read")),
            "{}",
            shown_errors(&ext)
        );
    }

    /// Decided: another extension can't read the rows of a loader that
    /// read repo files — as a `{ page, loader }` loader, an `options_from`
    /// or a form's `choices` — but may embed the page.
    #[test]
    fn another_extension_cant_name_a_loader_that_reads_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            ".oxplow/extensions/y/extension.yaml",
            "manifest: 2\nname: y\nintent:\n  purpose: test\npermissions: [files.read]\n",
        );
        write(
            root,
            ".oxplow/extensions/y/pages/fns.yaml",
            "title: F\nloaders:\n  hits: { grep: { files: \"src/*.rs\", match: 'fn (?<name>\\w+)' } }\n  names: { sql: \"SELECT name FROM hits\" }\n  plain: { sql: \"SELECT 1 AS a\" }\nview: { viz: table, from: names }\n",
        );
        write(
            root,
            ".oxplow/extensions/y/queries/opts.yaml",
            "title: O\nloaders:\n  hits: { grep: { files: \"src/*.rs\", match: 'fn (?<value>\\w+)' } }\n  rows: { sql: \"SELECT value, value AS label FROM hits\" }\n",
        );
        write(
            root,
            ".oxplow/extensions/x/extension.yaml",
            "manifest: 2\nname: x\nintent:\n  purpose: test\n",
        );
        let borrow = |loader: &str| {
            format!("title: B\nloaders:\n  got: {{ page: y/fns, loader: {loader} }}\nview: {{ viz: table, from: got }}\n")
        };
        write(
            root,
            ".oxplow/extensions/x/pages/borrow.yaml",
            &borrow("names"),
        );
        write(
            root,
            ".oxplow/extensions/x/pages/plain.yaml",
            &borrow("plain"),
        );
        write(
            root,
            ".oxplow/extensions/x/pages/opts.yaml",
            &viz_page(
                "params: [{ name: s, type: choice, options_from: y/opts }]\n",
                "SELECT 1 AS a",
                "",
            ),
        );
        write(
            root,
            ".oxplow/extensions/x/pages/shows.yaml",
            "title: S\nview: { id: theirs, embed: { page: y/fns } }\n",
        );
        // Through another of y's pages: `y/relay#again` selects from a
        // borrowed grep, so its rows are file rows too.
        write(
            root,
            ".oxplow/extensions/y/pages/relay.yaml",
            "title: R\nloaders:\n  got: { page: y/fns, loader: hits }\n  again: { sql: \"SELECT name FROM got\" }\nview: { viz: table, from: again }\n",
        );
        write(
            root,
            ".oxplow/extensions/x/pages/relayed.yaml",
            "title: B\nloaders:\n  got: { page: y/relay, loader: again }\nview: { viz: table, from: got }\n",
        );
        let exts = project_extensions(root);
        let x = exts.iter().find(|e| e.name == "x").unwrap();
        let errs = shown_errors(x);
        assert!(page_of(x, "borrow").is_none(), "{errs}");
        assert!(page_of(x, "opts").is_none(), "{errs}");
        assert!(page_of(x, "plain").is_some(), "{errs}");
        assert!(page_of(x, "shows").is_some(), "{errs}");
        assert!(
            errs.contains("pages/borrow.yaml") && errs.contains("`y/fns#names` reads repo files"),
            "{errs}"
        );
        assert!(errs.contains("`y/opts#rows` reads repo files"), "{errs}");
        assert!(page_of(x, "relayed").is_none(), "{errs}");
        assert!(errs.contains("`y/relay#again` reads repo files"), "{errs}");
        let y = exts.iter().find(|e| e.name == "y").unwrap();
        assert!(page_of(y, "relay").is_some(), "{}", shown_errors(y));
    }

    /// A param's options may be a loader of the page itself: `options_from:
    /// '#modes'` is qualified to the page's own id, and a loader the page
    /// doesn't have is an error naming the ones it has.
    #[test]
    fn a_params_options_may_be_a_loader_of_its_own_page() {
        let page = |from: &str| {
            format!(
                "title: T\nparams: [{{ name: mode, type: choice, options_from: '{from}' }}]\nloaders:\n  modes: {{ rows: [{{ value: a, label: A }}] }}\n  shown: {{ sql: 'SELECT :mode AS mode' }}\nview: {{ viz: table, from: shown }}\n"
            )
        };
        let (_d, ext) = load_tree(&[
            ("pages/own.yaml", &page("#modes")),
            ("pages/gone.yaml", &page("#nope")),
        ]);
        let own = page_of(&ext, "own").unwrap_or_else(|| panic!("{}", shown_errors(&ext)));
        assert_eq!(own.params[0].options_from.as_deref(), Some("x/own#modes"));
        assert!(page_of(&ext, "gone").is_none());
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("param `mode`: `options_from` names `#nope`, which isn't a loader of the page (loaders: modes, shown)"),
            "{errs}"
        );
    }

    /// The dry run checks what a reference reads: a choice's source must
    /// return `value` and `label`, a field's `from` source `name`, `title`
    /// and `kind`; the error is at the param's line.
    #[tokio::test]
    async fn validate_checks_the_shape_of_what_a_reference_reads() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            ".oxplow/extensions/x/extension.yaml",
            "manifest: 2\nname: x\nintent:\n  purpose: test\n",
        );
        write(
            root,
            ".oxplow/extensions/x/queries/good.yaml",
            "title: G\nloaders:\n  rows: { sql: \"SELECT 1 AS value, 'a' AS label\" }\n",
        );
        write(
            root,
            ".oxplow/extensions/x/queries/plain.yaml",
            "title: P\nloaders:\n  rows: { sql: 'SELECT 1 AS v' }\n",
        );
        write(
            root,
            ".oxplow/extensions/x/queries/fields.yaml",
            "title: F\nloaders:\n  rows: { sql: \"SELECT 'k' AS name, 'K' AS title\" }\n",
        );
        write(
            root,
            ".oxplow/extensions/x/pages/p.yaml",
            "title: T\nparams:\n  - { name: ok, type: choice, options_from: good }\n  - { name: bad, type: choice, options_from: plain }\n  - { name: own, type: choice, options_from: '#own' }\nloaders:\n  own: { sql: 'SELECT 1 AS nope' }\n  shown: { sql: 'SELECT :ok AS ok, :bad AS bad, :own AS own' }\nview:\n  stack:\n    - { id: t, title: T, viz: table, from: shown }\n    - { id: f, title: F, viz: form, form: { command: oxplow.task.create, fields: [{ name: native, from: fields }] } }\n",
        );
        let v = validate_extension(&layer().await, &cat(), root, "x", None)
            .await
            .unwrap();
        let errs = shown_errors(&v);
        assert!(
            errs.contains("pages/p.yaml:4: param `bad`: `options_from` names `x/plain`: the rows lack `value`, `label` (columns: v)"),
            "{errs}"
        );
        assert!(
            errs.contains("pages/p.yaml:5: param `own`: `options_from` names `x/p#own`: the rows lack `value`, `label` (columns: nope)"),
            "{errs}"
        );
        assert!(
            errs.contains("form field `native`: `from` names `x/fields`: the rows lack `kind` (columns: name, title)"),
            "{errs}"
        );
        assert!(!errs.contains("`options_from` names `x/good`"), "{errs}");
    }

    /// A viz node shows its loader's rows, so it names one (`from`) that
    /// the page has; a form shows none, so it needs none.
    #[test]
    fn a_viz_node_names_its_loader_unless_it_shows_no_rows() {
        let (_d, ext) = load_x(
            &[
                (
                    "form",
                    "title: F\nview: { viz: form, form: { command: a.b.c } }\n",
                ),
                ("bare", "title: B\nview: { viz: table }\n"),
                ("stray", "title: S\nview: { viz: table, from: nope }\n"),
                (
                    "options",
                    "title: O\nloaders: { items: { sql: SELECT 1 AS id } }\nview: { viz: table, from: items, actions: [{ id: m, label: M, command: a.b.c, row: true, options_from: nope, input: { to: '{{option.value}}' } }] }\n",
                ),
            ],
            "",
        );
        assert!(node(&ext, "form").is_some(), "{:?}", ext.errors);
        let errs = shown_errors(&ext);
        for (slug, says) in [
            ("bare", "needs `from`: the loader whose rows it shows"),
            (
                "stray",
                "shows `nope`, but there is no loader `nope` in `loaders:`",
            ),
            (
                "options",
                "action `m` takes its options from `nope`, but there is no loader `nope`",
            ),
        ] {
            assert!(page_of(&ext, slug).is_none(), "{slug} loaded");
            assert!(
                errs.lines()
                    .any(|l| l.contains(&format!("{slug}.yaml")) && l.contains(says)),
                "{slug}: {errs}"
            );
        }
    }

    #[test]
    fn chart_nodes_parse_and_missing_fields_are_errors() {
        let (_d, ext) = load_x(
            &[
                (
                    "visits",
                    &viz_page(
                        "",
                        "SELECT 'a' AS day, 1 AS n",
                        "viz: bar\nchart: { x: day, y: n }\n",
                    ),
                ),
                (
                    "trend",
                    &viz_page(
                        "",
                        "SELECT 1 AS at, 2 AS v, 'm' AS s",
                        "viz: line\nchart: { x: at, y: v, series: s }\n",
                    ),
                ),
                (
                    "map",
                    &viz_page(
                        "",
                        "SELECT 'p' AS path, 3 AS churn, 'core' AS area",
                        "viz: treemap\nhierarchy: { path: path, size: churn, color: area }\n",
                    ),
                ),
                ("nobar", &viz_page("", "SELECT 1", "viz: bar\n")),
            ],
            "",
        );
        let viz = |slug: &str| node(&ext, slug);
        assert_eq!(viz("visits").unwrap().viz, Viz::Bar);
        assert_eq!(
            viz("visits").unwrap().chart.as_ref().unwrap().y.as_deref(),
            Some("n")
        );
        assert_eq!(
            viz("trend")
                .unwrap()
                .chart
                .as_ref()
                .unwrap()
                .series
                .as_deref(),
            Some("s")
        );
        assert_eq!(
            viz("map")
                .unwrap()
                .hierarchy
                .as_ref()
                .unwrap()
                .color
                .as_deref(),
            Some("area")
        );
        assert!(viz("nobar").is_none());
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("nobar.yaml") && errs.contains("`chart: { x: <column>, y: <column> }`"),
            "{errs}"
        );
    }

    /// The structure components parse their blocks, and a missing column
    /// role is refused naming the block it goes under.
    #[test]
    fn structure_nodes_parse_and_missing_roles_are_errors() {
        let (_d, ext) = load_x(
            &[
                (
                    "t",
                    &viz_page(
                        "",
                        "SELECT 1 AS id, NULL AS p, 'a' AS n",
                        "viz: tree\ntree: { id: id, parent: p, label: n }\n",
                    ),
                ),
                (
                    "tl",
                    &viz_page(
                        "",
                        "SELECT 'x' AS at, 'y' AS w",
                        "viz: timeline\ntimeline: { at: at, label: w }\n",
                    ),
                ),
                ("d", &viz_page("", "SELECT 1 AS a", "viz: detail\n")),
                (
                    "s",
                    &viz_page("", "SELECT 'a' AS l", "viz: steps\nsteps: { label: l }\n"),
                ),
                (
                    "h",
                    &viz_page(
                        "",
                        "SELECT 'f' AS p, 'working' AS a, 'working' AS b",
                        "viz: hunks\nhunks: { path: p, from: a, to: b }\n",
                    ),
                ),
                (
                    "notree",
                    &viz_page("", "SELECT 1", "viz: tree\ntree: { id: id, label: n }\n"),
                ),
                ("nohunks", &viz_page("", "SELECT 1", "viz: hunks\n")),
            ],
            "",
        );
        let viz = |slug: &str| node(&ext, slug);
        for slug in ["t", "tl", "d", "s", "h"] {
            assert!(viz(slug).is_some(), "{slug}: {:?}", ext.errors);
        }
        assert_eq!(
            viz("t").unwrap().tree.as_ref().unwrap().parent.as_deref(),
            Some("p")
        );
        assert!(viz("notree").is_none() && viz("nohunks").is_none());
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("notree") && errs.contains("`tree: { parent: <column> }`"),
            "{errs}"
        );
        assert!(
            errs.contains("nohunks")
                && errs.contains("`hunks: { path: <column>, from: <column>, to: <column> }`"),
            "{errs}"
        );
    }

    /// A viz node fills its page when its viz takes the page's whole
    /// height (a file, a diff).
    #[test]
    fn a_viz_node_says_whether_it_fills() {
        let (_d, ext) = load_x(
            &[
                (
                    "c",
                    &viz_page(
                        "",
                        "SELECT 'a.rs' AS path, 'HEAD' AS rev",
                        "viz: code\ncode: { path: path, revision: rev }\n",
                    ),
                ),
                ("t", &viz_page("", "SELECT 1 AS n", "")),
            ],
            "",
        );
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        assert!(node(&ext, "c").unwrap().fills);
        assert!(!node(&ext, "t").unwrap().fills);
    }

    /// `section` is the page's view key: no param may take it.
    #[test]
    fn section_is_the_pages_view_key_not_a_param() {
        let (_d, ext) = load_x(
            &[(
                "a",
                &viz_page(
                    "params: [{ name: section, default: x }]\n",
                    "SELECT :section AS n",
                    "",
                ),
            )],
            "",
        );
        assert!(ext.page_files.is_empty());
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("`section` is the page's view key (`#section=`): rename the param"),
            "{errs}"
        );
    }

    /// A lazy tree (`tree.lazy: <param>`, `tree.branch: <column>`) runs one
    /// level at a time: its param needs a default (the top level) and can't
    /// be one the context supplies; `branch` says which rows open; a
    /// column that `select`s the lazy param would re-root the page instead.
    #[test]
    fn a_lazy_tree_names_its_param_and_its_branch_column() {
        let tree = |params: &str, node: &str| {
            viz_page(
                params,
                "SELECT 'a' AS id, '' AS p, 'a' AS n, 1 AS d",
                &format!("viz: tree\n{node}"),
            )
        };
        let folder = "params:\n  - { name: folder, default: \"\" }\n";
        let (_d, ext) = load_x(
            &[
                ("lazy", &tree(folder, "tree: { id: id, parent: p, label: n, lazy: folder, branch: d }\n")),
                ("undeclared", &tree("", "tree: { id: id, parent: p, label: n, lazy: nope, branch: d }\n")),
                ("nodefault", &tree("params:\n  - { name: folder }\n", "tree: { id: id, parent: p, label: n, lazy: folder, branch: d }\n")),
                ("context", &tree("params:\n  - { name: stream_id, default: 1 }\n", "tree: { id: id, parent: p, label: n, lazy: stream_id, branch: d }\n")),
                ("nobranch", &tree(folder, "tree: { id: id, parent: p, label: n, lazy: folder }\n")),
                ("branchonly", &tree("", "tree: { id: id, parent: p, label: n, branch: d }\n")),
                ("selectlazy", &tree(folder, "tree: { id: id, parent: p, label: n, lazy: folder, branch: d }\ncolumns: [{ key: n, select: folder }]\n")),
            ],
            "",
        );
        let viz = |slug: &str| node(&ext, slug);
        let lazy = viz("lazy").unwrap_or_else(|| panic!("{:?}", ext.errors));
        let t = lazy.tree.as_ref().unwrap();
        assert_eq!(
            (t.lazy.as_deref(), t.branch.as_deref()),
            (Some("folder"), Some("d"))
        );
        let errs = shown_errors(&ext);
        for (slug, says) in [
            ("undeclared", "`tree.lazy` names param `nope`, which the viz doesn't declare"),
            ("nodefault", "`tree.lazy` param `folder` needs a `default`: the top level"),
            ("context", "`tree.lazy` can't be `stream_id`: the context supplies it"),
            ("nobranch", "`tree.lazy` needs `tree.branch: <column>` (the rows that open)"),
            ("branchonly", "`tree.branch` is for a lazy tree (`tree.lazy: <param>`)"),
            ("selectlazy", "column `n`: `select` names the tree's `lazy` param; a click opens the branch instead"),
        ] {
            assert!(viz(slug).is_none(), "{slug} loaded");
            assert!(
                errs.lines().any(|l| l.contains(slug) && l.contains(says)),
                "{slug}: {errs}"
            );
        }
    }

    /// A tree over paths names its `path` (and maybe its `status`) in place
    /// of `id`/`parent`/`label`, never beside them. (Both are role columns,
    /// checked against the result as every tree column is.)
    #[test]
    fn a_path_tree_names_its_path_not_its_ids() {
        let tree = |sql: &str, node: &str| viz_page("", sql, &format!("viz: tree\n{node}"));
        let (_d, ext) = load_x(
            &[
                (
                    "paths",
                    &tree(
                        "SELECT 'a/b.rs' AS path, 'added' AS status",
                        "tree: { path: path, status: status }\n",
                    ),
                ),
                (
                    "both",
                    &tree(
                        "SELECT 'a' AS path, 'a' AS id",
                        "tree: { path: path, id: id }\n",
                    ),
                ),
                (
                    "nostatus",
                    &tree(
                        "SELECT 'a' AS path",
                        "tree: { path: path, status: status }\n",
                    ),
                ),
            ],
            "",
        );
        let viz = |slug: &str| node(&ext, slug);
        let paths = viz("paths").unwrap_or_else(|| panic!("{:?}", ext.errors));
        let t = paths.tree.as_ref().unwrap();
        assert_eq!(
            (t.path.as_deref(), t.status.as_deref()),
            (Some("path"), Some("status"))
        );
        let errs = shown_errors(&ext);
        assert!(
            errs.lines().any(|l| l.contains("both")
                && l.contains("`tree.path` names the id, the parent and the label")),
            "{errs}"
        );
        assert!(viz("both").is_none(), "both loaded");
    }

    /// `code` shows each row's file at a revision, `diff` the first row's
    /// file between two: each needs its block's columns, and the rest of
    /// the block is optional.
    #[test]
    fn code_and_diff_nodes_name_their_columns() {
        let (_d, ext) = load_x(
            &[
                (
                    "c",
                    &viz_page(
                        "",
                        "SELECT 'f' AS p, 'working' AS r, '3-8' AS l",
                        "viz: code\ncode: { path: p, revision: r, lines: l, sync: true }\n",
                    ),
                ),
                (
                    "c2",
                    &viz_page(
                        "",
                        "SELECT 'f' AS p, 'working' AS r",
                        "viz: code\ncode: { path: p, revision: r }\n",
                    ),
                ),
                (
                    "df",
                    &viz_page(
                        "",
                        "SELECT 'f' AS p, 'git:HEAD' AS a, 'working' AS b",
                        "viz: diff\ndiff: { path: p, from: a, to: b }\n",
                    ),
                ),
                (
                    "nocode",
                    &viz_page("", "SELECT 'f' AS p", "viz: code\ncode: { path: p }\n"),
                ),
                ("nodiff", &viz_page("", "SELECT 1", "viz: diff\n")),
            ],
            "",
        );
        let viz = |slug: &str| node(&ext, slug);
        let c = viz("c").expect("c loads");
        assert_eq!(
            c.code,
            Some(VizCode {
                path: Some("p".into()),
                filesystem: None,
                revision: Some("r".into()),
                lines: Some("l".into()),
                sync: true,
            })
        );
        assert!(!viz("c2").unwrap().code.as_ref().unwrap().sync);
        assert_eq!(
            viz("df").unwrap().diff.as_ref().unwrap().to.as_deref(),
            Some("b")
        );
        assert!(viz("nocode").is_none() && viz("nodiff").is_none());
        let errs = shown_errors(&ext);
        assert!(errs.contains("`code: { revision: <column> }`"), "{errs}");
        assert!(
            errs.contains("`diff: { path: <column>, from: <column>, to: <column> }`"),
            "{errs}"
        );
    }

    /// A web page is no viz: oxplow has no browser of its own, and an
    /// `http(s)` link opens in the person's browser.
    #[test]
    fn a_web_page_is_no_viz() {
        let (_d, ext) = load_x(
            &[(
                "e",
                &viz_page(
                    "",
                    "SELECT 'https://a.test/x' AS u",
                    "viz: embed\nembed: { url: u }\n",
                ),
            )],
            "",
        );
        assert!(node(&ext, "e").is_none());
        let errs = shown_errors(&ext);
        assert!(errs.contains("embed"), "{errs}");
    }

    /// `media` shows each row's file as what it is — an image or a PDF —
    /// on a filesystem at a revision, filling the page; it needs the path's
    /// column.
    #[test]
    fn a_media_node_names_its_file_and_fills() {
        let (_d, ext) = load_x(
            &[
                (
                    "m",
                    &viz_page(
                        "",
                        "SELECT 'logo.png' AS p, 'oxplow:temp' AS f, 'working' AS r",
                        "viz: media\nmedia: { path: p, filesystem: f, revision: r }\n",
                    ),
                ),
                ("nomedia", &viz_page("", "SELECT 1", "viz: media\n")),
            ],
            "",
        );
        let m = node(&ext, "m").expect("m loads");
        assert_eq!(
            m.media,
            Some(VizMedia {
                path: Some("p".into()),
                filesystem: Some("f".into()),
                revision: Some("r".into()),
            })
        );
        assert!(m.fills);
        assert!(node(&ext, "nomedia").is_none());
        let errs = shown_errors(&ext);
        assert!(errs.contains("`media: { path: <column> }`"), "{errs}");
    }

    /// `editor` edits the working tree's file its first row names (its
    /// `lines` revealed), filling the page; it needs the path's column,
    /// and an inline page never holds one (it would save as the person).
    #[test]
    fn an_editor_node_names_its_file_and_fills() {
        let (_d, ext) = load_x(
            &[
                (
                    "e",
                    &viz_page(
                        "",
                        "SELECT 'src/a.rs' AS p, '3' AS l",
                        "viz: editor\neditor: { path: p, lines: l }\n",
                    ),
                ),
                ("noeditor", &viz_page("", "SELECT 1", "viz: editor\n")),
            ],
            "",
        );
        let e = node(&ext, "e").expect("e loads");
        assert_eq!(
            e.editor,
            Some(VizEditor {
                path: Some("p".into()),
                filesystem: None,
                lines: Some("l".into()),
                blame: None,
            })
        );
        assert!(e.fills);
        assert!(node(&ext, "noeditor").is_none());
        let errs = shown_errors(&ext);
        assert!(errs.contains("`editor: { path: <column> }`"), "{errs}");
        let inline = crate::pages::schema::parse_inline_page(&viz_page(
            "",
            "SELECT 'a' AS p",
            "viz: editor\neditor: { path: p }\n",
        ))
        .unwrap_err();
        assert!(inline.contains("can't hold an editor"), "{inline}");
    }

    /// `terminal` draws a terminal per row (a shell's URI, or an agent
    /// session's), filling the page; it needs the URI's column, and an
    /// inline page never holds one.
    #[test]
    fn a_terminal_node_names_its_rows() {
        let (_d, ext) = load_x(
            &[
                (
                    "t",
                    &viz_page(
                        "",
                        "SELECT 'oxplow:oxplow/terminal?id=trm1' AS u, 'One' AS t, NULL AS c",
                        "viz: terminal\nterminal: { of: u, title: t, conversation: c }\n",
                    ),
                ),
                ("noterminal", &viz_page("", "SELECT 1", "viz: terminal\n")),
            ],
            "",
        );
        let t = node(&ext, "t").expect("t loads");
        assert_eq!(
            t.terminal,
            Some(VizTerminal {
                of: Some("u".into()),
                title: Some("t".into()),
                conversation: Some("c".into()),
                thread: None,
            })
        );
        assert!(t.fills);
        assert!(node(&ext, "noterminal").is_none());
        assert!(shown_errors(&ext).contains("`terminal: { of: <column> }`"));
        let inline = crate::pages::schema::parse_inline_page(&viz_page(
            "",
            "SELECT 'u' AS u",
            "viz: terminal\nterminal: { of: u }\n",
        ))
        .unwrap_err();
        assert!(inline.contains("can't hold a terminal"), "{inline}");
    }

    /// A param's `options` are the values it takes: its default
    /// must be one, and a run supplying another is refused.
    #[test]
    fn param_options_bound_their_values() {
        let (_d, ext) = load_x(
            &[
                ("ok", &viz_page("params:\n  - { name: mode, default: recent, options: [{ value: recent, label: Recent }, { value: top, label: Most visited }] }\n", "SELECT :mode AS m", "viz: list\n")),
                ("bad", &viz_page("params:\n  - { name: mode, default: all, options: [{ value: recent, label: Recent }] }\n", "SELECT :mode AS m", "viz: list\n")),
            ],
            "",
        );
        let ok = page_of(&ext, "ok").expect("ok loads");
        assert_eq!(ok.params[0].options[1].label, "Most visited");
        assert!(page_of(&ext, "bad").is_none());
        let errs = shown_errors(&ext);
        assert!(errs.contains("`mode`") && errs.contains("`all`"), "{errs}");
        let ok = node(&ext, "ok").unwrap();
        let supplied = BTreeMap::from([("mode".to_string(), SqlCell::Text("top".into()))]);
        assert!(resolve_params(ok, &supplied, &ViewContext::default()).is_ok());
        let supplied = BTreeMap::from([("mode".to_string(), SqlCell::Text("all".into()))]);
        assert!(resolve_params(ok, &supplied, &ViewContext::default()).is_err());
    }

    /// A param's `type` says what it holds and how a page draws it; with
    /// none it's a choice when it has options, else text. What doesn't fit
    /// its type is refused at load.
    #[test]
    fn typed_params_are_checked_at_load() {
        let one = |params: &str| viz_page(params, "SELECT 1 AS a", "");
        let (_d, ext) = load_tree(
            &[
                ("pages/ok.yaml", &one("params:\n  - { name: range, type: date_range, presets: [7d, all], default: 7d }\n  - { name: flag, type: bool, default: true }\n  - { name: q, type: search }\n  - { name: br, type: branch }\n  - { name: mode, default: a, options: [{ value: a, label: A }] }\n  - { name: free }\n  - { name: end, options_from: ends }\n  - { name: start, type: choice, options_from: other/ends, default: anything }\n")),
                ("queries/ends.yaml", "title: Ends\nloaders:\n  q: { sql: \"SELECT 'snap:1' AS value, 'One' AS label\" }\n"),
                ("pages/choice_without_options.yaml", &one("params: [{ name: m, type: choice }]\n")),
                ("pages/both_option_sources.yaml", &one("params: [{ name: m, options_from: x/ends, options: [{ value: a, label: A }] }]\n")),
                ("pages/options_from_on_text.yaml", &one("params: [{ name: m, type: text, options_from: x/ends }]\n")),
                ("pages/options_from_missing.yaml", &one("params: [{ name: m, options_from: nowhere }]\n")),
                ("pages/options_from_itself.yaml", &one("params: [{ name: m, options_from: x/options_from_itself }]\n")),
                ("pages/options_on_text.yaml", &one("params: [{ name: m, type: text, options: [{ value: a, label: A }] }]\n")),
                ("pages/presets_on_text.yaml", &one("params: [{ name: m, presets: [7d] }]\n")),
                ("pages/unknown_preset.yaml", &one("params: [{ name: m, type: date_range, presets: [5y] }]\n")),
                ("pages/bad_range.yaml", &one("params: [{ name: m, type: date_range, default: soon }]\n")),
                ("pages/bad_bool.yaml", &one("params: [{ name: m, type: bool, default: maybe }]\n")),
                ("pages/placed.yaml", &one("params: [{ name: m, place: toolbar }]\n")),
                ("pages/roled.yaml", &one("params: [{ name: m, role: selection }]\n")),
            ],
        );
        let ok = page_of(&ext, "ok").expect("ok loads");
        let kinds: Vec<_> = ok.params.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            [
                ParamType::DateRange,
                ParamType::Bool,
                ParamType::Search,
                ParamType::Branch,
                ParamType::Choice,
                ParamType::Text,
                ParamType::Choice,
                ParamType::Choice,
            ]
            .map(Some)
        );
        // A dynamic choice's page is named whole, as `expand`'s is; its
        // options aren't known at load, so its default (if any) isn't
        // checked, and another extension's page isn't either.
        let from: Vec<_> = ok
            .params
            .iter()
            .skip(6)
            .map(|p| p.options_from.as_deref())
            .collect();
        assert_eq!(from, [Some("x/ends"), Some("other/ends")]);
        let errs = shown_errors(&ext);
        for (slug, says) in [
            (
                "choice_without_options",
                "needs `options` or `options_from`",
            ),
            (
                "both_option_sources",
                "`options` or `options_from`, not both",
            ),
            (
                "options_from_on_text",
                "`options_from` is only for a choice",
            ),
            (
                "options_from_missing",
                "`options_from` names `x/nowhere`, which isn't one of this extension's pages, parts or queries",
            ),
            (
                "options_from_itself",
                "`options_from` names the page itself",
            ),
            ("options_on_text", "`options` are only for a choice"),
            ("presets_on_text", "`presets` are only for a date_range"),
            ("unknown_preset", "`5y`"),
            ("bad_range", "`soon`"),
            ("bad_bool", "`maybe`"),
            // A page draws every param in its rail; where is not the
            // author's to say, and a selection follows from the columns.
            ("placed", "unknown field `place`"),
            ("roled", "`role: selection` follows from the columns"),
        ] {
            assert!(page_of(&ext, slug).is_none(), "{slug} loaded");
            assert!(
                errs.lines()
                    .any(|e| e.contains(&format!("{slug}.yaml")) && e.contains(says)),
                "{slug}: {errs}"
            );
        }
    }
    /// A choice whose options come from a page takes any text (the query
    /// says what an unknown value means) and NULL, as every param.
    #[test]
    fn a_dynamic_choice_takes_any_text() {
        let p = PageParam {
            name: "end".into(),
            label: None,
            default: None,
            options: Vec::new(),
            options_from: Some("x/ends".into()),
            kind: None,
            role: None,
            presets: Vec::new(),
            size: None,
        };
        assert_eq!(p.kind(), ParamType::Choice);
        assert_eq!(
            p.take(&SqlCell::Text("snap:9".into())),
            Ok(SqlCell::Text("snap:9".into()))
        );
        assert_eq!(p.take(&SqlCell::Null(())), Ok(SqlCell::Null(())));
        assert!(p.take(&SqlCell::Int(3)).unwrap_err().contains("text"));
    }

    /// A bool binds 1 or 0, a search its trimmed text or NULL, and a
    /// date_range its own text plus `:<name>_from` / `:<name>_to`: a
    /// preset back from now, a custom range's days with the last one
    /// included, `all` neither end. What doesn't fit is refused.
    #[tokio::test]
    async fn typed_params_bind_by_type() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".oxplow/extensions/review/extension.yaml", EXT);
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/typed.yaml",
            &viz_page(
                "title: Typed\nparams:\n  - { name: flag, type: bool, default: false }\n  - { name: q, type: search }\n  - { name: range, type: date_range, default: all }\n",
                "SELECT :flag AS flag, :q AS q, :range AS range, :range_from AS f, :range_to AS t",
                "",
            ),
        );
        let svc = services(dir.path()).await;
        let run = |over: Vec<(&str, &str)>| {
            let supplied: BTreeMap<String, SqlCell> = over
                .into_iter()
                .map(|(k, v)| (k.to_string(), SqlCell::Text(v.to_string())))
                .collect();
            let svc = svc.clone();
            async move { run_page(&svc, "review/typed", supplied, ViewContext::default()).await }
        };
        let cell =
            |r: &crate::pages::runner::PageRun, i: usize| r.loaders["q"].result.rows[0][i].clone();

        let first = run(vec![]).await.unwrap();
        assert_eq!(
            rows_of(&first, "q"),
            serde_json::json!([[0, null, "all", null, null]])
        );
        assert!(!first.params.contains_key("range_from"));

        let custom = run(vec![
            ("flag", "true"),
            ("q", "  fix "),
            ("range", "2026-10-01..2026-10-20"),
        ])
        .await
        .unwrap();
        assert_eq!(
            rows_of(&custom, "q"),
            serde_json::json!([[
                1,
                "fix",
                "2026-10-01..2026-10-20",
                "2026-10-01",
                "2026-10-21"
            ]])
        );
        assert_eq!(
            cell(&run(vec![("q", "  ")]).await.unwrap(), 1),
            SqlCell::Null(())
        );

        let week = run(vec![("range", "7d")]).await.unwrap();
        let SqlCell::Text(from) = cell(&week, 3) else {
            panic!("7d binds a from: {:?}", week.loaders["q"].result.rows)
        };
        let from =
            time::OffsetDateTime::parse(&from, &time::format_description::well_known::Rfc3339)
                .expect("an RFC 3339 time");
        let back = time::OffsetDateTime::now_utc() - from;
        assert!(
            back > time::Duration::days(7) - time::Duration::minutes(1)
                && back < time::Duration::days(7) + time::Duration::minutes(1),
            "{back}"
        );
        assert_eq!(cell(&week, 4), SqlCell::Null(()));

        for (k, v) in [
            ("flag", "maybe"),
            ("range", "soon"),
            ("range", "2026-10-20..2026-10-01"),
        ] {
            assert!(run(vec![(k, v)]).await.is_err(), "{k}={v} was taken");
        }
    }

    /// A column's `select` names a param the page declares.
    #[test]
    fn a_select_names_a_param_its_page_holds() {
        let (_d, ext) = load_x(
            &[
                (
                    "rows",
                    &viz_page(
                        "params: [{ name: commit }]\n",
                        "SELECT 'a' AS sha",
                        "columns: [{ key: sha, select: commit }]\n",
                    ),
                ),
                (
                    "nope",
                    &viz_page(
                        "",
                        "SELECT 'a' AS sha",
                        "columns: [{ key: sha, select: commit }]\n",
                    ),
                ),
            ],
            "",
        );
        let rows = node(&ext, "rows").expect("rows loads");
        assert_eq!(rows.columns[0].select.as_deref(), Some("commit"));
        assert!(page_of(&ext, "nope").is_none());
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("nope.yaml") && errs.contains("`select: commit`"),
            "{errs}"
        );
    }

    /// A placeholder's `|json` filter loads; any other filter is refused.
    #[test]
    fn an_action_placeholder_may_only_filter_with_json() {
        let (_d, ext) = load_x(
            &[
                ("ok", &viz_page("", "SELECT '[1]' AS order_json", "actions:\n  - { id: a, label: A, command: oxplow.agent.set_agents, row: true, input: { agents: \"{{row.order_json|json}}\" } }\n")),
                ("bad", &viz_page("", "SELECT 1 AS n", "actions:\n  - { id: a, label: A, command: oxplow.agent.set_agents, row: true, input: { agents: \"{{row.n|upper}}\" } }\n")),
            ],
            "",
        );
        assert!(page_of(&ext, "ok").is_some(), "{:?}", ext.errors);
        assert!(page_of(&ext, "bad").is_none());
        assert!(
            shown_errors(&ext).contains("unknown placeholder filter `upper`"),
            "{:?}",
            ext.errors
        );
    }

    /// A column's `expand` names a page (by slug or whole id); one of this
    /// extension's must be in pages/ and not be the page itself (another
    /// extension's is found when it runs).
    #[test]
    fn an_expand_names_a_page() {
        let expands = |to: &str| {
            viz_page(
                "",
                "SELECT 1 AS id",
                &format!("columns: [{{ key: id, expand: {to} }}]\n"),
            )
        };
        let (_d, ext) = load_x(
            &[
                (
                    "detail",
                    &viz_page("params: [{ name: id }]\n", "SELECT :id AS n", ""),
                ),
                ("by-id", &expands("x/detail")),
                ("elsewhere", &expands("other/detail")),
                ("by-slug", &expands("detail")),
                ("missing", &expands("gone")),
                ("itself", &expands("itself")),
            ],
            "",
        );
        for slug in ["by-id", "by-slug", "elsewhere"] {
            assert!(
                node(&ext, slug).is_some(),
                "{slug} didn't load: {:?}",
                ext.errors
            );
        }
        // Named whole, whichever way it was written.
        for slug in ["by-id", "by-slug"] {
            assert_eq!(
                node(&ext, slug).unwrap().columns[0].expand.as_deref(),
                Some("x/detail")
            );
        }
        let errs = shown_errors(&ext);
        for (slug, says) in [
            (
                "missing",
                "`expand` names `x/gone`, which isn't one of this extension's pages, parts or queries",
            ),
            ("itself", "`expand` names the page itself"),
        ] {
            assert!(page_of(&ext, slug).is_none(), "{slug} loaded");
            assert!(
                errs.lines()
                    .any(|e| e.contains(&format!("{slug}.yaml")) && e.contains(says)),
                "{slug}: {errs}"
            );
        }
    }

    /// `targets` draws target lines on a `line` chart; on another viz it is
    /// refused. The formats `sparkline`, `badge` and `items` load.
    #[test]
    fn chart_targets_and_the_new_formats_load() {
        let (_d, ext) = load_x(
            &[
                (
                    "trend",
                    &viz_page(
                        "",
                        "SELECT 1 AS at, 2 AS v, 3 AS goal, '[1,2]' AS s, 'ok' AS level",
                        "viz: line\nchart: { x: at, y: v, targets: goal }\ncolumns: [{ key: s, format: sparkline }, { key: level, format: badge }, { key: s, format: items }]\n",
                    ),
                ),
                (
                    "bars",
                    &viz_page(
                        "",
                        "SELECT 1 AS at, 2 AS v, 3 AS goal",
                        "viz: bar\nchart: { x: at, y: v, targets: goal }\n",
                    ),
                ),
            ],
            "",
        );
        let trend =
            node(&ext, "trend").unwrap_or_else(|| panic!("trend didn't load: {:?}", ext.errors));
        assert_eq!(
            trend.chart.as_ref().unwrap().targets.as_deref(),
            Some("goal")
        );
        assert_eq!(trend.columns[0].format, Some(ColumnFormat::Sparkline));
        assert_eq!(trend.columns[1].format, Some(ColumnFormat::Badge));
        assert_eq!(trend.columns[2].format, Some(ColumnFormat::Items));
        assert!(page_of(&ext, "bars").is_none());
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("bars.yaml") && errs.contains("`targets`"),
            "{errs}"
        );
    }

    /// `select_range` names the `date_range` param a drag across a `line`
    /// chart sets; on another viz, or naming a param the viz doesn't
    /// declare or one that isn't a `date_range`, it is refused.
    #[test]
    fn chart_select_range_names_a_date_range_param_of_a_line() {
        let range =
            "params: [{ name: span, type: date_range, role: filter }, { name: q, role: filter }]\n";
        let (_d, ext) = load_x(
            &[
                (
                    "trend",
                    &viz_page(
                        range,
                        "SELECT 1 AS at, 2 AS v, :span AS s, :q AS q",
                        "viz: line\nchart: { x: at, y: v, select_range: span }\n",
                    ),
                ),
                (
                    "bars",
                    &viz_page(
                        range,
                        "SELECT 1 AS at, 2 AS v, :span AS s, :q AS q",
                        "viz: bar\nchart: { x: at, y: v, select_range: span }\n",
                    ),
                ),
                (
                    "undeclared",
                    &viz_page(
                        range,
                        "SELECT 1 AS at, 2 AS v, :span AS s, :q AS q",
                        "viz: line\nchart: { x: at, y: v, select_range: when }\n",
                    ),
                ),
                (
                    "text",
                    &viz_page(
                        range,
                        "SELECT 1 AS at, 2 AS v, :span AS s, :q AS q",
                        "viz: line\nchart: { x: at, y: v, select_range: q }\n",
                    ),
                ),
            ],
            "",
        );
        let trend =
            node(&ext, "trend").unwrap_or_else(|| panic!("trend didn't load: {:?}", ext.errors));
        assert_eq!(
            trend.chart.as_ref().unwrap().select_range.as_deref(),
            Some("span")
        );
        let errs = shown_errors(&ext);
        for (slug, says) in [
            ("bars", "`select_range` is for viz `line` only"),
            (
                "undeclared",
                "`select_range: when` names a param the viz doesn't declare",
            ),
            (
                "text",
                "`select_range: q` names a param that isn't a `date_range`",
            ),
        ] {
            assert!(page_of(&ext, slug).is_none(), "{slug} loaded");
            assert!(
                errs.lines()
                    .any(|e| e.contains(&format!("{slug}.yaml")) && e.contains(says)),
                "{slug}: {errs}"
            );
        }
    }

    /// A `graph` needs a source and a target column; its `select` names a
    /// param of the viz.
    #[test]
    fn a_graph_needs_its_ends_and_its_select_names_a_param() {
        let params = "params: [{ name: pick }]\n";
        let sql = "SELECT 'a' AS s, 'b' AS t, :pick AS n";
        let (_d, ext) = load_x(
            &[
                (
                    "ok",
                    &viz_page(
                        params,
                        sql,
                        "viz: graph\ngraph: { source: s, target: t, select: pick }\n",
                    ),
                ),
                (
                    "noend",
                    &viz_page(params, sql, "viz: graph\ngraph: { source: s }\n"),
                ),
                (
                    "nopick",
                    &viz_page(
                        params,
                        sql,
                        "viz: graph\ngraph: { source: s, target: t, select: where }\n",
                    ),
                ),
            ],
            "",
        );
        node(&ext, "ok").unwrap_or_else(|| panic!("ok didn't load: {:?}", ext.errors));
        let errs = shown_errors(&ext);
        for (slug, says) in [
            ("noend", "viz `graph` needs `graph: { target: <column> }`"),
            (
                "nopick",
                "`graph.select: where` names a param the viz doesn't declare",
            ),
        ] {
            assert!(page_of(&ext, slug).is_none(), "{slug} loaded");
            assert!(
                errs.lines()
                    .any(|e| e.contains(&format!("{slug}.yaml")) && e.contains(says)),
                "{slug}: {errs}"
            );
        }
    }

    /// A `walkthrough` needs a step `title`; its `step` names a param of
    /// the page; a loader's `anchors` loads.
    #[test]
    fn a_walkthrough_needs_a_title_and_its_step_names_a_param() {
        let params = "params: [{ name: at, role: view, default: '0' }]\n";
        let sql = "SELECT 'Enter' AS t, 'It starts here.' AS b, :at AS s";
        let (_d, ext) = load_x(
            &[
                (
                    "ok",
                    &viz_page(
                        params,
                        sql,
                        "viz: walkthrough\nwalkthrough: { title: t, body: b, step: at }\n",
                    ),
                ),
                (
                    "notitle",
                    &viz_page(params, sql, "viz: walkthrough\nwalkthrough: { body: b }\n"),
                ),
                (
                    "nostep",
                    &viz_page(
                        params,
                        sql,
                        "viz: walkthrough\nwalkthrough: { title: t, step: where }\n",
                    ),
                ),
                (
                    "anchored",
                    "title: Anchored\nloaders:\n  notes:\n    anchors: a\n    sql: \"SELECT 'oxplow:oxplow/symbol?path=x.rs&symbol=run' AS a, 'n' AS note\"\nview:\n  id: notes\n  title: Notes\n  viz: table\n  from: notes\n  columns: [{ key: note }, { key: anchor_state }]\n",
                ),
            ],
            "",
        );
        node(&ext, "ok").unwrap_or_else(|| panic!("ok didn't load: {:?}", ext.errors));
        // A column the loader's `anchors:` adds checks like its own.
        assert!(
            page_of(&ext, "anchored").is_some(),
            "{}",
            shown_errors(&ext)
        );
        let errs = shown_errors(&ext);
        for (slug, says) in [
            (
                "notitle",
                "viz `walkthrough` needs `walkthrough: { title: <column> }`",
            ),
            (
                "nostep",
                "`walkthrough.step: where` names a param the viz doesn't declare",
            ),
        ] {
            assert!(page_of(&ext, slug).is_none(), "{slug} loaded");
            assert!(
                errs.lines()
                    .any(|e| e.contains(&format!("{slug}.yaml")) && e.contains(says)),
                "{slug}: {errs}"
            );
        }
    }

    /// A `treemap` or `flame` reads a `hierarchy`: a size, and either a
    /// path or an id (a `parent` needs the `id`, a path needs neither).
    #[test]
    fn a_hierarchy_needs_a_size_and_a_path_or_an_id() {
        let sql = "SELECT 'a/b' AS p, 'b' AS id, 'a' AS up, 3 AS n, 1 AS c";
        let (_d, ext) = load_x(
            &[
                (
                    "paths",
                    &viz_page(
                        "",
                        sql,
                        "viz: treemap\nhierarchy: { path: p, size: n, color: c }\n",
                    ),
                ),
                (
                    "ids",
                    &viz_page(
                        "",
                        sql,
                        "viz: flame\nhierarchy: { id: id, parent: up, size: n }\n",
                    ),
                ),
                (
                    "nosize",
                    &viz_page("", sql, "viz: flame\nhierarchy: { path: p }\n"),
                ),
                (
                    "noroot",
                    &viz_page("", sql, "viz: treemap\nhierarchy: { size: n }\n"),
                ),
                (
                    "both",
                    &viz_page(
                        "",
                        sql,
                        "viz: treemap\nhierarchy: { path: p, id: id, size: n }\n",
                    ),
                ),
                (
                    "orphan",
                    &viz_page(
                        "",
                        sql,
                        "viz: treemap\nhierarchy: { parent: up, size: n }\n",
                    ),
                ),
                (
                    "oldchart",
                    &viz_page("", sql, "viz: treemap\nchart: { label: p, size: n }\n"),
                ),
            ],
            "",
        );
        for slug in ["paths", "ids"] {
            node(&ext, slug).unwrap_or_else(|| panic!("{slug} didn't load: {:?}", ext.errors));
        }
        let errs = shown_errors(&ext);
        for (slug, says) in [
            (
                "nosize",
                "viz `flame` needs `hierarchy: { size: <column> }`",
            ),
            (
                "noroot",
                "`hierarchy` nests by `path`, or by `id` and `parent`: give one",
            ),
            ("both", "`hierarchy` nests by `path` or by `id`, not both"),
            (
                "orphan",
                "`hierarchy.parent` names the parent's `id`: give `hierarchy.id` too",
            ),
            ("oldchart", "unknown field `label`"),
        ] {
            assert!(page_of(&ext, slug).is_none(), "{slug} loaded");
            assert!(
                errs.lines()
                    .any(|e| e.contains(&format!("{slug}.yaml")) && e.contains(says)),
                "{slug}: {errs}"
            );
        }
    }

    /// A `spans` viz needs a start and a label; a `parent` needs the `id`
    /// it points at; `select_range` names a `date_range` param as on a line.
    #[test]
    fn spans_need_a_start_and_label_and_a_parent_needs_an_id() {
        let params = "params: [{ name: span, type: date_range, role: filter }]\n";
        let sql = "SELECT 1 AS id, NULL AS up, 'a' AS lane, '2026-11-01T00:00:00Z' AS s, '2026-11-01T00:01:00Z' AS e, 'x' AS l, :span AS w";
        let (_d, ext) = load_x(
            &[
                (
                    "ok",
                    &viz_page(
                        params,
                        sql,
                        "viz: spans\nspans: { id: id, parent: up, lane: lane, start: s, end: e, label: l, select_range: span }\n",
                    ),
                ),
                ("nostart", &viz_page(params, sql, "viz: spans\nspans: { label: l }\n")),
                (
                    "orphan",
                    &viz_page(params, sql, "viz: spans\nspans: { start: s, label: l, parent: up }\n"),
                ),
                (
                    "range",
                    &viz_page(params, sql, "viz: spans\nspans: { start: s, label: l, select_range: nope }\n"),
                ),
            ],
            "",
        );
        let ok = node(&ext, "ok").unwrap_or_else(|| panic!("ok didn't load: {:?}", ext.errors));
        let spans = ok.spans.as_ref().unwrap();
        assert_eq!(
            (
                spans.start.as_deref(),
                spans.parent.as_deref(),
                spans.select_range.as_deref()
            ),
            (Some("s"), Some("up"), Some("span"))
        );
        let errs = shown_errors(&ext);
        for (slug, says) in [
            ("nostart", "viz `spans` needs `spans: { start: <column> }`"),
            (
                "orphan",
                "`spans.parent` names the parent's `id`: give `spans.id` too",
            ),
            (
                "range",
                "`select_range: nope` names a param the viz doesn't declare",
            ),
        ] {
            assert!(page_of(&ext, slug).is_none(), "{slug} loaded");
            assert!(
                errs.lines()
                    .any(|e| e.contains(&format!("{slug}.yaml")) && e.contains(says)),
                "{slug}: {errs}"
            );
        }
    }

    /// A param a column selects is a selection, on the page and on the
    /// node whose rows set it; one that says `role: filter` is a filter;
    /// every other param names the resource, and says no role.
    #[test]
    fn a_params_role_is_resource_unless_it_filters_or_a_column_selects_it() {
        let (_d, ext) = load_x(
            &[(
                "rows",
                &viz_page(
                    "params: [{ name: commit }, { name: q, type: search, role: filter }, { name: stream_id }]\n",
                    "SELECT 'a' AS sha, :q AS q, :stream_id AS s",
                    "columns: [{ key: sha, select: commit }]\n",
                ),
            )],
            "",
        );
        let page = page_of(&ext, "rows").unwrap_or_else(|| panic!("{:?}", ext.errors));
        let role = |name: &str| page.params.iter().find(|p| p.name == name).unwrap().role;
        assert_eq!(role("commit"), Some(ParamRole::Selection));
        assert_eq!(role("q"), Some(ParamRole::Filter));
        // No role is the resource's (a renderer takes it from its URI).
        assert_eq!(role("stream_id"), None);
    }

    /// A selection follows from the columns: a page that writes one is
    /// refused.
    #[test]
    fn a_written_selection_role_is_refused() {
        let (_d, ext) = load_x(
            &[(
                "rows",
                &viz_page(
                    "params: [{ name: commit, role: selection }]\n",
                    "SELECT 1 AS n",
                    "",
                ),
            )],
            "",
        );
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("`role: selection` follows from the columns"),
            "{errs}"
        );
    }

    /// A page says where it comes from: the source file to edit, relative
    /// to the project, and the copy that runs. Loaded from its source,
    /// they are the same file.
    #[test]
    fn a_page_from_its_source_names_that_file() {
        let (_d, ext) = load_x(&[("ok", &viz_page("", "SELECT 1 AS a", ""))], "");
        let origin = &ext.page_files[0].origin;
        assert_eq!(origin.extension, "x");
        assert_eq!(
            origin.source.as_deref(),
            Some(".oxplow/extensions/x/pages/ok.yaml")
        );
        assert_eq!(origin.running, ".oxplow/extensions/x/pages/ok.yaml");
        assert_eq!(origin.deployment, None);
        assert!(!origin.bundled);
    }

    /// A deployed page runs from its copy in the store, but its origin
    /// names the source to edit and the deployment it came from.
    #[test]
    fn a_deployed_page_names_its_source_and_its_deployment() {
        let (d, _) = load_x(&[("ok", &viz_page("", "SELECT 1 AS a", ""))], "");
        let source = d.path().join(".oxplow/extensions/x");
        let hash = crate::extension::extension_store::source_hash(&source).unwrap();
        crate::extension::extension_store::copy_into_store(
            &oxplow_config::layout::Layout::in_checkout(d.path()),
            "x",
            &source,
            &hash,
        )
        .unwrap();
        let mut settings = oxplow_config::extension_settings(
            &oxplow_config::layout::Layout::in_checkout(d.path()),
        );
        settings.switches.insert("x".into(), true);
        let live = BTreeMap::from([("x".to_string(), hash.clone())]);
        let ext = load_deployed(
            &oxplow_config::layout::Layout::in_checkout(d.path()),
            &settings,
            &live,
        )
        .into_iter()
        .find(|e| e.name == "x")
        .unwrap();
        let origin = &ext.page_files[0].origin;
        assert_eq!(
            origin.source.as_deref(),
            Some(".oxplow/extensions/x/pages/ok.yaml")
        );
        assert!(
            origin.running.ends_with(&format!("x/{hash}/pages/ok.yaml")),
            "{}",
            origin.running
        );
        assert_eq!(origin.deployment.as_deref(), Some(hash.as_str()));
        assert!(!origin.bundled);
        // A node's config names the same origin as its page.
        assert_eq!(&node(&ext, "ok").unwrap().origin, origin);
        // An edit to the source shows until it is deployed.
        assert!(!origin.out_of_date(d.path()));
        write(
            d.path(),
            ".oxplow/extensions/x/pages/ok.yaml",
            &viz_page("title: Edited\n", "SELECT 1 AS a", ""),
        );
        assert!(origin.out_of_date(d.path()));
        assert_eq!(origin.to_json(d.path())["outOfDate"], true);
    }

    /// The layout warnings of one page file: its loaded extension's
    /// warnings, and whether the page still loaded.
    fn layout_of(page: &str) -> (Vec<String>, bool) {
        let (_d, ext) = load_x(&[("p", page)], "");
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        let shown = layout_only(&ext.warnings)
            .iter()
            .map(|w| ext.shown(w))
            .collect();
        (shown, page_of(&ext, "p").is_some())
    }

    /// The layout warnings among `warnings`.
    fn layout_only(warnings: &[Diagnostic]) -> Vec<Diagnostic> {
        const MARKS: [&str; 7] = [
            " filters; ",
            "isn't read by any loader",
            " options — ",
            "the description is",
            " sections — ",
            " columns — ",
            "`width: reading`",
        ];
        warnings
            .iter()
            .filter(|w| MARKS.iter().any(|m| w.contains(m)))
            .cloned()
            .collect()
    }

    fn filters(n: usize) -> String {
        let params: Vec<String> = (0..n)
            .map(|i| format!("{{ name: f{i}, role: filter }}"))
            .collect();
        let reads: Vec<String> = (0..n).map(|i| format!(":f{i}")).collect();
        viz_page(
            &format!("params: [{}]\n", params.join(", ")),
            &format!("SELECT {} AS a", reads.join(" || ")),
            "",
        )
    }

    #[test]
    fn more_than_six_filters_warn_and_six_do_not() {
        let (warns, loaded) = layout_of(&filters(7));
        assert!(loaded);
        assert!(
            warns.iter().any(|w| w.starts_with(
                ".oxplow/extensions/x/pages/p.yaml: 7 filters; a page shows 6 at most — fold"
            )),
            "{warns:?}"
        );
        assert!(layout_of(&filters(6)).0.is_empty());
    }

    /// `width: reading` on a page whose view is wide (a matrix) is a
    /// warning; the same page without it, and a table page with it, are not.
    #[test]
    fn width_reading_on_a_wide_view_warns() {
        let matrix = "viz: matrix\nmatrix: { row: a, column: a, value: a }\n";
        let wide = |head: &str, node: &str| viz_page(head, "SELECT 1 AS a", node);
        let (warns, loaded) = layout_of(&wide("width: reading\n", matrix));
        assert!(loaded);
        assert!(
            warns
                .iter()
                .any(|w| w.contains("`width: reading` on a page with a wide view (matrix)")),
            "{warns:?}"
        );
        assert!(layout_of(&wide("", matrix)).0.is_empty());
        assert!(layout_of(&wide("width: full\n", matrix)).0.is_empty());
        assert!(layout_of(&wide("width: reading\n", "")).0.is_empty());
    }

    fn choice(n: usize) -> String {
        let options: Vec<String> = (0..n)
            .map(|i| format!("{{ value: v{i}, label: V{i} }}"))
            .collect();
        viz_page(
            &format!(
                "params: [{{ name: c, default: v0, options: [{}] }}]\n",
                options.join(", ")
            ),
            "SELECT :c AS a",
            "",
        )
    }

    #[test]
    fn a_choice_of_more_than_twelve_options_warns() {
        let (warns, loaded) = layout_of(&choice(13));
        assert!(loaded);
        assert!(
            warns.iter().any(|w| w.ends_with(
                "param `c` has 13 options — use a `search`, or a page loader that lists them (`options_from`)"
            )),
            "{warns:?}"
        );
        assert!(layout_of(&choice(12)).0.is_empty());
    }

    #[test]
    fn a_param_no_loader_reads_warns_and_a_token_is_whole() {
        let (warns, loaded) = layout_of(&viz_page(
            "params: [{ name: q }, { name: r }]\n",
            "SELECT :q AS a, :r_x AS b",
            "",
        ));
        assert!(loaded);
        assert_eq!(warns.len(), 1, "{warns:?}");
        assert!(
            warns[0].ends_with(
                "param `r` isn't read by any loader of the page — remove it, or read it as `:r`"
            ),
            "{warns:?}"
        );
        // `:q` at the end of the text counts.
        assert!(layout_of(&viz_page(
            "params: [{ name: q }]\n",
            "SELECT 1 AS a WHERE 1 = :q",
            ""
        ))
        .0
        .is_empty());
    }

    /// A param a column `select`s or `highlight`s is in use: a click sets
    /// it, or the cells mark it, whether or not a loader reads it.
    #[test]
    fn a_param_a_column_selects_or_highlights_is_read() {
        let (warns, loaded) = layout_of(&viz_page(
            "params: [{ name: commit }, { name: q }]\n",
            "SELECT 'a' AS sha, 'b' AS s",
            "columns: [{ key: sha, select: commit }, { key: s, highlight: q }]\n",
        ));
        assert!(loaded);
        assert!(warns.is_empty(), "{warns:?}");
    }

    /// What a deployed extension reports names its source files, the
    /// ones to edit, not the copy in the store.
    #[test]
    fn a_deployed_extension_s_warnings_name_its_source() {
        let (d, _) = load_x(
            &[(
                "ok",
                &viz_page("params: [{ name: z }]\n", "SELECT 1 AS a", ""),
            )],
            "",
        );
        let source = d.path().join(".oxplow/extensions/x");
        let hash = crate::extension::extension_store::source_hash(&source).unwrap();
        crate::extension::extension_store::copy_into_store(
            &oxplow_config::layout::Layout::in_checkout(d.path()),
            "x",
            &source,
            &hash,
        )
        .unwrap();
        let mut settings = oxplow_config::extension_settings(
            &oxplow_config::layout::Layout::in_checkout(d.path()),
        );
        settings.switches.insert("x".into(), true);
        let live = BTreeMap::from([("x".to_string(), hash.clone())]);
        let ext = load_deployed(
            &oxplow_config::layout::Layout::in_checkout(d.path()),
            &settings,
            &live,
        )
        .into_iter()
        .find(|e| e.name == "x")
        .unwrap();
        let unread: Vec<&Diagnostic> = ext
            .warnings
            .iter()
            .filter(|w| w.contains("param `z`"))
            .collect();
        assert_eq!(unread.len(), 1, "{:?}", ext.warnings);
        assert!(
            ext.shown(unread[0])
                .starts_with(".oxplow/extensions/x/pages/ok.yaml: "),
            "{unread:?}"
        );
        assert!(
            ext.warnings.iter().all(|w| !w.contains(&hash)),
            "{:?}",
            ext.warnings
        );
    }

    #[test]
    fn a_range_is_read_through_its_from_or_to() {
        let page = |read: &str| {
            viz_page(
                "params: [{ name: range, type: date_range, default: all }]\n",
                &format!("SELECT 1 AS a WHERE 1 {read}"),
                "",
            )
        };
        assert!(layout_of(&page("OR :range_from IS NULL")).0.is_empty());
        assert!(layout_of(&page("OR :range_to IS NULL")).0.is_empty());
        assert!(layout_of(&page("OR :range = 'all'")).0.is_empty());
    }

    /// A `page` param is read through its `_limit` or `_offset` too.
    #[test]
    fn a_page_param_is_read_through_its_limit_or_offset() {
        let page = |read: &str| {
            viz_page(
                "params: [{ name: at, type: page, size: 10 }]\n",
                &format!("SELECT 1 AS a {read}"),
                "",
            )
        };
        assert!(layout_of(&page("LIMIT :at_limit")).0.is_empty());
        assert!(layout_of(&page("LIMIT 5 OFFSET :at_offset")).0.is_empty());
    }

    /// A `page` param is a page number: it binds as one (1 at least) and
    /// adds `<name>_limit` (its `size`, 20 unsaid) and `<name>_offset`.
    /// It is the page's view state; `size` is for it alone.
    #[test]
    fn a_page_param_binds_its_number_limit_and_offset() {
        use crate::pages::spec::{
            bind_params, param_problem, typed, PageParam, ParamRole, ParamType,
        };
        let p = PageParam {
            name: "at".into(),
            kind: Some(ParamType::Page),
            size: Some(10),
            ..PageParam::default()
        };
        assert_eq!(p.take(&SqlCell::Text("3".into())), Ok(SqlCell::Int(3)));
        assert_eq!(p.take(&SqlCell::Int(0)), Ok(SqlCell::Int(1)));
        assert!(p.take(&SqlCell::Text("x".into())).is_err());
        let bound: BTreeMap<String, SqlCell> = bind_params(
            std::slice::from_ref(&p),
            &BTreeMap::from([("at".to_string(), SqlCell::Int(3))]),
            time::OffsetDateTime::now_utc(),
        )
        .into_iter()
        .collect();
        assert_eq!(bound["at_limit"], SqlCell::Int(10));
        assert_eq!(bound["at_offset"], SqlCell::Int(20));
        // No value: the first page, of the default size.
        let first = PageParam {
            size: None,
            ..p.clone()
        };
        let bound: BTreeMap<String, SqlCell> =
            bind_params(&[first], &BTreeMap::new(), time::OffsetDateTime::now_utc())
                .into_iter()
                .collect();
        assert_eq!(bound["at_limit"], SqlCell::Int(20));
        assert_eq!(bound["at_offset"], SqlCell::Int(0));
        // Its role is view, said or not; any other is refused.
        let t = typed(vec![p.clone()]);
        assert_eq!(t[0].role, Some(ParamRole::View));
        assert_eq!(t[0].default, Some(SqlCell::Int(1)));
        let filter = PageParam {
            role: Some(ParamRole::Filter),
            ..p.clone()
        };
        assert!(param_problem(&[filter]).is_some_and(|w| w.contains("role: view")));
        let sized = PageParam {
            name: "n".into(),
            size: Some(5),
            ..PageParam::default()
        };
        assert!(param_problem(&typed(vec![sized]))
            .is_some_and(|w| w.contains("`size` is only for a page")));
    }

    /// A `pager` names a `page` param of the page and its `total` column.
    #[test]
    fn a_pager_needs_a_total_and_a_page_param() {
        let params = "params: [{ name: at, type: page }, { name: t }]\n";
        let sql = "SELECT 42 AS n WHERE :at > 0 AND :t IS NULL";
        let (_d, ext) = load_x(
            &[
                (
                    "ok",
                    &viz_page(params, sql, "viz: pager\npager: { param: at, total: n }\n"),
                ),
                (
                    "nototal",
                    &viz_page(params, sql, "viz: pager\npager: { param: at }\n"),
                ),
                (
                    "notpage",
                    &viz_page(params, sql, "viz: pager\npager: { param: t, total: n }\n"),
                ),
            ],
            "",
        );
        node(&ext, "ok").unwrap_or_else(|| panic!("ok didn't load: {:?}", ext.errors));
        let errs = shown_errors(&ext);
        for (slug, says) in [
            ("nototal", "viz `pager` needs `pager: { total: <column> }`"),
            (
                "notpage",
                "`pager.param: t` names no `type: page` param of the page",
            ),
        ] {
            assert!(page_of(&ext, slug).is_none(), "{slug} loaded");
            assert!(
                errs.lines()
                    .any(|e| e.contains(&format!("{slug}.yaml")) && e.contains(says)),
                "{slug}: {errs}"
            );
        }
    }

    /// A param a node's or the page's action input names is read.
    #[test]
    fn an_action_input_reads_a_param() {
        let (_d, ext) = load_x(
            &[
                (
                    "node",
                    &viz_page(
                        "params: [{ name: k }]\n",
                        "SELECT 1 AS a",
                        "actions:\n  - { id: go, label: Go, command: oxplow.task.transition, input: { uri: '{{param.k}}' } }\n",
                    ),
                ),
                (
                    "page",
                    &viz_page(
                        "params: [{ name: k }]\nactions:\n  - { id: go, label: Go, command: oxplow.task.transition, input: { uri: '{{param.k}}' } }\n",
                        "SELECT 1 AS a",
                        "",
                    ),
                ),
            ],
            "",
        );
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        assert!(
            ext.warnings.iter().all(|w| !w.contains("isn't read")),
            "{:?}",
            ext.warnings
        );
    }

    /// The launcher shows a page's description, so a listed page keeps it
    /// short; one with no category is opened from elsewhere and may say more.
    #[test]
    fn a_long_description_warns_only_on_a_listed_page() {
        let page = |n: usize, head: &str| {
            viz_page(
                &format!("{head}description: {}\n", "d".repeat(n)),
                "SELECT 1 AS a",
                "",
            )
        };
        let (warns, loaded) = layout_of(&page(201, "category: Work\n"));
        assert!(loaded);
        assert!(
            warns.iter().any(|w| w.ends_with("the description is 201 characters — keep it to a sentence or two; put the rest in a markdown node")),
            "{warns:?}"
        );
        assert!(layout_of(&page(200, "category: Work\n")).0.is_empty());
        assert!(layout_of(&page(201, "")).0.is_empty());
    }

    #[test]
    fn a_table_of_more_than_eight_columns_warns() {
        let table = |n: usize| {
            let cols: Vec<String> = (0..n).map(|i| format!("  - {{ key: c{i} }}")).collect();
            let sel: Vec<String> = (0..n).map(|i| format!("1 AS c{i}")).collect();
            viz_page(
                "",
                &format!("SELECT {}", sel.join(", ")),
                &format!("columns:\n{}\n", cols.join("\n")),
            )
        };
        let (warns, loaded) = layout_of(&table(9));
        assert!(loaded);
        assert!(
            warns.iter().any(|w| w.ends_with(
                "node `q`: 9 columns — show 8 at most; put the rest in a node a row `select`s"
            )),
            "{warns:?}"
        );
        assert!(layout_of(&table(8)).0.is_empty());
    }

    #[tokio::test]
    async fn validate_returns_the_layout_warning() {
        let (d, _) = load_x(&[("p", &filters(7))], "");
        let v = validate_extension(&layer().await, &cat(), d.path(), "x", None)
            .await
            .unwrap();
        assert!(
            v.warnings.iter().any(|w| w.contains("7 filters")),
            "{:?}",
            v.warnings
        );
        assert!(page_of(&v, "p").is_some());
    }

    /// A page in the launcher (a `category`, not hidden) opens with no
    /// params given, so one without a default, a filter or selection role,
    /// options from a loader, or a viewer's `stream_id` / `thread_id` /
    /// `head_sha` opens empty: the check names it at its line.
    #[test]
    fn a_launcher_page_with_a_param_nobody_fills_gets_a_warning() {
        let page = |head: &str, params: &str| {
            viz_page(
                &format!("category: Work\nparams:\n{params}{head}"),
                "SELECT :request_id || :state || :q || :thread_id AS a",
                "",
            )
        };
        let params = "  - { name: request_id, label: Request }\n  - { name: state, default: open }\n  - { name: q, role: filter }\n  - { name: thread_id }\n  - { name: term, type: search }\n";
        let (_d, ext) = load_x(&[("p", &page("", params))], "");
        let warned: Vec<&Diagnostic> = ext
            .warnings
            .iter()
            .filter(|w| w.contains("opens empty"))
            .collect();
        assert_eq!(warned.len(), 1, "{:?}", ext.warnings);
        assert!(
            ext.shown(warned[0])
                .contains("/pages/p.yaml:4: param `request_id` opens empty from the launcher"),
            "{:?}",
            warned[0]
        );
        assert!(ext.shown(warned[0]).contains(" — fix: "), "{:?}", warned[0]);
        // In no category, it isn't opened from the launcher.
        let uncategorized = viz_page(
            &format!("params:\n{params}"),
            "SELECT :request_id || :state || :q || :thread_id AS a",
            "",
        );
        let (_d, ext) = load_x(&[("p", &uncategorized)], "");
        assert!(ext.warnings.iter().all(|w| !w.contains("opens empty")));
    }

    /// What the app ships follows its own page-layout rules.
    #[test]
    fn the_bundled_pages_have_no_layout_warning() {
        let dir = tempfile::tempdir().unwrap();
        let exts = load_extensions(dir.path());
        let bundled: Vec<&Extension> = exts.iter().filter(|e| e.origin == "bundled").collect();
        assert_eq!(bundled.len(), crate::bundled_extensions::BUNDLED.len());
        for e in bundled {
            let layout = layout_only(&e.warnings);
            assert!(layout.is_empty(), "{}: {layout:#?}", e.name);
        }
    }
    /// A check names each query that reads a physical table (a page's
    /// loader, an advisory, a collector's `input`): only the published
    /// views are the extension's to read, and a table is not one of them.
    #[tokio::test]
    async fn a_check_names_a_query_that_reads_a_table() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/tbl/extension.yaml",
            "manifest: 2\nname: tbl\nintent:\n  purpose: test\nadvisories:\n  - id: peek\n    on: turn-end\n    query: SELECT title AS message FROM threads\ncollectors:\n  - id: sum\n    runtime: starlark\n    entry: sum.star\n    input: SELECT title FROM threads\n    entities:\n      - { name: notes, key: n, columns: { n: int } }\n",
        );
        write(
            dir.path(),
            ".oxplow/extensions/tbl/sum.star",
            "def transform(x):\n    return {\"notes\": []}\n",
        );
        write(
            dir.path(),
            ".oxplow/extensions/tbl/pages/all.yaml",
            &viz_page("title: All\n", "SELECT title FROM threads", ""),
        );
        let e = validate_extension(&layer().await, &cat(), dir.path(), "tbl", None)
            .await
            .unwrap();
        for what in ["advisory peek", "loader `q`", "collector `sum` input"] {
            let found = e
                .errors
                .iter()
                .find(|m| m.contains(what) && m.contains("`threads` is a physical table"));
            let found = found.unwrap_or_else(|| panic!("{what}: {:?}", e.errors));
            assert!(found.contains("v_thread"), "{found:?}");
        }
    }

    /// Validation checks every block's columns, not only the chart's.
    #[tokio::test]
    async fn validate_checks_structure_columns_exist() {
        let (d, _) = load_x(
            &[(
                "a",
                &viz_page(
                    "",
                    "SELECT 'x' AS l",
                    "viz: steps\nsteps: { label: l, status: gone }\n",
                ),
            )],
            "",
        );
        let v = validate_extension(&layer().await, &cat(), d.path(), "x", None)
            .await
            .unwrap();
        let errs = shown_errors(&v);
        assert!(
            errs.contains("a.yaml: node `q`: steps column `gone`"),
            "{errs}"
        );
    }

    /// A `sections` viz parses its role block; it needs a `title`, and
    /// every column it names (title, id, link, body) must be in the
    /// loader's result.
    #[tokio::test]
    async fn sections_need_a_title_and_name_columns_the_loader_has() {
        let (d, ext) = load_x(
            &[
                (
                    "ok",
                    &viz_page(
                        "",
                        "SELECT 'a' AS id, 'A' AS name, 'oxplow:x/y' AS uri, 'hi' AS note",
                        "viz: sections\nsections: { title: name, id: id, link: uri, body: note }\n",
                    ),
                ),
                ("notitle", &viz_page("", "SELECT 1", "viz: sections\n")),
                (
                    "gone",
                    &viz_page(
                        "",
                        "SELECT 'A' AS name",
                        "viz: sections\nsections: { title: name, link: nolink, body: nobody, id: noid }\n",
                    ),
                ),
            ],
            "",
        );
        let ok = node(&ext, "ok")
            .expect("loads")
            .sections
            .as_ref()
            .unwrap()
            .clone();
        assert_eq!(ok.title.as_deref(), Some("name"));
        assert_eq!(ok.link.as_deref(), Some("uri"));
        assert_eq!(ok.body.as_deref(), Some("note"));
        assert!(node(&ext, "notitle").is_none());
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("notitle.yaml") && errs.contains("`sections: { title: <column> }`"),
            "{errs}"
        );
        let v = validate_extension(&layer().await, &cat(), d.path(), "x", None)
            .await
            .unwrap();
        let errs = shown_errors(&v);
        for k in ["nolink", "nobody", "noid"] {
            assert!(errs.contains(&format!("sections column `{k}`")), "{errs}");
        }
    }

    #[tokio::test]
    async fn validate_checks_chart_and_link_columns_exist() {
        let (d, _) = load_x(
            &[
                (
                    "a",
                    &viz_page(
                        "",
                        "SELECT 'x' AS day, 1 AS n",
                        "viz: bar\nchart: { x: day, y: missing }\n",
                    ),
                ),
                (
                    "b",
                    &viz_page(
                        "",
                        "SELECT 'f.rs' AS path",
                        "columns:\n  - { key: path, link: { kind: file, line: ln } }\n",
                    ),
                ),
            ],
            "",
        );
        let v = validate_extension(&layer().await, &cat(), d.path(), "x", None)
            .await
            .unwrap();
        let errs = shown_errors(&v);
        assert!(
            errs.contains("`missing`") && errs.contains("`ln`"),
            "{errs}"
        );
    }

    #[test]
    fn new_link_kinds_parse() {
        let (_d, ext) = load_x(
            &[(
                "l",
                &viz_page(
                    "",
                    "SELECT 1",
                    "columns:\n  - { key: a, link: { kind: commit } }\n  - { key: b, link: { kind: metric } }\n  - { key: p, link: { kind: page } }\n  - { key: d, link: { kind: file, line: n } }\n",
                ),
            )],
            "",
        );
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        let l = node(&ext, "l").unwrap();
        let kinds: Vec<LinkKind> = l
            .columns
            .iter()
            .map(|c| c.link.as_ref().unwrap().kind)
            .collect();
        assert_eq!(
            kinds,
            vec![
                LinkKind::Commit,
                LinkKind::Metric,
                LinkKind::Page,
                LinkKind::File
            ]
        );
        assert_eq!(
            l.columns[3].link.as_ref().unwrap().line.as_deref(),
            Some("n")
        );
    }

    #[test]
    fn this_repos_own_extension_loads_clean() {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let ext = project_extensions(&repo)
            .into_iter()
            .find(|e| e.name == oxplow_config::collectors::PROJECT_EXTENSION)
            .expect("the repo's own extension");
        assert_eq!(ext.errors, Vec::<Diagnostic>::new());
        assert!(ext.is_own());
        assert!(ext
            .collectors
            .iter()
            .any(|c| c.id == "tests.rust_junit" && c.records.is_some()));
        assert!(ext.collectors.iter().any(|c| c.id == "repo.scan_clone"));
    }

    #[test]
    fn an_extension_metric_names_its_own_collector_and_keeps_out_of_oxplow_keys() {
        let (_d, ext) = load_x(
            &[],
            "measures:\n  - { key: oxplow.loc, title: Lines }\n\
             metrics:\n  - { key: acme.loc, title: Lines, measure: acme.x, expression: \"SUM(value)\", collector: acme.nope }\n",
        );
        assert!(ext.metrics.is_empty(), "{:?}", ext.metrics);
        for needle in [
            "uses the reserved",
            "collector `acme.nope` is not a collector",
        ] {
            assert!(
                ext.errors.iter().any(|e| e.contains(needle)),
                "{needle}: {:?}",
                ext.errors
            );
        }
    }

    #[test]
    fn extensions_declare_measures_metrics_and_fact_collectors() {
        let manifest = [
            "measures:",
            "  - { key: acme.todo, title: TODOs }",
            "metrics:",
            "  - { key: acme.todos, title: TODOs, measure: acme.todo, expression: \"SUM(value)\" }",
            "  - { use: oxplow.rust.unsafe_blocks }",
            "collectors:",
            "  - { id: acme.missing, runtime: starlark, entry: collectors/nope.star, facts: [acme.todo] }",
            "  - { id: acme.shell, runtime: exec, entry: collectors/todo.sh, facts: [acme.todo] }",
            "  - { id: acme.stray, runtime: starlark, entry: collectors/todo.star, facts: [acme.other] }",
            "",
        ]
        .join("\n");
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/x/extension.yaml",
            &format!("manifest: 2\nname: x\nintent:\n  purpose: test\n{manifest}"),
        );
        write(
            dir.path(),
            ".oxplow/extensions/x/collectors/todo.star",
            "def transform(input):\n    return {\"facts\": []}\n",
        );
        let ext = project_extensions(dir.path()).remove(0);
        assert_eq!(ext.measures.len(), 1, "{:?}", ext.errors);
        assert_eq!(ext.metrics.len(), 1, "{:?}", ext.errors);
        // A missing script or program is refused; so is a `use:`, which
        // only the project's config can write.
        assert!(ext.collectors.iter().all(|c| c.id == "acme.stray"));
        for (needle, also) in [
            ("acme.missing", "collectors/nope.star"),
            ("acme.shell", "collectors/todo.sh"),
            ("use: oxplow.rust.unsafe_blocks", "project.yaml"),
        ] {
            assert!(
                ext.errors
                    .iter()
                    .any(|e| e.contains(needle) && e.contains(also)),
                "{needle}: {:?}",
                ext.errors
            );
        }
        // A measure it doesn't declare isn't the load's to judge: the
        // check sees the extensions it may use (`check_measures`).
        assert!(
            !ext.errors.iter().any(|w| w.contains("acme.other")),
            "{:?}",
            ext.errors
        );
        // `gauges:` is a key the manifest doesn't have.
        let (_d, ext) = load_x(&[], "gauges:\n  - { key: acme.x }\n");
        assert!(
            ext.errors
                .iter()
                .any(|e| e.contains("unknown field `gauges`")),
            "{:?}",
            ext.errors
        );
    }

    /// `datasets:` entries with their `datasets/<name>.sql`
    /// load as the extension's datasets; a declaration without its file, a
    /// file without its declaration, and a malformed entry are errors.
    #[test]
    fn extensions_declare_datasets_with_their_sql() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = [
            "manifest: 2",
            "name: x",
            "intent:",
            "  purpose: test",
            "datasets:",
            "  - name: late",
            "    version: 1",
            "    description: Blocked tasks.",
            "    fields:",
            "      - { name: uri, type: TEXT, doc: Task ref. }",
            "  - { name: gone, version: 1, description: No file., fields: [] }",
            "",
        ]
        .join("\n");
        write(dir.path(), ".oxplow/extensions/x/extension.yaml", &manifest);
        write(
            dir.path(),
            ".oxplow/extensions/x/datasets/late.sql",
            "SELECT uri FROM ref('thread') WHERE mark = 'red'",
        );
        write(
            dir.path(),
            ".oxplow/extensions/x/datasets/stray.sql",
            "SELECT 1",
        );
        let ext = project_extensions(dir.path()).remove(0);
        assert_eq!(
            ext.datasets
                .iter()
                .map(|m| m.decl.name.as_str())
                .collect::<Vec<_>>(),
            Vec::<&str>::new(),
            "a broken declaration set loads no datasets"
        );
        let errors = shown_errors(&ext);
        assert!(
            errors.contains(".oxplow/extensions/x/datasets/gone.sql is missing"),
            "{errors}"
        );

        write(
            dir.path(),
            ".oxplow/extensions/x/extension.yaml",
            &manifest.replace(
                "  - { name: gone, version: 1, description: No file., fields: [] }\n",
                "",
            ),
        );
        std::fs::remove_file(dir.path().join(".oxplow/extensions/x/datasets/stray.sql")).unwrap();
        let ext = project_extensions(dir.path()).remove(0);
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        assert_eq!(ext.datasets.len(), 1);
        assert_eq!(
            ext.datasets[0].file,
            ".oxplow/extensions/x/datasets/late.sql"
        );
        assert!(ext.datasets[0].sql.contains("ref('thread')"));

        write(
            dir.path(),
            ".oxplow/extensions/x/datasets/stray.sql",
            "SELECT 1",
        );
        let ext = project_extensions(dir.path()).remove(0);
        assert!(
            shown_errors(&ext).contains("stray.sql has no entry"),
            "{:?}",
            ext.errors
        );

        let (_d, ext) = load_x(&[], "datasets:\n  - { name: late, colour: red }\n");
        assert!(
            ext.errors
                .iter()
                .any(|e| e.contains("datasets") && e.contains("colour")),
            "{:?}",
            ext.errors
        );
    }

    #[test]
    fn extensions_declare_dimensions() {
        let manifest = [
            "dimensions:",
            "  - { key: acme.team, label: Team }",
            "  - { key: acme.prio, entity: v_thread, expr: \"e.mark\" }",
            "  - { key: acme.hot, promote: true }",
            "",
        ]
        .join("\n");
        let (d, _) = load_x(&[], &manifest);
        let ext = project_extensions(d.path()).remove(0);
        let keys: Vec<_> = ext
            .dimensions
            .iter()
            .filter_map(|d| d.key.clone())
            .collect();
        assert_eq!(
            keys,
            vec!["acme.team", "acme.prio", "acme.hot"],
            "{:?}",
            ext.errors
        );
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
    }

    #[test]
    fn a_project_extension_declares_a_program_collector() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/x/extension.yaml",
            "manifest: 2\nname: x\nintent:\n  purpose: test\nmeasures:\n  - { key: acme.todo }\ncollectors:\n  - { id: acme.shell, runtime: exec, entry: collectors/todo.sh, facts: [acme.todo] }\n",
        );
        write(
            dir.path(),
            ".oxplow/extensions/x/collectors/todo.sh",
            "echo",
        );
        let own = project_extensions(dir.path()).remove(0);
        assert!(own.is_own());
        assert!(
            own.collectors.iter().any(|c| c.id == "acme.shell"),
            "{:?}",
            own.errors
        );
    }

    #[test]
    fn an_extension_fact_collector_reads_its_own_script() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/x/extension.yaml",
            "manifest: 2\nname: x\nintent:\n  purpose: test\npermissions: [files.read]\nmeasures:\n  - { key: acme.todo }\ncollectors:\n  - { id: acme.todo_scan, runtime: starlark, entry: collectors/todo.star, on: [snapshot.taken], facts: [acme.todo] }\n",
        );
        write(
            dir.path(),
            ".oxplow/extensions/x/collectors/todo.star",
            "def transform(input):\n    return {\"facts\": []}\n",
        );
        let ext = project_extensions(dir.path()).remove(0);
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        assert_eq!(ext.collectors.len(), 1);
        assert_eq!(
            read_extension_file(dir.path(), &ext.path, "collectors/todo.star").as_deref(),
            Some("def transform(input):\n    return {\"facts\": []}\n")
        );
        assert_eq!(
            read_extension_file(dir.path(), &ext.path, "collectors/none.star"),
            None
        );
    }

    #[test]
    fn alerts_take_a_row_count_or_a_value_threshold() {
        let (_d, ext) = load_x(
            &[
                (
                    "rows",
                    &viz_page("alert: { min_rows: 2, label: Too many }\n", "SELECT 1", ""),
                ),
                (
                    "value",
                    &viz_page("alert: { column: n, above: 5 }\n", "SELECT 1 AS n", ""),
                ),
                (
                    "both",
                    &viz_page(
                        "alert: { min_rows: 1, column: n, above: 5 }\n",
                        "SELECT 1 AS n",
                        "",
                    ),
                ),
                (
                    "nothing",
                    &viz_page("alert: { column: n }\n", "SELECT 1 AS n", ""),
                ),
            ],
            "",
        );
        let alert = |slug: &str| page_of(&ext, slug).map(|p| p.alert.clone().unwrap());
        let rows = alert("rows").unwrap();
        assert_eq!(
            (rows.min_rows, rows.label.as_deref()),
            (Some(2), Some("Too many"))
        );
        let value = alert("value").unwrap();
        assert_eq!(
            (value.column.as_deref(), value.above),
            (Some("n"), Some(5.0))
        );
        assert!(alert("both").is_none() && alert("nothing").is_none());
        assert_eq!(
            ext.errors.iter().filter(|e| e.contains("alert")).count(),
            2,
            "{:?}",
            ext.errors
        );
    }

    #[tokio::test]
    async fn a_run_carries_its_alert_state() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".oxplow/extensions/review/extension.yaml", EXT);
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/rows.yaml",
            &viz_page(
                "title: Rows\nparams: [{ name: n, default: 0 }]\nalert: { min_rows: 2 }\n",
                "SELECT value FROM json_each('[1,2,3]') WHERE value <= :n",
                "",
            ),
        );
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/cov.yaml",
            &viz_page(
                "title: Cov\nparams: [{ name: v, default: 90 }]\nalert: { column: pct, below: 80, label: Coverage low }\n",
                "SELECT :v AS pct",
                "",
            ),
        );
        let svc = services(dir.path()).await;
        let run = |id: &'static str, k: &'static str, v: i64| {
            let svc = svc.clone();
            async move {
                let p = BTreeMap::from([(k.to_string(), SqlCell::Int(v))]);
                run_page(&svc, id, p, ViewContext::default())
                    .await
                    .unwrap()
                    .alert
                    .unwrap()
            }
        };
        let a = run("review/rows", "n", 1).await;
        assert!(!a.firing);
        let a = run("review/rows", "n", 3).await;
        assert!(a.firing);
        assert_eq!(a.message, "3 rows");
        let a = run("review/cov", "v", 72).await;
        assert!(a.firing);
        assert_eq!(a.message, "Coverage low: 72");
        assert!(!run("review/cov", "v", 91).await.firing);
    }

    /// A slot is a core slot or a page's (`<extension>/<page>.<slot>`):
    /// anything else is refused at its line; `ui:` keys are unknown at the
    /// top.
    #[test]
    fn an_unknown_slot_is_an_error_and_ui_keys_stay_under_ui() {
        let (_d, ext) = load_x(
            &[(
                "c",
                &viz_page("params: [{ name: change_id }]\n", "SELECT :change_id AS c", ""),
            )],
            "manifest: 2\nintent:\n  purpose: p\nui:\n  mounts:\n    - { page: c, at: commit }\n    - { page: c, at: commit.sections }\n",
        );
        assert!(ext.ui.page_slots.is_empty());
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("`at: commit` is neither a page's slot")
                && errs.contains("`at: commit.sections` is neither a page's slot")
                && errs.contains("extension.yaml:"),
            "{errs}"
        );
        // Keys that live under `ui:` are unknown at the top.
        for key in ["slot_mounts", "decorators", "mounts"] {
            let (_d, ext) = load_x(
                &[],
                &format!("manifest: 2\nintent:\n  purpose: p\n{key}: []\n"),
            );
            let errs = shown_errors(&ext);
            assert!(
                errs.contains(&format!("unknown field `{key}`")),
                "{key}: {errs}"
            );
        }
    }

    /// A panel is a page in the left nav, bound to a scope, with an
    /// optional badge page whose alert gives its count.
    #[test]
    fn panels_are_scoped_pages_with_a_badge() {
        let open = viz_page(
            "params: [{ name: stream_id, default: '' }]\n",
            "SELECT :stream_id AS s",
            "",
        );
        let count = viz_page(
            "params: [{ name: stream_id, default: '' }]\nalert: { min_rows: 1 }\n",
            "SELECT :stream_id AS s",
            "",
        );
        let quiet = viz_page("", "SELECT 1", "");
        let pages = [
            ("open", open.as_str()),
            ("count", &count),
            ("quiet", &quiet),
        ];
        let (_d, ext) = load_x(
            &pages,
            "manifest: 2\nintent:\n  purpose: p\npanels:\n  - { id: prs, title: PRs, icon: git-pull-request, data_scope: stream, body: open, badge: count }\n",
        );
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        assert_eq!(
            ext.panels,
            vec![ExtensionPanel {
                id: "x/prs".into(),
                extension: "x".into(),
                title: "PRs".into(),
                icon: Some("git-pull-request".into()),
                data_scope: PanelDataScope::Stream,
                body: "x/open".into(),
                badge: Some("x/count".into()),
                open: None,
                collapsed: None,
                count: None,
                dock: false,
            }]
        );
        // A panel may name the page its header opens (a core page,
        // as the Context panel opens the Context page); without one, its body page.
        let (_d, ext) = load_x(
            &pages,
            "manifest: 2\nintent:\n  purpose: p\npanels:\n  - { id: c, title: C, data_scope: project, body: quiet, open: 'oxplow:oxplow/page?page=problems' }\n",
        );
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        assert_eq!(
            ext.panels[0].open.as_deref(),
            Some("oxplow:oxplow/page?page=problems")
        );
        for (panel, says) in [
            (
                "{ id: a, title: A, data_scope: project, body: quiet, open: problems }",
                "`open` must be a page URI",
            ),
            (
                "{ id: a, title: A, data_scope: project, body: quiet, open: 'task:1' }",
                "`open` must be a page URI",
            ),
            (
                "{ id: a, title: A, data_scope: project, body: nope }",
                "its body `nope` isn't one of this extension's pages or parts",
            ),
            (
                "{ id: a, title: A, data_scope: project, body: quiet, badge: quiet }",
                "declares no `badge` or `alert`",
            ),
            (
                "{ id: a, title: A, data_scope: thread, body: open }",
                "page `open` must declare it in `params`",
            ),
            (
                "{ id: a, title: A, data_scope: galaxy, body: open }",
                "data_scope",
            ),
            (
                "{ id: Bad Id, title: A, data_scope: project, body: quiet }",
                "panel id",
            ),
        ] {
            let (_d, ext) = load_x(
                &pages,
                &format!("manifest: 2\nintent:\n  purpose: p\npanels:\n  - {panel}\n"),
            );
            let errs = shown_errors(&ext);
            assert!(
                errs.contains(says) && errs.contains("extension.yaml"),
                "{panel}: {errs}"
            );
            assert!(ext.panels.is_empty(), "{panel}");
        }
    }

    /// `dock: true` puts the panel in the bottom dock; absent, the rail.
    #[test]
    fn a_panel_can_live_in_the_dock() {
        let quiet = viz_page("", "SELECT 1", "");
        let (_d, ext) = load_x(
            &[("quiet", &quiet)],
            "manifest: 2\nintent:\n  purpose: p\npanels:\n  - { id: d, title: D, data_scope: project, body: quiet, dock: true }\n  - { id: r, title: R, data_scope: project, body: quiet }\n",
        );
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        assert!(ext.panels[0].dock);
        assert!(!ext.panels[1].dock);
    }

    /// A panel may name a page its collapsed header shows (one line,
    /// compact) and a page whose row count (or `number`) is its header
    /// count — checked like `body` and `badge`.
    #[test]
    fn panels_summarize_with_collapsed_and_count_pages() {
        let scoped = |node: &str| {
            viz_page(
                "params: [{ name: stream_id, default: '' }]\n",
                "SELECT :stream_id AS s",
                node,
            )
        };
        let (open, line, n) = (scoped(""), scoped(""), scoped("viz: number\n"));
        let quiet = viz_page("", "SELECT 1", "");
        let pages = [
            ("open", open.as_str()),
            ("line", &line),
            ("n", &n),
            ("quiet", &quiet),
        ];
        let (_d, ext) = load_x(
            &pages,
            "manifest: 2\nintent:\n  purpose: p\npanels:\n  - { id: w, title: W, data_scope: stream, body: open, collapsed: line, count: n }\n",
        );
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        assert_eq!(ext.panels[0].collapsed.as_deref(), Some("x/line"));
        assert_eq!(ext.panels[0].count.as_deref(), Some("x/n"));
        for (panel, says) in [
            (
                "{ id: a, title: A, data_scope: project, body: quiet, collapsed: nope }",
                "its collapsed `nope` isn't one of this extension's pages or parts",
            ),
            (
                "{ id: a, title: A, data_scope: project, body: quiet, count: nope }",
                "its count `nope` isn't one of this extension's pages or parts",
            ),
            (
                "{ id: a, title: A, data_scope: stream, body: open, collapsed: quiet }",
                "page `quiet` must declare it in `params`",
            ),
            (
                "{ id: a, title: A, data_scope: stream, body: open, count: quiet }",
                "page `quiet` must declare it in `params`",
            ),
        ] {
            let (_d, ext) = load_x(
                &pages,
                &format!("manifest: 2\nintent:\n  purpose: p\npanels:\n  - {panel}\n"),
            );
            let errs = shown_errors(&ext);
            assert!(errs.contains(says), "{panel}: {errs}");
            assert!(ext.panels.is_empty(), "{panel}");
        }
    }

    /// A list or table can group its rows under headings (`group`),
    /// highlight one (`emphasis`), indent some (`depth`), and draw a
    /// cell's icon and tone from other columns; an action can sit in a
    /// group's heading. Shapes are checked at load; the columns they name,
    /// against the loader's result by `oxplow_validate_extension`.
    #[test]
    fn nodes_group_and_style_their_rows() {
        let (_d, ext) = load_x(
            &[
                (
                    "a",
                    &viz_page(
                        "params: [{ name: stream_id, default: '' }]\n",
                        "SELECT 1 AS id, 'Ready' AS bucket, 'oxplow:oxplow/page?page=tasks' AS bucket_ref, 1 AS current, 0 AS indent, 'done' AS glyph, 'success' AS hue",
                        "viz: list\ngroup: { by: bucket, link: { kind: page, from: bucket_ref } }\nemphasis: current\ndepth: indent\nedge: hue\ncolumns:\n  - { key: id, icon: glyph, tone: hue }\nactions:\n  - { id: add, label: '+', command: oxplow.task.create, group: Ready, input: { stream: '{{param.stream_id}}' } }\n",
                    ),
                ),
                ("t", &viz_page("", "SELECT 1 AS id, NULL AS p, 'x' AS l, 1 AS on_", "viz: tree\ntree: { id: id, parent: p, label: l }\nemphasis: on_\n")),
                ("b", &viz_page("", "SELECT 1 AS id, NULL AS p, 'x' AS l", "viz: tree\ntree: { id: id, parent: p, label: l }\ngroup: { by: l }\n")),
                ("c", &viz_page("", "SELECT 1", "viz: list\ngroup: { link: { kind: page } }\n")),
                ("d", &viz_page("", "SELECT 1", "viz: number\ndepth: n\n")),
                ("e", &viz_page("", "SELECT 1", "viz: list\nactions: [{ id: x, label: X, command: a.b.c, group: Ready }]\n")),
                ("f", &viz_page("", "SELECT 1", "viz: list\ngroup: { by: g }\nactions: [{ id: x, label: X, command: a.b.c, group: Ready, row: true }]\n")),
                ("g", &viz_page("", "SELECT 1 AS x, 2 AS y", "viz: bar\nchart: { x: x, y: y }\nemphasis: x\n")),
                // A group's row caps draw a "+N more" only a list has.
                ("h", &viz_page("", "SELECT 1 AS g", "viz: table\ngroup: { by: g, compact: { Ready: 2 } }\n")),
                // A coloured edge is a list's or a table's row.
                ("i", &viz_page("", "SELECT 1 AS id, NULL AS p, 'x' AS l", "viz: tree\ntree: { id: id, parent: p, label: l }\nedge: l\n")),
                // One line per row is a table's: its cells cut to one line.
                ("j", &viz_page("", "SELECT 1 AS id", "viz: list\nsingle_line: true\n")),
                ("k", &viz_page("", "SELECT 1 AS id", "viz: table\nsingle_line: true\n")),
                // Only a table offers "Show as": a list's rows are not a chart's.
                ("l", &viz_page("", "SELECT 1 AS id", "viz: list\nchartable: true\n")),
                ("m", &viz_page("", "SELECT 1 AS id", "viz: table\nchartable: true\n")),
            ],
            "",
        );
        let a = node(&ext, "a").expect("a grouped, styled list loads");
        assert_eq!(
            a.group,
            Some(VizGroup {
                by: "bucket".into(),
                link: Some(ColumnLink {
                    kind: LinkKind::Page,
                    from: Some("bucket_ref".into()),
                    line: None,
                    base: None,
                    head: None,
                }),
                values: Vec::new(),
                labels: Default::default(),
                compact: Default::default(),
                grown: Default::default(),
            })
        );
        assert_eq!(a.emphasis.as_deref(), Some("current"));
        assert_eq!(a.depth.as_deref(), Some("indent"));
        assert_eq!(a.edge.as_deref(), Some("hue"));
        assert_eq!(a.columns[0].icon.as_deref(), Some("glyph"));
        assert_eq!(a.columns[0].tone.as_deref(), Some("hue"));
        assert_eq!(a.actions[0].group.as_deref(), Some("Ready"));
        assert!(node(&ext, "t").is_some(), "a tree may emphasize");
        assert!(
            node(&ext, "k")
                .expect("a single-line table loads")
                .single_line
        );
        assert!(node(&ext, "m").expect("a chartable table loads").chartable);
        assert!(
            !node(&ext, "k").unwrap().chartable,
            "a table is not chartable unless it says so"
        );
        for (slug, needle) in [
            ("b", "`group` is only for `list`, `table` and `board`"),
            ("c", "missing field `by`"),
            ("d", "`depth` is only for `list` and `table`"),
            ("e", "`group: Ready` needs the viz to have a `group`"),
            ("f", "a group action isn't a row action"),
            ("g", "`emphasis` is only for `list`, `table` and `tree`"),
            ("h", "`group.compact` and `group.grown` are only for `list`"),
            ("i", "`edge` is only for `list` and `table`"),
            ("j", "`single_line` is only for `table`"),
            ("l", "`chartable` is only for `table`"),
        ] {
            assert!(page_of(&ext, slug).is_none(), "{slug} should fail");
            assert!(
                ext.errors
                    .iter()
                    .any(|e| e.contains(&format!("{slug}.yaml")) && e.contains(needle)),
                "{slug}: {:?}",
                ext.errors
            );
        }
    }

    /// The columns `group`, `emphasis`, `depth` and a column's `icon` /
    /// `tone` name must be in the loader's result (`oxplow_validate_extension`).
    #[tokio::test]
    async fn validate_checks_row_style_columns() {
        let (d, _) = load_x(
            &[(
                "a",
                &viz_page(
                    "",
                    "SELECT 1 AS id",
                    "viz: table\ngroup: { by: g1, link: { kind: page, from: g2 } }\nemphasis: e1\ndepth: d1\nedge: x1\ncolumns:\n  - { key: id, icon: i1, tone: t1 }\n",
                ),
            )],
            "",
        );
        let v = validate_extension(&layer().await, &cat(), d.path(), "x", None)
            .await
            .unwrap();
        let errs = shown_errors(&v);
        for k in ["g1", "g2", "e1", "d1", "x1", "i1", "t1"] {
            assert!(errs.contains(&format!("`{k}`")), "{k}: {errs}");
        }
    }

    /// A column's `highlight` names a param the page declares: the text
    /// of the param's value is marked wherever the cell has it.
    #[test]
    fn a_columns_highlight_names_a_declared_param() {
        let (_d, ext) = load_x(
            &[
                (
                    "a",
                    &viz_page(
                        "params: [{ name: filter, default: '' }]\n",
                        "SELECT 'x' AS t",
                        "columns:\n  - { key: t, highlight: filter }\n",
                    ),
                ),
                (
                    "b",
                    &viz_page(
                        "",
                        "SELECT 'x' AS t",
                        "columns:\n  - { key: t, highlight: nope }\n",
                    ),
                ),
            ],
            "",
        );
        let a = node(&ext, "a").expect("loads");
        assert_eq!(a.columns[0].highlight.as_deref(), Some("filter"));
        assert!(page_of(&ext, "b").is_none());
        assert!(
            ext.errors
                .iter()
                .any(|e| e.contains("b.yaml") && e.contains("`highlight: nope`")),
            "{:?}",
            ext.errors
        );
    }

    /// An action is a command. Its placeholders must name a param (or, in
    /// a row action, a column); anything else is refused.
    #[test]
    fn actions_are_commands() {
        let (_d, ext) = load_x(
            &[
                (
                    "a",
                    &viz_page(
                        "params: [{ name: item, default: '' }]\n",
                        "SELECT 1 AS id",
                        "actions:\n  - { id: finish, label: Finish, command: oxplow.task.transition, input: { uri: '{{param.item}}', to: done } }\n  - { id: row, label: Row, command: oxplow.task.transition, row: true, input: { uri: 'task:oxplow:tsk{{row.id}}', to: done } }\n",
                    ),
                ),
                ("b", &viz_page("", "SELECT 1", "actions: [copy]\n")),
                ("c", &viz_page("", "SELECT 1", "actions: [{ action: run-source, source: a/b }]\n")),
                ("d", &viz_page("", "SELECT 1", "actions: [{ id: x, label: X, command: oxplow.task.create, input: { title: '{{param.nope}}' } }]\n")),
                ("e", &viz_page("", "SELECT 1", "actions: [{ id: x, label: X, command: oxplow.task.create, input: { title: '{{row.id}}' } }]\n")),
                ("f", &viz_page("", "SELECT 1", "actions: [{ id: x, label: X, command: Not-A-Name }]\n")),
                ("g", &viz_page("", "SELECT 1", "actions: [{ id: x, label: X, command: a.b.c }, { id: x, label: Y, command: a.b.d }]\n")),
                // A whole-page action is never a row's: the row is a node's.
                ("h", &viz_page("actions: [{ id: x, label: X, command: a.b.c, row: true }]\n", "SELECT 1", "")),
            ],
            "",
        );
        let a = node(&ext, "a").expect("valid actions load");
        assert_eq!(
            a.actions
                .iter()
                .map(|x| (x.id.as_str(), x.command.as_deref().unwrap(), x.row))
                .collect::<Vec<_>>(),
            vec![
                ("finish", "oxplow.task.transition", false),
                ("row", "oxplow.task.transition", true)
            ]
        );
        for (slug, needle) in [
            ("b", "actions:"),
            ("c", "unknown field `action`"),
            ("d", "names no param"),
            ("e", "needs `row: true`"),
            ("f", "command id"),
            ("g", "twice"),
            ("h", "a row action goes on the viz node that shows the row"),
        ] {
            assert!(page_of(&ext, slug).is_none(), "{slug} should fail");
            assert!(
                ext.errors
                    .iter()
                    .any(|e| e.contains(&format!("{slug}.yaml")) && e.contains(needle)),
                "{slug}: {:?}",
                ext.errors
            );
        }
    }

    /// What becomes of the page after an action, or a form's submit:
    /// `then: open` (default) | `replace` | `stay` | `close`.
    #[test]
    fn an_action_says_what_becomes_of_its_page() {
        let (_d, ext) = load_x(
            &[
                (
                    "a",
                    &viz_page(
                        "",
                        "SELECT 1",
                        "actions:\n  - { id: plain, label: P, command: a.b.c }\n  - { id: gone, label: G, command: a.b.c, then: replace }\n  - { id: again, label: A, command: a.b.c, then: stay }\n",
                    ),
                ),
                (
                    "f",
                    "title: F\nview: { viz: form, form: { command: a.b.c, then: replace } }\n",
                ),
                ("b", &viz_page("", "SELECT 1", "actions: [{ id: x, label: X, command: a.b.c, then: away }]\n")),
            ],
            "",
        );
        let a = node(&ext, "a").expect("a loads");
        assert_eq!(
            a.actions.iter().map(|x| x.then).collect::<Vec<_>>(),
            vec![ActionThen::Open, ActionThen::Replace, ActionThen::Stay]
        );
        let f = node(&ext, "f").expect("f loads");
        assert_eq!(f.form.as_ref().map(|x| x.then), Some(ActionThen::Replace));
        assert!(page_of(&ext, "b").is_none());
        assert!(
            ext.errors
                .iter()
                .any(|e| e.contains("b.yaml") && e.contains("away")),
            "{:?}",
            ext.errors
        );
    }

    /// A form action's `fields` carry the person's label and help for each
    /// field it shows; each refusal names the action's problem.
    #[test]
    fn a_form_action_says_how_its_fields_read() {
        let act = |spec: &str| {
            viz_page(
                "",
                "SELECT 1",
                &format!("actions: [{{ id: x, label: X, command: a.b.c, {spec} }}]\n"),
            )
        };
        let (_d, ext) = load_x(
            &[
                (
                    "a",
                    &act("form: true, input: { s: a }, fixed: [s], fields: [{ name: title, label: Name, help: Shown to people }, native]"),
                ),
                ("nonform", &act("fields: [title]")),
                ("twice", &act("form: true, fields: [title, title]")),
                ("fixed", &act("form: true, input: { s: a }, fixed: [s], fields: [s]")),
                ("secret", &act("form: true, fields: [{ name: k, secret: true }]")),
                ("cond", &act("form: true, fields: [{ name: a, visible_if: { zz: 1 } }]")),
                ("about", &act("form: true, row: true, about: n")),
                ("aboutpage", &act("form: true, about: n")),
            ],
            "",
        );
        let about = node(&ext, "about").expect("about loads");
        assert_eq!(about.actions[0].about.as_deref(), Some("n"));
        let a = node(&ext, "a").expect("a loads");
        let fields = &a.actions[0].fields;
        assert_eq!(fields.len(), 2);
        assert!(matches!(
            &fields[0],
            FormField::Spec(FormFieldSpec { name, label: Some(l), help: Some(h), .. })
                if name == "title" && l == "Name" && h == "Shown to people"
        ));
        for (slug, why) in [
            ("nonform", "`fields` is for a form action"),
            ("twice", "names `title` twice"),
            ("fixed", "which is `fixed`"),
            ("secret", "can't be `secret`"),
            ("cond", "`visible_if` names `zz`"),
            ("aboutpage", "`about` is for a row action's form"),
        ] {
            assert!(page_of(&ext, slug).is_none(), "{slug}");
            assert!(
                ext.errors
                    .iter()
                    .any(|e| e.contains(&format!("{slug}.yaml")) && e.contains(why)),
                "{slug}: {:?}",
                ext.errors
            );
        }
    }

    /// A form action's `fields` must be inputs of its command: the check
    /// names the one that isn't, and the ones that are pass.
    #[test]
    fn a_form_actions_fields_must_be_inputs_of_its_command() {
        let page = |fields: &str| {
            viz_page("", "SELECT 1", &format!("actions: [{{ id: x, label: X, command: a.b.c, form: true, fields: {fields} }}]\n"))
        };
        let (_d, mut ext) = load_x(
            &[("ok", &page("[title]")), ("bad", &page("[title, nope]"))],
            "",
        );
        let schema = |name: &str| {
            (name == "a.b.c")
                .then(|| serde_json::json!({ "properties": { "title": {}, "native": {} } }))
        };
        check_action_fields(&mut ext, Some(&schema));
        assert_eq!(ext.errors.len(), 1, "{:?}", ext.errors);
        assert!(
            ext.errors[0].contains("bad.yaml")
                && ext.errors[0].contains("`nope`")
                && ext.errors[0].contains("inputs: title, native"),
            "{:?}",
            ext.errors
        );
    }

    /// An edit form says so; a field may show only for some values of
    /// another and may be secret; a field's choices come from a page of
    /// the extension; each refusal names the form's problem.
    #[test]
    fn a_form_edits_shows_fields_by_value_and_keeps_secrets() {
        let form = |spec: &str| format!("title: F\nview:\n  viz: form\n  form: {spec}\n");
        let (_d, ext) = load_tree(
            &[
                (
                    "pages/e.yaml",
                    "title: E\nview:\n  viz: form\n  form:\n    command: a.b.c\n    mode: edit\n    fields:\n      - kind\n      - { name: url, visible_if: { kind: [http, https] } }\n      - { name: token, secret: true, visible_if: { kind: https } }\n",
                ),
                ("queries/fields.yaml", "title: Fields\nloaders:\n  rows: { rows: [{ name: kind, title: Kind, kind: text }] }\n"),
                ("pages/p.yaml", &form("{ command: a.b.c, fields: [title] }")),
                ("pages/self.yaml", &form("{ command: a.b.c, fields: [{ name: a, visible_if: { a: x } }] }")),
                ("pages/unknown.yaml", &form("{ command: a.b.c, fields: [a, { name: b, visible_if: { gone: x } }] }")),
                ("pages/fixedsecret.yaml", &form("{ command: a.b.c, defaults: { a: 1 }, fixed: [a], fields: [{ name: a, secret: true }] }")),
                ("pages/nofields.yaml", &form("{ command: a.b.c, mode: edit }")),
                ("pages/again.yaml", &form("{ command: a.b.c, fields: [a, { name: n, from: again }, { name: m, from: x/fields }], again: { label: Again, keep: [a, n] } }")),
                ("pages/keepgone.yaml", &form("{ command: a.b.c, fields: [a], again: { label: Again, keep: [gone] } }")),
                ("pages/fromgone.yaml", &form("{ command: a.b.c, fields: [{ name: n, from: x/nothing }] }")),
            ],
        );
        let e = node(&ext, "e").unwrap_or_else(|| panic!("e: {:?}", ext.errors));
        let form = e.form.as_ref().expect("a form");
        assert_eq!(form.mode, FormMode::Edit);
        let fields = form.fields.as_ref().expect("fields");
        assert_eq!(
            fields
                .iter()
                .map(|f| (f.name(), f.secret()))
                .collect::<Vec<_>>(),
            vec![("kind", false), ("url", false), ("token", true)]
        );
        assert_eq!(
            fields[1].visible_if().get("kind"),
            Some(&FieldValues::Any(vec![
                FieldValue::Text("http".into()),
                FieldValue::Text("https".into())
            ]))
        );
        let p = node(&ext, "p").expect("p loads");
        assert_eq!(p.form.as_ref().map(|f| f.mode), Some(FormMode::Create));
        let said = |slug: &str| {
            ext.errors
                .iter()
                .find(|e| e.contains(&format!("{slug}.yaml")))
                .map(|e| ext.shown(e))
                .unwrap_or_default()
        };
        for (slug, says) in [
            ("self", "`a` can't show by its own value"),
            (
                "unknown",
                "`visible_if` names `gone`, which isn't one of its `fields`",
            ),
            ("fixedsecret", "`a` can't be both fixed and secret"),
            ("nofields", "`mode: edit` needs `fields`"),
            ("keepgone", "`again.keep` names `gone`"),
            (
                "fromgone",
                "form field `n`: `from` names `x/nothing`, which isn't one of this extension's pages, parts or queries",
            ),
        ] {
            assert!(said(slug).contains(says), "{slug}: {:?}", ext.errors);
            assert!(page_of(&ext, slug).is_none(), "{slug} loaded");
        }
        // A field's choices may come from the form's own page.
        let again = node(&ext, "again");
        let form = again
            .and_then(|l| l.form.as_ref())
            .unwrap_or_else(|| panic!("again: {:?}", ext.errors));
        assert_eq!(form.again.as_ref().unwrap().keep, ["a", "n"]);
        assert_eq!(form.fields.as_ref().unwrap()[1].from(), Some("x/again"));
    }

    /// A row action's `{{row.x}}` must be a column the loader returns.
    #[tokio::test]
    async fn validate_checks_row_action_columns() {
        let (d, _) = load_x(
            &[(
                "a",
                &viz_page(
                    "",
                    "SELECT 1 AS id",
                    "actions: [{ id: x, label: X, command: a.b.c, row: true, input: { v: '{{row.gone}}' } }]\n",
                ),
            )],
            "",
        );
        let v = validate_extension(&layer().await, &cat(), d.path(), "x", None)
            .await
            .unwrap();
        assert!(
            shown_errors(&v).contains("`{{row.gone}}`"),
            "{:?}",
            v.errors
        );
    }

    /// A page's `label` reads the first loader's row: check warns when it
    /// names a column that loader doesn't return.
    #[tokio::test]
    async fn validate_warns_when_the_label_names_a_column_the_first_loader_lacks() {
        let page = |label: &str| viz_page(&format!("label: '{label}'\n"), "SELECT 1 AS title", "");
        let (d, _) = load_x(
            &[
                ("lacks", &page("Def: {{row.scope}}")),
                ("has", &page("Def: {{row.title}}")),
            ],
            "",
        );
        let v = validate_extension(&layer().await, &cat(), d.path(), "x", None)
            .await
            .unwrap();
        let said: Vec<String> = v.warnings.iter().map(|w| v.shown(w)).collect();
        let hits: Vec<&String> = said
            .iter()
            .filter(|w| w.contains("`{{row.scope}}`"))
            .collect();
        assert_eq!(hits.len(), 1, "{said:?}");
        assert!(hits[0].contains("lacks.yaml"), "{hits:?}");
        assert!(
            said.iter().all(|w| !w.contains("row.title")),
            "a returned column is fine: {said:?}"
        );
    }

    #[test]
    fn refresh_is_opt_in_on_a_page() {
        let (a, b) = (
            viz_page("", "SELECT 1", ""),
            viz_page("refresh: true\n", "SELECT 1", ""),
        );
        let (_d, ext) = load_x(
            &[("a", &a), ("b", &b)],
            "manifest: 2\nintent:\n  purpose: p\n",
        );
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        assert!(!page_of(&ext, "a").unwrap().refresh);
        assert!(page_of(&ext, "b").unwrap().refresh);
    }

    /// A page's launcher metadata: its category, keywords and icon, and
    /// a page with none is opened only from elsewhere. An unknown category or an icon oxplow doesn't
    /// draw is refused.
    #[test]
    fn launcher_metadata_parses_and_is_checked() {
        let (_d, ext) = load_x(
            &[
                (
                    "a",
                    &viz_page(
                        "category: Activity\nkeywords: pull requests\nicon: git-pull-request\n",
                        "SELECT 1",
                        "",
                    ),
                ),
                ("b", &viz_page("", "SELECT 1", "")),
                ("c", &viz_page("category: Nowhere\n", "SELECT 1", "")),
                ("d", &viz_page("icon: unicorn\n", "SELECT 1", "")),
            ],
            "",
        );
        let page = |slug: &str| page_of(&ext, slug);
        let a = page("a").unwrap_or_else(|| panic!("{:?}", ext.errors));
        assert_eq!(a.category, Some(LauncherCategory::Activity));
        assert_eq!(a.keywords.as_deref(), Some("pull requests"));
        assert_eq!(a.icon.as_deref(), Some("git-pull-request"));
        assert!(page("b").unwrap().category.is_none());
        assert!(page("c").is_none() && page("d").is_none());
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("c.yaml") && errs.contains("Nowhere"),
            "{errs}"
        );
        assert!(
            errs.contains("d.yaml") && errs.contains("`icon: unicorn` isn't one oxplow draws"),
            "{errs}"
        );
    }

    /// A page's icons (its own, its choices' options', its actions') may be
    /// an svg the extension brings (`assets/<name>.svg`), published as a
    /// data URI like a resource's; a missing svg or a name oxplow doesn't
    /// draw is an error at the page.
    #[test]
    fn a_pages_icons_may_be_svgs_the_extension_brings() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M0 0h1v1z"/></svg>"#;
        let choice = |icon: &str| {
            format!(
                "params:\n  - name: show\n    role: filter\n    default: a\n    options:\n      - {{ value: a, label: A, icon: {icon} }}\n      - {{ value: b, label: B, icon: star }}\n"
            )
        };
        let (_d, ext) = load_tree(&[
            ("assets/own.svg", svg),
            (
                "pages/a.yaml",
                &viz_page(
                    &format!("icon: assets/own.svg\n{}", choice("assets/own.svg")),
                    "SELECT 1",
                    "actions:\n  - { id: go, label: Go, command: x.y.z, icon: assets/own.svg }",
                ),
            ),
            (
                "pages/b.yaml",
                &viz_page(&choice("unicorn"), "SELECT 1", ""),
            ),
            (
                "pages/c.yaml",
                &viz_page("icon: assets/gone.svg\n", "SELECT 1", ""),
            ),
        ]);
        let uri = format!(
            "data:image/svg+xml;base64,{}",
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, svg)
        );
        let a = page_of(&ext, "a").unwrap_or_else(|| panic!("{:?}", ext.errors));
        assert_eq!(a.icon.as_deref(), Some(uri.as_str()));
        let options = &a.params[0].options;
        assert_eq!(options[0].icon.as_deref(), Some(uri.as_str()));
        assert_eq!(options[1].icon.as_deref(), Some("star"));
        assert_eq!(
            node(&ext, "a").unwrap().actions[0].icon.as_deref(),
            Some(uri.as_str())
        );
        assert!(page_of(&ext, "b").is_none() && page_of(&ext, "c").is_none());
        let errs = shown_errors(&ext);
        assert!(
            errs.contains("b.yaml") && errs.contains("`icon: unicorn` isn't one oxplow draws"),
            "{errs}"
        );
        assert!(
            errs.contains("c.yaml") && errs.contains("no file `assets/gone.svg`"),
            "{errs}"
        );
    }

    /// A page's id is its file's name: one that isn't kebab-case is an
    /// error.
    #[test]
    fn a_page_file_names_a_valid_id() {
        let (_d, ext) = load_x(&[("Bad_Page", &viz_page("", "SELECT 1", ""))], "");
        let errs = shown_errors(&ext);
        assert!(errs.contains("Bad_Page"), "{errs}");
    }

    #[tokio::test]
    async fn disabled_extensions_load_empty_and_their_pages_refuse_to_run() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".oxplow/extensions/review/extension.yaml", EXT);
        write(
            dir.path(),
            ".oxplow/extensions/review/pages/by-status.yaml",
            PAGE,
        );
        write(
            dir.path(),
            ".oxplow/local.yaml",
            &format!(
                "oxplow.extensions.review.enabled: false\n{}",
                crate::test_fixtures::optional_shipped_disabled()
            ),
        );
        let exts = load_extensions(dir.path());
        for name in ["review", "oxplow-bundled"] {
            let e = exts.iter().find(|e| e.name == name).unwrap();
            assert!(!e.enabled, "{name}");
            assert!(
                e.ui.page_slots.is_empty() && e.collectors.is_empty() && e.panels.is_empty(),
                "{name}"
            );
        }
        let err = cat().find_page(dir.path(), "review/by-status").unwrap_err();
        assert!(err.to_string().contains("disabled"), "{err}");
        // What runs holds no page of a disabled extension.
        let svc = services(dir.path()).await;
        let err = run_page(
            &svc,
            "review/by-status",
            BTreeMap::new(),
            ViewContext::default(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("review/by-status"), "{err}");
    }

    #[tokio::test]
    async fn advisories_parse_and_validate_their_columns() {
        let (d, ext) = load_x(
            &[],
            "permissions: [agent.write]\nadvisories:\n  - id: low-coverage\n    on: post-tool-use\n    once_per: request\n    query: SELECT 'add tests' AS message WHERE :request_id IS NOT NULL\n  - id: crossings\n    on: prompt\n    once_per: row\n    heading: '# Metric thresholds'\n    query: SELECT 'x' AS message, 'k' AS key\n  - id: nokey\n    on: prompt\n    once_per: row\n    query: SELECT 'x' AS message\n  - id: Bad Id\n    on: prompt\n    query: SELECT 1\n",
        );
        let ids: Vec<&str> = ext.advisories.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, vec!["low-coverage", "crossings", "nokey"]);
        assert_eq!(ext.advisories[0].on, AdvisoryOn::PostToolUse);
        assert_eq!(ext.advisories[1].once_per, AdvisoryOncePer::Row);
        assert_eq!(
            ext.advisories[1].heading.as_deref(),
            Some("# Metric thresholds")
        );
        assert!(shown_errors(&ext).contains("Bad Id"), "{:?}", ext.errors);

        let v = validate_extension(&layer().await, &cat(), d.path(), "x", None)
            .await
            .unwrap();
        let errs = shown_errors(&v);
        assert!(errs.contains("nokey") && errs.contains("`key`"), "{errs}");
        assert!(
            !errs.contains("low-coverage") && !errs.contains("crossings"),
            "{errs}"
        );
    }

    /// A check dry-runs each agent context with its params NULL: a query
    /// that fails, or returns no `text` column, is an error; one that
    /// returns no row is fine. Each is a contribution in the catalog.
    #[tokio::test]
    async fn agent_contexts_are_dry_run_by_the_check() {
        let (d, ext) = load_x(
            &[],
            "permissions: [agent.write]\ncontext:\n  - id: fine\n    doc: Fine.\n    query: SELECT 'x' AS text WHERE :thread_id IS NOT NULL AND :stream_id IS NULL AND :request_id IS NULL\n  - id: notext\n    doc: No text.\n    query: SELECT 'x' AS message\n  - id: broken\n    doc: Broken.\n    query: SELECT nope FROM nowhere\n",
        );
        assert_eq!(
            ext.contexts
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec!["fine", "notext", "broken"]
        );
        assert!(ext.contributions.iter().any(|c| c.id.kind
            == oxplow_domain::contribution::ContributionKind::AgentContext
            && c.id.local == "fine"
            && c.description.as_deref() == Some("Fine.")));
        let v = validate_extension(&layer().await, &cat(), d.path(), "x", None)
            .await
            .unwrap();
        let errs = shown_errors(&v);
        assert!(
            errs.contains("context `notext`: the query must return a `text` column"),
            "{errs}"
        );
        assert!(errs.contains("context `broken`"), "{errs}");
        assert!(!errs.contains("context `fine`"), "{errs}");
    }

    /// A report path read from a setting names a string key of the
    /// extension's own `configuration:`: another key, or none declared, is
    /// a load error.
    #[test]
    fn a_report_path_setting_names_a_string_key_of_the_configuration() {
        let collectors = "collectors:\n  - { id: lint, records: tests, entry: \"oxplow:junit\", report: { path: { setting: /reports/clippy, default: c.json } }, on: { run: test } }\n";
        let schema = |ty: &str| {
            format!(
                "configuration:\n  version: 1\n  schema:\n    type: object\n    properties:\n      reports:\n        type: object\n        properties:\n          clippy: {{ type: {ty} }}\n"
            )
        };
        let (_d, ext) = load_x(&[], &format!("{}{collectors}", schema("string")));
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        for body in [
            format!("{}{collectors}", schema("integer")),
            collectors.to_string(),
        ] {
            let (_d, ext) = load_x(&[], &body);
            assert!(
                ext.errors
                    .iter()
                    .any(|e| e.message.contains("report setting `/reports/clippy`")),
                "{body}: {:?}",
                ext.errors
            );
        }
    }

    /// A test convention naming a language no extension declares is a
    /// warning at its line (the pack may be off), not an error.
    #[test]
    fn a_test_convention_for_an_unknown_language_is_a_warning() {
        let (_d, ext) = load_x(
            &[],
            "test_conventions:\n  - { id: known, languages: [go], paths: ['**/*_test.go'] }\n  - { id: odd, languages: [cobol], paths: ['**/*.cbl'] }\n",
        );
        let issues: Vec<_> = ext
            .errors
            .iter()
            .map(|d| (d.severity, d.code.as_str(), d.line))
            .collect();
        assert_eq!(
            issues,
            [(
                oxplow_domain::diagnostic::Severity::Warning,
                "test_conventions.unknown_language",
                Some(7)
            )],
            "{:?}",
            ext.errors
        );
        assert_eq!(ext.test_conventions.len(), 2, "both still load");
    }

    #[test]
    fn change_link_kinds_name_their_revisions() {
        let (_d, ext) = load_x(
            &[
                (
                    "files",
                    &viz_page(
                        "params: [{ name: path }]\n",
                        "SELECT :path AS path, 1 AS dup",
                        "columns:\n  - { key: path, link: { kind: diff-at, line: ln, base: b, head: h } }\n  - { key: dup, link: { kind: compare, head: h } }\n",
                    ),
                ),
            ],
            "",
        );
        let link = node(&ext, "files").unwrap().columns[0]
            .link
            .clone()
            .unwrap();
        assert_eq!(link.kind, LinkKind::DiffAt);
        assert_eq!(
            (link.base.as_deref(), link.head.as_deref()),
            (Some("b"), Some("h"))
        );
    }

    /// A column can link to a request's Changes page by the request's id
    /// (`request`), as `commit` links a sha.
    #[test]
    fn a_request_link_names_the_column_holding_its_id() {
        let (_d, ext) = load_x(
            &[(
                "requests",
                &viz_page(
                    "",
                    "SELECT 3 AS id, 'Fix it' AS prompt",
                    "columns:\n  - { key: prompt, link: { kind: request, from: id } }\n",
                ),
            )],
            "",
        );
        let link = node(&ext, "requests").unwrap().columns[0]
            .link
            .clone()
            .unwrap();
        assert_eq!(link.kind, LinkKind::Request);
        assert_eq!(link.from.as_deref(), Some("id"));
    }

    /// A page's `label` is what its tab says, `{{param.<name>}}` filled
    /// from its URI: a renderer's names a param of what it renders, any
    /// other page's one of its `params`; a filter (`short`) may shape it.
    /// Its `title` stays its name (launcher, Open with).
    #[test]
    fn a_pages_label_names_its_params() {
        let resources =
            "resources:\n  - { name: pr, label: PR, params: { id: { required: true } } }\n";
        let renderer = |label: &str| {
            viz_page(
                &format!("title: PR\nlabel: '{label}'\nfor: x/pr\nparams: [{{ name: uri }}, {{ name: id }}]\n"),
                "SELECT :id AS id",
                "",
            )
        };
        let route = |label: &str| {
            viz_page(
                &format!("title: Route\nlabel: '{label}'\nparams: [{{ name: id }}]\n"),
                "SELECT :id AS id",
                "",
            )
        };
        let (_d, ext) = load_x(
            &[
                ("pr", &renderer("PR {{param.id}}")),
                ("route", &route("{{ param.id }}")),
                ("short", &renderer("{{row.title}} {{param.id|short}}")),
            ],
            resources,
        );
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        let pr = page_of(&ext, "pr").unwrap();
        assert_eq!(pr.label.as_deref(), Some("PR {{param.id}}"));
        assert_eq!(pr.title, "PR");
        for (page, says) in [
            (
                renderer("{{param.nope}}"),
                "`label` names `nope`, which isn't a param of `x/pr`",
            ),
            (
                route("{{param.nope}}"),
                "`label` names `nope`, which isn't one of its `params`",
            ),
            (
                route("{{nope.id}}"),
                "`label` fills only `{{param.<name>}}`",
            ),
            (renderer("{{param.id|loud}}"), "`label` filter `loud`"),
        ] {
            let (_d, ext) = load_x(&[("a", &page)], resources);
            let errs = shown_errors(&ext);
            assert!(errs.contains(says), "{page}: {errs}");
            assert!(page_of(&ext, "a").is_none(), "{page}");
        }
    }

    /// A page that renders resources says which (`for`), which of their
    /// URIs it takes (`accepts`), and whether it is what they open on
    /// (`default`) — only for the extension's own resources.
    #[test]
    fn a_page_renders_the_resources_it_is_for() {
        let resources =
            "resources:\n  - { name: pr, label: PR, params: { id: { required: true } } }\n";
        let pr = |meta: &str| {
            viz_page(
                &format!("title: PR\nparams: [{{ name: uri }}]\n{meta}"),
                "SELECT :uri AS u",
                "",
            )
        };
        let wide = |meta: &str| {
            viz_page(
                &format!("title: Wide\nparams: [{{ name: uri }}, {{ name: id }}, {{ name: stream_id }}, {{ name: q, role: filter }}, {{ name: nope }}]\n{meta}"),
                "SELECT :uri, :id, :stream_id, :q, :nope",
                "",
            )
        };
        let fits = |meta: &str| {
            viz_page(
                &format!("title: Fits\nparams: [{{ name: uri }}, {{ name: id }}, {{ name: q, role: filter }}]\n{meta}"),
                "SELECT :uri, :id, :q",
                "",
            )
        };
        let viewed = viz_page(
            "title: Viewed\nparams: [{ name: uri }, { name: id }, { name: mode, role: view }]\nfor: x/pr\n",
            "SELECT :uri, :id, :mode",
            "",
        );
        let (_d, ext) = load_x(
            &[
                ("viewed", &viewed),
                ("pr", &pr("for: x/pr\ndefault: true\n")),
                ("pr-raw", &pr("for: x/pr\naccepts: { id: '^\\d+$' }\n")),
                ("both", &pr("for: [x/pr, oxplow/file]\n")),
                ("web", &pr("for: https\npinned: true\n")),
                ("fits", &fits("for: x/pr\n")),
            ],
            resources,
        );
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        let page = |slug: &str| page_of(&ext, slug).unwrap();
        assert_eq!(page("pr").renders, vec!["x/pr".to_string()]);
        assert!(page("pr").default);
        assert_eq!(
            page("both").renders,
            vec!["x/pr".to_string(), "oxplow/file".to_string()]
        );
        assert_eq!(
            page("pr-raw").accepts.get("id").map(String::as_str),
            Some("^\\d+$")
        );
        assert!(page("web").pinned);

        for (page, says) in [
            (pr("for: nope\n"), "isn't a resource"),
            (pr("for: x/missing\n"), "isn't one of this extension's"),
            (
                pr("for: oxplow/missing\n"),
                "isn't a resource oxplow-foundation declares",
            ),
            (
                pr("for: x/pr\naccepts: { nope: present }\n"),
                "`accepts: nope` isn't a param of `x/pr`",
            ),
            (
                pr("for: x/pr\naccepts: { id: '[0-9]+' }\n"),
                "an id pattern",
            ),
            (pr("for: oxplow/file\ndefault: true\n"), "is another's"),
            (pr("default: true\n"), "are for a renderer"),
            // It's run with its URI's params: one the resource hasn't, it
            // would never get (a filter is its view's, not the URI's).
            (
                wide("for: x/pr\n"),
                "takes `nope`, which isn't a param of `x/pr`",
            ),
            (
                fits("for: https\n"),
                "takes `id`, which isn't a param of `https`",
            ),
        ] {
            let (_d, ext) = load_x(&[("a", &page)], resources);
            let errs = shown_errors(&ext);
            assert!(errs.contains(says), "{page}: {errs}");
            assert!(page_of(&ext, "a").is_none(), "{page}");
        }
        let (_d, ext) = load_x(
            &[
                ("a", &pr("for: x/pr\ndefault: true\n")),
                ("b", &pr("for: x/pr\ndefault: true\n")),
            ],
            resources,
        );
        assert!(
            shown_errors(&ext).contains("another default renderer"),
            "{:?}",
            ext.errors
        );
        // Two defaults that each decide by content load: an image's
        // viewer and a text file's editor are both "the one that opens".
        let (_d, ext) = load_x(
            &[
                (
                    "a",
                    &pr("for: x/pr\ndefault: true\naccepts: { content: q }\n"),
                ),
                (
                    "b",
                    &pr("for: x/pr\ndefault: true\naccepts: { content: q }\n"),
                ),
                ("c", &pr("for: x/pr\ndefault: true\n")),
            ],
            resources,
        );
        assert!(page_of(&ext, "a").is_some() && page_of(&ext, "b").is_some());
        assert!(page_of(&ext, "c").is_none(), "c decides by nothing");
        assert!(
            shown_errors(&ext).contains("another default renderer, `a`"),
            "{:?}",
            ext.errors
        );
    }

    /// A page's view may be one of its extension's custom components: the
    /// component owns the page body (a custom page), fed the page's data.
    #[test]
    fn a_page_may_be_one_of_its_custom_components() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".oxplow/extensions/x/extension.yaml",
            "manifest: 2\nname: x\nintent:\n  purpose: p\ncustom_components:\n  - { id: board }\n",
        );
        write(
            dir.path(),
            ".oxplow/extensions/x/components/board/index.html",
            "<!doctype html>",
        );
        write(
            dir.path(),
            ".oxplow/extensions/x/pages/board.yaml",
            "title: Board\ncategory: Work\nview: { component: { id: board, props: { compact: true } } }\n",
        );
        let ext = project_extensions(dir.path()).remove(0);
        assert!(ext.errors.is_empty(), "{:?}", ext.errors);
        assert!(matches!(
            &page_of(&ext, "board").unwrap().view.kind,
            crate::pages::schema::NodeKind::Component { component, .. } if component == "board"
        ));
    }
    /// P8.C1: an extension loads from any revision — at `git:HEAD` of a
    /// clean worktree exactly as from disk, and at a snapshot as that
    /// snapshot holds it, whatever the disk says now.
    #[tokio::test]
    async fn an_extension_loads_at_any_revision() {
        use oxplow_domain::stores::StreamStore as _;
        use oxplow_domain::vcs::Revision;
        let f = crate::test_fixtures::services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        // Git sees an extension's source once it is shared.
        crate::extension::extension_deploy::share(&f.svc, "acme").unwrap();
        let manifest = |purpose: &str| {
            format!(
                "manifest: 2\nname: acme\ndescription: {purpose}\nintent:\n  purpose: {purpose}\n  origin: thread:thr1\n  examples: []\n"
            )
        };
        let dir = ws.join(".oxplow/extensions/acme");
        std::fs::create_dir_all(dir.join("pages")).unwrap();
        std::fs::write(dir.join("extension.yaml"), manifest("Committed.")).unwrap();
        std::fs::write(
            dir.join("pages/streams.yaml"),
            viz_page("title: Streams\n", "SELECT id FROM v_stream", ""),
        )
        .unwrap();
        crate::test_fixtures::commit_all(&ws, "acme");

        let at_head = extension_at(&f.svc.trees, &ws, &Revision::git("HEAD"), "acme")
            .await
            .unwrap()
            .expect("acme is at HEAD");
        assert_eq!(at_head, load_project_extension(&ws, "acme"));
        assert_eq!(at_head.page_files.len(), 1);
        assert!(
            extension_at(&f.svc.trees, &ws, &Revision::git("HEAD"), "nope")
                .await
                .unwrap()
                .is_none()
        );

        // A snapshot holding an edited manifest loads the edit, though the
        // disk holds the committed one.
        let stream = f.svc.stream_store.list().await.unwrap()[0].id;
        let snap = f.svc.snapshot_store.create_snapshot(stream).await.unwrap();
        let edited = manifest("Edited.");
        let hash = f.svc.blobs.write(edited.as_bytes()).unwrap();
        f.svc
            .snapshot_store
            .capture(oxplow_db::FileSnapshot {
                id: 0,
                stream_id: stream,
                path: ".oxplow/extensions/acme/extension.yaml".into(),
                blob_hash: Some(hash),
                size_bytes: edited.len() as i64,
                captured_at: oxplow_domain::Timestamp::now(),
                storage: oxplow_db::SnapshotStorage::Oxplow,
                snapshot_id: Some(snap),
                mtime_ms: None,
                content_hash: None,
            })
            .await
            .unwrap();
        let at_snapshot = extension_at(&f.svc.trees, &ws, &Revision::Snapshot(snap), "acme")
            .await
            .unwrap()
            .expect("acme is in the snapshot");
        assert_eq!(at_snapshot.description, "Edited.");
    }

    /// A review names the extensions that changed between its two
    /// revisions, each with what the change does; files outside
    /// `.oxplow/extensions/` change nothing here.
    #[tokio::test]
    async fn a_review_names_the_extensions_that_changed() {
        use oxplow_domain::stores::StreamStore as _;
        use oxplow_domain::vcs::Revision;
        let f = crate::test_fixtures::services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        // Git sees an extension's source once it is shared.
        crate::extension::extension_deploy::share(&f.svc, "acme").unwrap();
        let stream = f.svc.stream_store.list().await.unwrap()[0].id;
        let snapshot = |files: Vec<(&'static str, String)>| {
            let svc = f.svc.clone();
            async move {
                let id = svc.snapshot_store.create_snapshot(stream).await.unwrap();
                for (path, body) in files {
                    let hash = svc.blobs.write(body.as_bytes()).unwrap();
                    svc.snapshot_store
                        .capture(oxplow_db::FileSnapshot {
                            id: 0,
                            stream_id: stream,
                            path: path.into(),
                            blob_hash: Some(hash),
                            size_bytes: body.len() as i64,
                            captured_at: oxplow_domain::Timestamp::now(),
                            storage: oxplow_db::SnapshotStorage::Oxplow,
                            snapshot_id: Some(id),
                            mtime_ms: None,
                            content_hash: None,
                        })
                        .await
                        .unwrap();
                }
                id
            }
        };
        let manifest = "manifest: 2\nname: acme\nintent:\n  purpose: Count.\n  origin: thread:thr1\n  examples: []\n".to_string();
        let page = |n: u32| {
            viz_page(
                "title: Count\n",
                &format!("SELECT {n} AS n"),
                "viz: number\n",
            )
        };
        let start = snapshot(vec![
            (".oxplow/extensions/acme/extension.yaml", manifest.clone()),
            (".oxplow/extensions/acme/pages/count.yaml", page(1)),
            ("src/a.rs", "fn a() {}\n".into()),
        ])
        .await;
        let end = snapshot(vec![
            (".oxplow/extensions/acme/pages/count.yaml", page(2)),
            ("src/a.rs", "fn a() { 1 }\n".into()),
        ])
        .await;
        let changes = extension_changes_between(
            &f.svc,
            &ws,
            Some(&Revision::Snapshot(start)),
            &Revision::Snapshot(end),
        )
        .await
        .unwrap();
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0].name, "acme");
        assert_eq!(
            changes[0].change,
            crate::extension::extension_impact::Change::Changed
        );
        let report = changes[0].impact.as_ref().unwrap();
        assert!(
            report.lines.iter().any(|l| l == "Page acme/count: changed"),
            "{:?}",
            report.lines
        );
    }

    /// The earlier side of a review is only read — its pages
    /// rendered on its own datasets — never checked: its command examples
    /// don't run (here, a runaway one the later version removed).
    #[tokio::test(flavor = "multi_thread")]
    async fn the_earlier_side_of_a_review_is_not_checked() {
        use oxplow_domain::stores::StreamStore as _;
        use oxplow_domain::vcs::Revision;
        let f = crate::test_fixtures::services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        // Git sees an extension's source once it is shared.
        crate::extension::extension_deploy::share(&f.svc, "acme").unwrap();
        let stream = f.svc.stream_store.list().await.unwrap()[0].id;
        let snapshot = |files: Vec<(&'static str, String)>| {
            let svc = f.svc.clone();
            async move {
                let id = svc.snapshot_store.create_snapshot(stream).await.unwrap();
                for (path, body) in files {
                    let hash = svc.blobs.write(body.as_bytes()).unwrap();
                    svc.snapshot_store
                        .capture(oxplow_db::FileSnapshot {
                            id: 0,
                            stream_id: stream,
                            path: path.into(),
                            blob_hash: Some(hash),
                            size_bytes: body.len() as i64,
                            captured_at: oxplow_domain::Timestamp::now(),
                            storage: oxplow_db::SnapshotStorage::Oxplow,
                            snapshot_id: Some(id),
                            mtime_ms: None,
                            content_hash: None,
                        })
                        .await
                        .unwrap();
                }
                id
            }
        };
        let manifest = "manifest: 2\nname: acme\nintent:\n  purpose: Count.\n  origin: thread:thr1\n  examples: []\n";
        let command = "commands:\n  - name: spin\n    summary: Spin.\n    input_schema: { type: object }\n    entry: handlers/spin.star\n    examples:\n      - { name: once, input: {}, expect_commands: [] }\n";
        let start = snapshot(vec![
            (
                ".oxplow/extensions/acme/extension.yaml",
                format!("{manifest}{command}"),
            ),
            (
                ".oxplow/extensions/acme/handlers/spin.star",
                "def transform(x):\n    n = 0\n    for i in range(100000):\n        for j in range(100000):\n            n += j\n    return {\"commands\": []}\n".into(),
            ),
        ])
        .await;
        let end = snapshot(vec![(
            ".oxplow/extensions/acme/extension.yaml",
            manifest.to_string(),
        )])
        .await;
        let started = std::time::Instant::now();
        let changes = extension_changes_between(
            &f.svc,
            &ws,
            Some(&Revision::Snapshot(start)),
            &Revision::Snapshot(end),
        )
        .await
        .unwrap();
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert!(
            // The runaway handler would take minutes; only a busy machine
            // makes the rest slow.
            started.elapsed() < std::time::Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
    }

    /// A page action naming an action point nobody declares is a warning
    /// (its owner may be off); one a loaded extension declares is not.
    #[test]
    fn an_action_naming_an_undeclared_point_is_a_warning() {
        let load = |name: &str, manifest: &str, page: Option<&str>| {
            let mut files = vec![("extension.yaml".to_string(), manifest.to_string())];
            if let Some(page) = page {
                files.push(("pages/items.yaml".to_string(), page.to_string()));
            }
            Tree::new(files).load(name, &format!(".oxplow/extensions/{name}"))
        };
        let page = "title: Items\nloaders:\n  items: { sql: SELECT 1 AS n }\nview:\n  from: items\n  viz: table\n  actions:\n    - { id: go, label: Go, point: other/item.go, row: true, context: { n: '{{row.n}}' } }\n";
        let user = load(
            "acme",
            "manifest: 2\nname: acme\nintent: { purpose: p, origin: null, examples: [] }\n",
            Some(page),
        );
        let owner = load(
            "other",
            "manifest: 2\nname: other\nintent: { purpose: p, origin: null, examples: [] }\naction_points:\n  - { name: item.go, label: Go, context: { n: int } }\n",
            None,
        );
        let known = |exts: &[&Extension]| -> std::collections::BTreeSet<String> {
            exts.iter()
                .flat_map(|e| e.action_points.iter().map(|p| p.id.clone()))
                .collect()
        };
        let none = unknown_action_points(&user, &known(&[&user]));
        assert_eq!(none.len(), 1, "{none:?}");
        assert!(none[0].message.contains("other/item.go"), "{none:?}");
        assert!(unknown_action_points(&user, &known(&[&user, &owner])).is_empty());
    }
}
