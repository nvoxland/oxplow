//! The page file (`pages/<id>.yaml` in an extension): what a page is
//! (its metadata: title, params, what it renders, its actions and the
//! questions it answers), where its data comes from (`loaders:`, named
//! loaders), and how it shows it (`view:`, a tree of nodes bound to the
//! loaders by name). Parsed and checked here, one file at a time; what
//! needs the whole extension (an embed's page, a component) is checked
//! where the extension loads.
//!
//! The YAML stays declarative: a node only binds (`from:`, `{{param.x}}`,
//! an arg's source); filtering and logic are SQL or a read command.
//!
//! A viz node's config (its viz, role block, columns, actions, empty
//! text) is a [`VizConfig`] with no query of its own: what a viz shows is its
//! loader's rows. So the shape checks, the action parser, the text
//! renderers and the desktop's viz components are the ones viz nodes use.

use std::collections::BTreeMap;

use oxplow_db::SqlCell;
use serde::{Deserialize, Serialize};

use crate::extension::extensions::{shape_problem, Renders, TileSize};

use crate::pages::spec::{
    holds_one_row, parse_actions, typed, AlertFile, FormSpec, LauncherCategory, PageAction,
    PageAlert, PageColumn, PageParam, PageProvenance, ParamRole, ViewContext, Viz, VizChart,
    VizCode, VizConfig, VizCustom, VizDiff, VizEditor, VizGraph, VizGroup, VizHierarchy, VizHunks,
    VizMarkdown, VizMatrix, VizMedia, VizPager, VizSections, VizSpans, VizSteps, VizTerminal,
    VizTimeline, VizTree, VizWalkthrough,
};

/// What a page file is, by the folder it is in. The three kinds share one
/// base — params, loaders, the load checks, the dry run, fixtures and an
/// agent's `oxplow_run_page` — and differ in what else they may declare
/// and where they may be named.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    specta::Type,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum PageKind {
    /// `pages/`: a page with a tab and a URL, listed in the launcher when
    /// it has a `category`.
    Page,
    /// `parts/`: drawn only inside a host — an `embed` node, a slot mount,
    /// a panel, a row's `expand`. No tab, no launcher entry.
    Part,
    /// `queries/`: rows only, for a param's `options_from`, a form's
    /// `choices` and `{ page, loader }` loaders. No view.
    Query,
}

impl PageKind {
    pub const ALL: [PageKind; 3] = [PageKind::Page, PageKind::Part, PageKind::Query];

    /// The folder of an extension that holds this kind.
    pub fn folder(self) -> &'static str {
        match self {
            PageKind::Page => "pages",
            PageKind::Part => "parts",
            PageKind::Query => "queries",
        }
    }

    /// The kind a folder of an extension holds, if it is one of the three.
    pub fn of_folder(dir: &str) -> Option<PageKind> {
        PageKind::ALL.into_iter().find(|k| k.folder() == dir)
    }

    /// `a page`, `a part`, `a query`: how an error names one.
    pub fn article(self) -> &'static str {
        match self {
            PageKind::Page => "a page",
            PageKind::Part => "a part",
            PageKind::Query => "a query",
        }
    }

    /// What the kind is, after its article: for an error that says why a
    /// key doesn't belong.
    fn is_what(self) -> &'static str {
        match self {
            PageKind::Page => "a page, opened in a tab",
            PageKind::Part => "a part, drawn only inside a host page",
            PageKind::Query => "a query, rows that other pages read",
        }
    }
}

/// How wide a page's body is drawn: `reading` is a bounded column, `full`
/// every pixel (the page's `width:` says it; absent, the page's views do,
/// `Page::wide_by`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Width {
    /// A bounded, centered reading column.
    Reading,
    /// Every pixel.
    Full,
}

/// A loaded page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    /// `<namespace>/<slug>`: named by its extension's namespace, so it
    /// keeps its id when it moves to a sibling in that namespace.
    pub id: String,
    /// The extension that declares it.
    pub extension: String,
    pub slug: String,
    /// Which folder it came from, and so what it is.
    pub kind: PageKind,
    pub title: String,
    pub description: String,
    /// What its tab says, when not its title: `{{param.<name>}}` and
    /// `{{row.<column>}}` (its first loader's first row), with `|short`,
    /// `|basename`, `|url`.
    pub label: Option<String>,
    pub icon: Option<String>,
    /// Its launcher section; none: opened only from elsewhere.
    pub category: Option<LauncherCategory>,
    pub keywords: Option<String>,
    /// Its params, typed, each with its role (`resource` names what it
    /// shows, in its URI's `?`; `filter` and `selection` ride in the `#`).
    pub params: Vec<PageParam>,
    /// The resources it renders (`oxplow/commit`); empty: a route.
    #[serde(rename = "for")]
    pub renders: Vec<String>,
    /// Per URI param of the resource it renders: `present`, `absent` or an
    /// id pattern its value must match.
    pub accepts: BTreeMap<String, String>,
    /// `accepts: { content: <loader> }`: one of its own loaders, which
    /// must yield a row for the page to be offered for a URI
    /// (`pages/renderers.rs`).
    pub accepts_content: Option<String>,
    pub default: bool,
    pub pinned: bool,
    pub refresh: bool,
    /// The `width:` it declares, when it overrides what its views say.
    pub width: Option<Width>,
    /// The width it is drawn at: `width`, else full when a view is wide
    /// (`wide_by`), else reading. The one rule; the window draws it.
    pub layout: Width,
    pub needs: Vec<String>,
    /// Its whole-page actions (a row action goes on the viz node that
    /// shows the row).
    pub actions: Vec<PageAction>,
    pub alert: Option<PageAlert>,
    /// The MCP tool it is also offered as, namespaced.
    pub tool: Option<String>,
    pub answers: Vec<PageAnswer>,
    pub badge: Option<Badge>,
    pub loaders: Vec<LoaderDecl>,
    pub view: Node,
    /// A second tree drawn in the page's rail.
    pub rail: Option<Node>,
    /// Related pages, drawn as "See also" in the page's Details rail.
    pub see_also: Vec<SeeAlsoDecl>,
    pub origin: PageProvenance,
}

impl Page {
    /// The namespace it is named in: its id's first segment.
    pub fn namespace(&self) -> &str {
        self.id
            .split_once('/')
            .map_or(self.id.as_str(), |(ns, _)| ns)
    }

    pub fn nodes(&self) -> Vec<&Node> {
        let mut out = Vec::new();
        self.view.walk(&mut out);
        if let Some(rail) = &self.rail {
            rail.walk(&mut out);
        }
        out
    }

    /// What in its view wants the full width: `grid`, a page that is one
    /// component, or the name of the first wide viz (`Viz::wide`: a matrix,
    /// a graph, a walkthrough, spans, a treemap, a flame graph, a code or
    /// board viz, the vizzes that fill the page, and a custom viz whose
    /// component sizes `fill`). None: its views read as a column. Its rail
    /// is not counted; a wide view inside an embed is (`PageRun::wide_by`,
    /// where the embedded page is known).
    pub fn wide_by(&self) -> Option<String> {
        let mut nodes = Vec::new();
        self.view.walk(&mut nodes);
        nodes.into_iter().find_map(|n| match &n.kind {
            NodeKind::Grid { .. } => Some("grid".to_string()),
            NodeKind::Component { .. } if n.id == self.view.id => Some("component".to_string()),
            NodeKind::Viz { config, .. } if config.viz.wide() || config.fills => {
                Some(format!("{:?}", config.viz).to_lowercase())
            }
            _ => None,
        })
    }

    /// The width it is drawn at: `width:` when it says, else full when a
    /// view is wide (`wide_by`, or `embedded`: one inside an embed), else
    /// reading. The one rule; the window draws `layout`.
    pub fn layout_for(&self, embedded: bool) -> Width {
        self.width
            .unwrap_or(if embedded || self.wide_by().is_some() {
                Width::Full
            } else {
                Width::Reading
            })
    }

    pub fn loader(&self, name: &str) -> Option<&LoaderDecl> {
        self.loaders.iter().find(|l| l.name == name)
    }

    /// Loader `name` and every loader it reads, directly or not, in the
    /// order they are declared (and run): all that answering `name` takes.
    /// Empty when there is no such loader.
    /// An inline or temp page: it reads as its viewer, under no
    /// extension's grant, and only shows.
    pub fn reads_as_viewer(&self) -> bool {
        self.extension == INLINE_ID || self.extension == TEMP_EXTENSION
    }

    /// Who reads what this page reads from another page: its extension,
    /// or `None` for a page that reads as the viewer.
    pub fn reader(&self) -> Option<&str> {
        (!self.reads_as_viewer()).then_some(self.extension.as_str())
    }

    /// Why loader `loader` of `owner`'s page `page` can't be read by another
    /// extension: its rows came from repo files under `owner`'s grant.
    pub fn file_rows_refusal(page: &str, loader: &str, owner: &str) -> String {
        format!(
            "`{page}#{loader}` reads repo files under extension `{owner}`'s `files.read`; \
             another extension can't read its rows: embed the page instead"
        )
    }

    pub fn loader_chain(&self, name: &str) -> Vec<String> {
        let mut wanted = vec![name.to_string()];
        let mut at = 0;
        while let Some(current) = wanted.get(at).cloned() {
            at += 1;
            if let Some(decl) = self.loader(&current) {
                for read in &decl.reads_loaders {
                    if !wanted.contains(read) {
                        wanted.push(read.clone());
                    }
                }
            }
        }
        self.loaders
            .iter()
            .filter(|l| wanted.contains(&l.name))
            .map(|l| l.name.clone())
            .collect()
    }

    /// Whether it is a resource page (`for:`): a display mode of the
    /// resources it names, handed their `content`; else it is standalone.
    pub fn is_resource_page(&self) -> bool {
        !self.renders.is_empty()
    }

    /// The loader whose first row is "the page's row" (`{{row.x}}`, a
    /// whole-page action's `when:`, the badge count, the alert): the first
    /// one its author declared, else the system's `content`.
    pub fn first_loader(&self) -> Option<&LoaderDecl> {
        self.loaders
            .iter()
            .find(|l| !matches!(l.loader, Loader::Content { .. }))
            .or_else(|| self.loaders.first())
    }

    /// The loader a reference to the page with no `#<loader>` means: a
    /// query's last one (the rows it exists for, built from the ones
    /// before), else the page's first.
    pub fn default_loader(&self) -> Option<&LoaderDecl> {
        match self.kind {
            PageKind::Query => self.loaders.last(),
            _ => self.first_loader(),
        }
    }

    /// Its file inside its extension: `<folder>/<slug>.yaml`.
    pub fn file(&self) -> String {
        format!("{}/{}.yaml", self.kind.folder(), self.slug)
    }
}

/// A question a page answers, with the params that answer it: what an
/// agent finds the page by, what the person is offered (on the pages of
/// `about`'s resource), and a test of the page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PageAnswer {
    /// The question, as a person asks it.
    pub question: String,
    /// The resource type whose pages offer it (`oxplow/file`).
    #[serde(default)]
    pub about: Option<String>,
    /// The page's params that answer it.
    #[serde(default)]
    #[specta(type = BTreeMap<String, oxplow_domain::Json>)]
    pub params: BTreeMap<String, serde_json::Value>,
    /// The shipped skill whose text must name what the page reads (oxplow's
    /// own extensions).
    #[serde(default)]
    pub skill: Option<String>,
}

/// One `see_also:` entry: a link to a page, or one link per row of a
/// loader.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SeeAlsoDecl {
    /// A link to a page, labeled with its title; `params` bind as an
    /// embed's do (a param, an earlier loader's column, a literal).
    Page {
        page: String,
        params: BTreeMap<String, ArgSource>,
    },
    /// One link per row of a loader: its `title` and `uri` columns, and
    /// `description` (when present) as the hover.
    Rows { from: String },
}

/// A `see_also:` entry as the page file holds it.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SeeAlsoFile {
    /// A page to link to.
    #[serde(default)]
    page: Option<String>,
    /// With `page`: its params.
    #[serde(default)]
    params: BTreeMap<String, ArgSource>,
    /// Instead of `page`: a loader with a link per row (`title`, `uri`,
    /// `description`?).
    #[serde(default)]
    from: Option<String>,
}

impl SeeAlsoFile {
    fn into_decl(self) -> Result<SeeAlsoDecl, String> {
        match (self.page, self.from) {
            (Some(page), None) => Ok(SeeAlsoDecl::Page {
                page,
                params: self.params,
            }),
            (None, Some(from)) if self.params.is_empty() => Ok(SeeAlsoDecl::Rows { from }),
            (None, Some(_)) => Err("see_also: `params` go with `page:`, not `from:`".into()),
            _ => Err(
                "see_also: an entry is `{ page: <page id>, params? }` or `{ from: <loader> }`"
                    .into(),
            ),
        }
    }
}

/// What a page's badge counts: a loader's first row's `column` (else
/// its first), a number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Badge {
    /// The loader it counts.
    pub loader: String,
    /// A column of its first row that is the count; left out, its first. It
    /// must be a number.
    #[serde(default)]
    pub column: Option<String>,
}

/// A value flowing into a command's arg or another page's param:
/// declarative, never an expression.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ArgSource {
    /// One of the page's params.
    Param { param: String },
    /// An earlier loader's column, from its first row (`<loader>.<col>`).
    Column { from: String },
    /// A literal value.
    Literal(#[specta(type = oxplow_domain::Json)] serde_json::Value),
}

/// A viz node's `lead`: its column, or its column and how it reads.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum LeadDecl {
    Column(String),
    With {
        column: String,
        #[serde(default)]
        format: Option<crate::pages::spec::TextFormat>,
    },
}

impl LeadDecl {
    fn column(self) -> String {
        match self {
            LeadDecl::Column(c) | LeadDecl::With { column: c, .. } => c,
        }
    }

    fn format(&self) -> Option<crate::pages::spec::TextFormat> {
        match self {
            LeadDecl::Column(_) => None,
            LeadDecl::With { format, .. } => *format,
        }
    }
}

/// When a loader that reads outside the published datasets runs again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type, schemars::JsonSchema)]
#[serde(untagged)]
pub enum LoaderRefresh {
    /// `manual`: only when the person refreshes the page.
    Keyword(RefreshKeyword),
    /// `{ every: 30s }`.
    Every { every: String },
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum RefreshKeyword {
    Manual,
}

/// One of a page's named sources of rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LoaderDecl {
    pub name: String,
    pub loader: Loader,
    /// Column metadata its nodes default to, and the row columns it
    /// declares (what an embed or a slot mount may take by name).
    pub columns: Vec<PageColumn>,
    /// The datasets a `command` loader reads, so it runs again when they
    /// change (a `sql` loader's are what its query read).
    pub reads: Vec<String>,
    pub refresh: Option<LoaderRefresh>,
    pub empty: Option<String>,
    /// A column of URIs whose rows are kept only while what they name still
    /// exists (`live: uri`): a deleted file, a removed page or a gone record
    /// is left out. The pages that list places a person went to say it.
    pub live: Option<String>,
    /// A column of anchors (a symbol URI, or a file URI with `#lines=`,
    /// either pinned with `rev=`) that core resolves in the reader's stream
    /// (`anchors: anchor`): each row gains `anchor_path`, `anchor_from`,
    /// `anchor_to` and `anchor_state` (`current`, `changed`, `missing`,
    /// `unpinned`, `pin_gone`). A walkthrough's steps say it.
    pub anchors: Option<String>,
    /// The earlier loaders it reads: as tables (`sql`) or through an
    /// arg's `from` (`command`, `page`).
    pub reads_loaders: Vec<String>,
    /// The page params it binds.
    pub reads_params: Vec<String>,
    /// It reads repo files: a `grep` loader, a `parse` loader with `file`, or one that reads a loader of
    /// this page that does. Another extension can't read it
    /// (`extensions-pages.md` "grep").
    pub reads_files: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Loader {
    /// A read-only query over the published datasets, binding `:param`s
    /// (the page's, and `params`: named values from earlier loaders or
    /// literals); an earlier loader reads as a table of its name.
    Sql {
        sql: String,
        params: BTreeMap<String, ArgSource>,
    },
    /// A read-only command (`View` / `Read` access), run as the viewer.
    Command {
        command: String,
        args: BTreeMap<String, ArgSource>,
        /// The field of its result whose list is the rows; none: the
        /// result itself (a list of objects, an object, a table).
        items: Option<String>,
    },
    /// Another page's loader, run with `params`.
    Page {
        page: String,
        loader: String,
        params: BTreeMap<String, ArgSource>,
    },
    /// Rows written inline.
    Rows {
        columns: Vec<String>,
        rows: Vec<Vec<SqlCell>>,
    },
    /// One text read as rows (`pages/parse.rs`): a CSV or TSV as a table
    /// whose header names the columns, a JSON or YAML document as a tree
    /// (a row per value: `id`, `parent`, `name`, `kind`, `value`,
    /// `count`). The text comes from where an arg does: a param, an
    /// earlier loader's first row (a file's `content.text`), a literal.
    Parse {
        format: ParseFormat,
        text: ParseText,
    },
    /// The lines of the files `files` keeps (a glob from the project root)
    /// that `pattern` matches, in the stream's latest snapshot
    /// (`pages/grep.rs`): rows of [`super::grep::GREP_COLUMNS`] and one
    /// column per named capture, at most `max`. An extension page reads only
    /// under its extension's `files.read`.
    Grep {
        files: String,
        pattern: String,
        max: u32,
        /// The pattern sees the whole file, and a match may span lines.
        multiline: bool,
        /// The pattern's named groups, in order: its columns after `text`.
        captures: Vec<String>,
    },
    /// What the system knows of the resource a `for:` page shows: the
    /// record its `uri` param names (`pages/content.rs`). Never declared by
    /// an author: it is the first loader of every resource page, named
    /// [`CONTENT`], configured by the page's `content:` key.
    Content {
        /// Read a file's text too (columns `text`, `truncated`).
        text: bool,
        /// The most bytes of a file's text read.
        max_bytes: u32,
    },
}

impl Loader {
    /// It reads repo files itself: a `grep`, or a `parse` of a `file`.
    pub fn reads_repo_files(&self) -> bool {
        matches!(
            self,
            Loader::Grep { .. }
                | Loader::Parse {
                    text: ParseText::File { .. },
                    ..
                }
        )
    }
}

/// Where a `parse` loader's text comes from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ParseText {
    /// Where an arg comes from: a param, an earlier loader's first row, a literal.
    Arg { arg: ArgSource },
    /// A file of the stream's latest snapshot (a path from the project
    /// root), read as a `grep` reads: under the extension's `files.read`,
    /// and another extension can't read its rows.
    File { path: String },
}

/// What a `parse` loader reads its text as.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum ParseFormat {
    /// Comma-separated values, the first record the header.
    Csv,
    /// Tab-separated values, the first record the header.
    Tsv,
    /// A JSON document, as a tree.
    Json,
    /// A YAML document (JSON is one too), as a tree.
    Yaml,
}

impl ParseFormat {
    /// The formats, as `parse:` spells them.
    pub const NAMES: &'static str = "csv, tsv, json or yaml";

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "csv" => Self::Csv,
            "tsv" => Self::Tsv,
            "json" => Self::Json,
            "yaml" => Self::Yaml,
            _ => return None,
        })
    }
}

/// The name of a resource page's first loader, which the system declares.
pub const CONTENT: &str = "content";

/// The bytes of a file's text a resource page's `content` loader reads
/// when its page doesn't say.
pub const DEFAULT_CONTENT_BYTES: u32 = 64 * 1024;

/// The most a page's `content: { max_bytes }` may ask for.
pub const MAX_CONTENT_BYTES: u32 = 4 * 1024 * 1024;

/// A node of a page's view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    /// Unique in its page; `#node=<id>` points at it.
    pub id: String,
    pub title: Option<String>,
    /// What the section holds, in a sentence: the ⓘ after its heading
    /// says it on hover, and an agent reads it under the heading.
    pub description: Option<String>,
    /// Its heading isn't drawn (it stays in the page for Contents, screen
    /// readers and agents).
    pub hide_title: bool,
    /// It stands apart, in a panel over the rest: the state of what the page
    /// is about, and what to do about it.
    pub callout: bool,
    /// The column of its row that names it (a callout that is a worktree's
    /// or a repository's); `title` stands when there is no row.
    pub title_from: Option<String>,
    /// The icon beside a callout's title.
    pub icon: Option<String>,
    /// Its heading folds it; the person's choice is the tab's.
    pub collapsible: bool,
    /// It starts folded (and folds at its heading): what most never need,
    /// such as settings for an unusual setup.
    pub collapsed: bool,
    /// The page an arrow beside its heading opens (`<extension>/<slug>`; a
    /// bare slug is this extension's).
    pub link: Option<String>,
    /// A contract another extension's active provider may take its place
    /// under (`task.board`).
    pub replaceable: Option<String>,
    /// A grid child's size.
    pub size: Option<TileSize>,
    /// It shows only while its params say (`when:`); none shows always. A
    /// hidden node is not in the run, and its loaders don't run.
    pub when: Option<NodeWhen>,
    #[serde(flatten)]
    pub kind: NodeKind,
}

/// When a node shows, by the page's params (`when:`). A param is empty
/// when it has no value, null, or text that is blank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum NodeWhen {
    /// While every one is empty: `when: { empty: [q, author] }`.
    Empty(Vec<String>),
    /// While one of them is set: `when: { not_empty: [q, author] }`, the
    /// opposite of `empty`.
    NotEmpty(Vec<String>),
}

impl NodeWhen {
    /// Whether the node shows with `params`.
    pub fn holds(&self, params: &BTreeMap<String, SqlCell>) -> bool {
        let empty = |name: &String| match params.get(name) {
            None | Some(SqlCell::Null(_)) => true,
            Some(SqlCell::Text(t)) => t.trim().is_empty(),
            Some(_) => false,
        };
        match self {
            NodeWhen::Empty(names) => names.iter().all(empty),
            NodeWhen::NotEmpty(names) => !names.iter().all(empty),
        }
    }

    fn names(&self) -> &[String] {
        match self {
            NodeWhen::Empty(names) | NodeWhen::NotEmpty(names) => names,
        }
    }
}

/// A node's `when:`, read: one of its two keys over a list of the page's
/// params.
fn parse_when(value: serde_yaml::Value, params: &[PageParam]) -> Result<NodeWhen, String> {
    const SHAPE: &str = "`when` is `{ empty: [params] }` or `{ not_empty: [params] }`";
    let map = value.as_mapping().filter(|m| m.len() == 1).ok_or(SHAPE)?;
    let (key, list) = map.iter().next().ok_or(SHAPE)?;
    let names: Vec<String> = serde_yaml::from_value(list.clone()).map_err(|_| SHAPE.to_string())?;
    let when = match key.as_str() {
        Some("empty") => NodeWhen::Empty(names),
        Some("not_empty") => NodeWhen::NotEmpty(names),
        _ => return Err(SHAPE.to_string()),
    };
    if when.names().is_empty() {
        return Err("`when` names at least one param".to_string());
    }
    if let Some(gone) = when
        .names()
        .iter()
        .find(|n| !params.iter().any(|p| &p.name == *n))
    {
        return Err(format!("`when`: `{gone}` isn't a param of this page"));
    }
    Ok(when)
}

impl Node {
    fn walk<'a>(&'a self, out: &mut Vec<&'a Node>) {
        out.push(self);
        for child in self.children() {
            child.walk(out);
        }
    }

    /// Every viz node's provenance below it, `self` included.
    pub fn for_each_origin(&mut self, f: &mut impl FnMut(&mut PageProvenance)) {
        match &mut self.kind {
            NodeKind::Viz { config: cfg, .. } => f(&mut cfg.origin),
            NodeKind::Stack { children }
            | NodeKind::Grid { children }
            | NodeKind::Switch { children, .. } => {
                for c in children {
                    c.for_each_origin(f);
                }
            }
            _ => {}
        }
    }

    /// Every node below it, `self` included, to change.
    pub fn for_each_mut(&mut self, f: &mut impl FnMut(&mut Node)) {
        f(self);
        if let NodeKind::Stack { children }
        | NodeKind::Grid { children }
        | NodeKind::Switch { children, .. } = &mut self.kind
        {
            for c in children {
                c.for_each_mut(f);
            }
        }
    }

    pub fn children(&self) -> &[Node] {
        match &self.kind {
            NodeKind::Stack { children }
            | NodeKind::Grid { children }
            | NodeKind::Switch { children, .. } => children,
            _ => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum NodeKind {
    /// Its children one after another (sections).
    Stack { children: Vec<Node> },
    /// Its children as tiles, each at its `size`.
    Grid { children: Vec<Node> },
    /// The one child whose id is `param`'s value.
    Switch { param: String, children: Vec<Node> },
    /// A loader's rows through a viz. `from` is none only for a viz that
    /// reads no rows (a form, approvals).
    Viz {
        from: Option<String>,
        config: Box<VizConfig>,
    },
    /// Another page, inline: its params by name from this page's params
    /// and its loaders' first rows, `params` naming any explicitly.
    Embed {
        page: String,
        params: BTreeMap<String, ArgSource>,
    },
    /// Where other extensions' pages are mounted (`<page>.<name>`).
    Slot { name: String },
    /// Static markdown.
    Markdown { text: String },
    /// One of the extension's custom components, given the page's data.
    Component {
        component: String,
        #[specta(type = Option<oxplow_domain::Json>)]
        props: Option<serde_json::Value>,
        /// How it sizes, as its declaration's `size:` says: the run fills
        /// it in. (`size` is a grid tile's.)
        #[serde(default)]
        sizing: crate::pages::spec::ComponentSize,
    },
    /// A named action point (`action_point: <id>`, `context:`): the
    /// commands that joined it, drawn by the shell as nothing, a button or
    /// a menu. `context` is bound as an embed's params are.
    ActionPoint {
        point: String,
        context: BTreeMap<String, ArgSource>,
    },
}

/// A page file as written on disk. Its fields' docs, and those of every
/// type it holds, are what an author reads: the `oxplow-extension` skill's
/// `references/page-keys.md` is made from them (`page_keys_tests.rs`).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PageFile {
    /// Its name.
    title: String,
    /// What it is for, in a sentence.
    #[serde(default)]
    description: String,
    /// What its tab says, when not its title: `{{param.<name>}}` and
    /// `{{row.<column>}}` (its first loader's first row), with `|short`,
    /// `|basename` or `|url`.
    #[serde(default)]
    label: Option<String>,
    /// Its icon, by lucide name.
    #[serde(default)]
    icon: Option<String>,
    /// The launcher section that lists it; none: opened only from
    /// elsewhere.
    #[serde(default)]
    category: Option<LauncherCategory>,
    /// More words that find it in search.
    #[serde(default)]
    keywords: Option<String>,
    /// What it takes: filters, and the values its URI holds.
    #[serde(default)]
    params: Vec<PageParam>,
    /// The resource types it draws, which makes it a resource page: it gets
    /// the URI as `uri`, and what the system knows of it as the loader
    /// `content`.
    #[serde(default, rename = "for")]
    renders: Option<Renders>,
    /// Which of those resources it takes: per URI param `present`, `absent`
    /// or an id pattern its value matches; and `content: <loader>`, a loader
    /// that must give a row.
    #[serde(default)]
    accepts: BTreeMap<String, String>,
    /// It is the page those resources open with: only for a resource type
    /// this extension declares.
    #[serde(default)]
    default: bool,
    /// Its tabs are pinned: they lead the strip.
    #[serde(default)]
    pinned: bool,
    /// Its ☰ has Refresh, for a page that reads outside oxplow.
    #[serde(default)]
    refresh: bool,
    /// `full` or `reading`: overrides the width its views give it.
    #[serde(default)]
    width: Option<Width>,
    /// The capabilities it can't run without: it says which is missing
    /// instead of failing.
    #[serde(default)]
    needs: Vec<String>,
    /// Commands on the whole page: its ☰ menu, or buttons.
    #[serde(default)]
    #[schemars(with = "Vec<super::spec::ActionFile>")]
    actions: Vec<serde_yaml::Value>,
    /// When its rows say something needs attention.
    #[serde(default)]
    alert: Option<AlertFile>,
    /// The name of an agent tool that runs it.
    #[serde(default)]
    tool: Option<String>,
    /// The questions it answers, which is how an agent finds it.
    #[serde(default)]
    answers: Vec<PageAnswer>,
    /// The count beside its name in the launcher.
    #[serde(default)]
    badge: Option<Badge>,
    /// How the `content` loader of a resource page reads.
    #[serde(default)]
    content: Option<ContentFile>,
    /// Where its rows come from, by name, in order: a later one may read an
    /// earlier one.
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, LoaderFile>")]
    loaders: Option<serde_yaml::Mapping>,
    /// What it shows: a node. A query has none.
    #[serde(default)]
    #[schemars(with = "Option<NodeKeys>")]
    view: Option<serde_yaml::Value>,
    /// A node drawn in the Details rail.
    #[serde(default)]
    #[schemars(with = "Option<NodeKeys>")]
    rail: Option<serde_yaml::Value>,
    /// Related pages: "See also" in the Details rail.
    #[serde(default)]
    see_also: Vec<SeeAlsoFile>,
}

/// The keys every node takes, beside the one that says what it is
/// ([`NODE_KINDS`]) and that one's own.
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NodeKeys {
    /// Its name in the page: unique, and what a link to the section names.
    /// Left out, it is what the node draws: its loader, page, component or
    /// slot, else its kind (the second `grid` is `grid-2`).
    #[serde(default)]
    id: Option<String>,
    /// Its heading.
    #[serde(default)]
    title: Option<String>,
    /// What the section holds, in a sentence: the ⓘ beside its heading.
    #[serde(default)]
    description: Option<String>,
    /// Draw no heading; the title still names it for Contents and agents.
    #[serde(default)]
    hide_title: bool,
    /// Draw it as a panel that stands apart: the state of what the page is
    /// about, and what to do about it.
    #[serde(default)]
    callout: bool,
    /// The column of its first row that is its heading.
    #[serde(default)]
    title_from: Option<String>,
    /// The icon beside a callout's heading, by lucide name.
    #[serde(default)]
    icon: Option<String>,
    /// Its heading folds it.
    #[serde(default)]
    collapsible: bool,
    /// It starts folded (and is collapsible).
    #[serde(default)]
    collapsed: bool,
    /// The page the arrow beside its heading opens (`<extension>/<slug>`; a
    /// bare slug is this extension's).
    #[serde(default)]
    link: Option<String>,
    /// A contract under which another extension may draw in its place.
    #[serde(default)]
    replaceable: Option<String>,
    /// Its size in a grid.
    #[serde(default)]
    size: Option<TileSize>,
    /// It shows only while the page's params say: `{ empty: [params] }`
    /// (every one is empty) or `{ not_empty: [params] }` (one is set).
    #[serde(default)]
    #[schemars(with = "Option<BTreeMap<String, Vec<String>>>")]
    when: Option<serde_yaml::Value>,
}

/// A resource page's `content:` key.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ContentFile {
    /// Read a file's text too.
    #[serde(default)]
    text: bool,
    /// The most bytes of the text read.
    #[serde(default)]
    max_bytes: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LoaderFile {
    /// A read-only query over the published datasets: the page's params as
    /// `:name`, an earlier loader as a table of its name.
    #[serde(default)]
    sql: Option<String>,
    /// A read-only command whose result is the rows.
    #[serde(default)]
    command: Option<String>,
    /// With `command`: its input.
    #[serde(default)]
    args: BTreeMap<String, ArgSource>,
    /// With `command`: the field of its result whose list is the rows; none:
    /// the result itself.
    #[serde(default)]
    items: Option<String>,
    /// Another page, whose loader `loader` gives the rows.
    #[serde(default)]
    page: Option<String>,
    /// With `page`: which of its loaders.
    #[serde(default)]
    loader: Option<String>,
    /// With `page`, that page's params; with `sql`, more values to bind.
    #[serde(default)]
    params: BTreeMap<String, ArgSource>,
    /// The rows, written here.
    #[serde(default)]
    #[schemars(with = "Option<Vec<BTreeMap<String, serde_json::Value>>>")]
    rows: Option<Vec<serde_yaml::Mapping>>,
    /// Read one text as rows: `csv`, `tsv`, `json` or `yaml`.
    #[serde(default)]
    parse: Option<String>,
    /// With `parse`: where the text comes from.
    #[serde(default)]
    text: Option<ArgSource>,
    /// With `parse`: a file of the project to read, in place of `text`.
    #[serde(default)]
    file: Option<String>,
    /// The lines of the project's files that match a pattern.
    #[serde(default)]
    grep: Option<GrepFile>,
    /// How its columns are shown, for every node that reads it.
    #[serde(default)]
    columns: Vec<PageColumn>,
    /// With `command`: the datasets it reads, so it runs again when they
    /// change.
    #[serde(default)]
    reads: Vec<String>,
    /// When a loader that reads outside the datasets runs again: `manual`, or
    /// every so often (`30s`).
    #[serde(default)]
    refresh: Option<LoaderRefresh>,
    /// What a node says when it has no rows.
    #[serde(default)]
    empty: Option<String>,
    /// A column of URIs: a row whose URI names something that is gone is left
    /// out.
    #[serde(default)]
    live: Option<String>,
    /// A column of anchors (a symbol or a file's lines) resolved in the
    /// reader's stream: each row gains `anchor_path`, `anchor_from`,
    /// `anchor_to` and `anchor_state`.
    #[serde(default)]
    anchors: Option<String>,
}

/// A `grep` loader's keys.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct GrepFile {
    /// The files it searches: a glob from the project root.
    files: String,
    /// A regular expression; each named group is a column.
    #[serde(rename = "match")]
    pattern: String,
    /// The most rows it returns.
    #[serde(default)]
    max: Option<u32>,
    /// The pattern sees the whole file, so a match may span lines.
    #[serde(default)]
    multiline: bool,
}

/// The most rows a `grep` loader returns, and its default.
pub const GREP_MAX: u32 = oxplow_script::grep::MAX_HITS as u32;

/// Why `path` can't be a `parse` loader's `file`: one file inside the project.
fn parse_file_problem(path: &str) -> Option<String> {
    if path.trim().is_empty() {
        return Some("is empty".into());
    }
    if path.starts_with('/') || path.contains('\\') {
        return Some(format!(
            "`{path}` must be relative to the project root, with `/`"
        ));
    }
    if path.split('/').any(|part| part == "..") {
        return Some(format!("`{path}` can't go above the project root (`..`)"));
    }
    if path.contains(['*', '?', '[', '{']) {
        return Some(format!(
            "`{path}` is one file, not a glob (`grep` takes globs)"
        ));
    }
    None
}

/// Why `glob` can't be a `grep` loader's `files`: it must be a relative
/// glob inside the project.
fn grep_glob_problem(glob: &str) -> Option<String> {
    if glob.trim().is_empty() {
        return Some("is empty".into());
    }
    if glob.starts_with('/') || glob.contains('\\') {
        return Some(format!(
            "`{glob}` must be relative to the project root, with `/`"
        ));
    }
    if glob.split('/').any(|part| part == "..") {
        return Some(format!("`{glob}` can't go above the project root (`..`)"));
    }
    grep_matcher(glob).err()
}

/// The literal text every path `glob` keeps starts with: what comes before
/// its first wildcard, class, alternation or escape (`src/**/api/*.clj` →
/// `src/`, `a.rs` → `a.rs`, `**/x` → ``). A tree read narrowed to it holds
/// every path the glob can keep.
pub(crate) fn glob_prefix(glob: &str) -> &str {
    let end = glob.find(['*', '?', '[', '{', '\\']).unwrap_or(glob.len());
    &glob[..end]
}

/// What a `grep` loader's `files` keeps: `*` stays in a folder, `**`
/// crosses them.
pub(crate) fn grep_matcher(glob: &str) -> Result<globset::GlobMatcher, String> {
    oxplow_db::path_glob(glob)
}

/// A viz node's own keys, beside `id`, `title`, `replaceable`, `size`
/// and `from`.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct VizFile {
    /// How the rows are drawn (`references/view-nodes.md`).
    viz: Viz,
    /// How each column of the rows is shown; left out, every column as it is.
    #[serde(default)]
    columns: Vec<PageColumn>,
    /// What it says when there are no rows.
    #[serde(default)]
    empty: Option<String>,
    /// A table leaves out its header row.
    #[serde(default)]
    hide_header: bool,
    /// The rows start folded under a count; a click opens them.
    #[serde(default)]
    fold: bool,
    /// A column whose first row's text is a paragraph under the heading:
    /// `lead: <column>`, or `lead: { column, format: markdown | text }`.
    #[serde(default)]
    lead: Option<LeadDecl>,
    /// For `bar` and `line`: the columns it draws.
    #[serde(default)]
    chart: Option<VizChart>,
    /// For `tree`: the columns that nest the rows.
    #[serde(default)]
    tree: Option<VizTree>,
    /// For `timeline`: when each row happened and what it says.
    #[serde(default)]
    timeline: Option<VizTimeline>,
    /// For `spans`: the columns that place each row in time.
    #[serde(default)]
    spans: Option<VizSpans>,
    /// For `treemap` and `flame`: how the rows nest and what sizes them.
    #[serde(default)]
    hierarchy: Option<VizHierarchy>,
    /// For `walkthrough`: what each step says.
    #[serde(default)]
    walkthrough: Option<VizWalkthrough>,
    /// For `pager`: the param it sets and the total it counts to.
    #[serde(default)]
    pager: Option<VizPager>,
    /// For `graph`: the columns that make each row an edge.
    #[serde(default)]
    graph: Option<VizGraph>,
    /// For `matrix`: the columns that place and colour each cell.
    #[serde(default)]
    matrix: Option<VizMatrix>,
    /// For `steps`: each step's text and status.
    #[serde(default)]
    steps: Option<VizSteps>,
    /// For `sections`: the columns of each row's subsection.
    #[serde(default)]
    sections: Option<VizSections>,
    /// For `hunks`: the file and the two revisions each row compares.
    #[serde(default)]
    hunks: Option<VizHunks>,
    /// For `code`: the file each row shows.
    #[serde(default)]
    code: Option<VizCode>,
    /// For `media`: the image or PDF each row shows.
    #[serde(default)]
    media: Option<VizMedia>,
    /// For `diff`: the first row's file and its two revisions.
    #[serde(default)]
    diff: Option<VizDiff>,
    /// For `editor`: the working tree's file the first row names.
    #[serde(default)]
    editor: Option<VizEditor>,
    /// For `terminal`: the columns of each row's terminal.
    #[serde(default)]
    terminal: Option<VizTerminal>,
    /// For `markdown`: the column that is the text.
    #[serde(default)]
    markdown: Option<VizMarkdown>,
    /// For `settings`: where its changes are saved.
    #[serde(default)]
    settings: Option<crate::pages::spec::VizSettings>,
    /// For `form`: the command it submits and the values it starts from.
    #[serde(default)]
    form: Option<FormSpec>,
    /// For `custom`: the component and its props.
    #[serde(default)]
    custom: Option<VizCustom>,
    /// For `list` and `table`: the rows under a heading per value.
    #[serde(default)]
    group: Option<VizGroup>,
    /// For `list`, `table` and `tree`: a column whose truthy value highlights
    /// the row.
    #[serde(default)]
    emphasis: Option<String>,
    /// For `list`, `table` and `tree`: a column whose truthy value marks the
    /// row and brings it into view.
    #[serde(default)]
    reveal: Option<String>,
    /// For `table`: each row on one line, a long cell cut with "…".
    #[serde(default)]
    single_line: bool,
    /// For `table`: its rows are data a chart can draw, so the page offers
    /// Show as.
    #[serde(default)]
    chartable: bool,
    /// For `list` and `table`: a column whose integer value indents the row.
    #[serde(default)]
    depth: Option<String>,
    /// For `list` and `table`: a column whose value is a tone (`danger`,
    /// `warning`, …) drawn as a bar down the row's left edge.
    #[serde(default)]
    edge: Option<String>,
    /// Commands it offers: on a row (`row: true`), or as buttons.
    #[serde(default)]
    #[schemars(with = "Vec<super::spec::ActionFile>")]
    actions: Vec<serde_yaml::Value>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct EmbedFile {
    /// The page drawn here (`<extension>/<slug>`; a bare slug is this
    /// extension's).
    page: String,
    /// Its params.
    #[serde(default)]
    params: BTreeMap<String, ArgSource>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SwitchFile {
    /// The choice param whose value is the id of the child shown.
    param: String,
    /// The nodes it chooses from.
    #[schemars(with = "Vec<NodeKeys>")]
    children: Vec<serde_yaml::Value>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ComponentFile {
    /// One of the extension's `custom_components`.
    id: String,
    /// Handed to the component as is.
    #[serde(default)]
    props: Option<serde_json::Value>,
}

/// The vizes a node shows no rows through.
/// The first action of `cfg` whose `options_from` names no loader of
/// `page`: `(action, loader)`.
fn options_loader_missing<'a>(page: &Page, cfg: &'a VizConfig) -> Option<(&'a str, &'a str)> {
    cfg.actions.iter().find_map(|a| {
        let loader = a.options_from.as_deref()?;
        page.loader(loader)
            .is_none()
            .then_some((a.id.as_str(), loader))
    })
}

fn reads_no_rows(viz: Viz) -> bool {
    matches!(viz, Viz::Form | Viz::Approvals)
}

/// Parse and check page file `text`, page `slug` of extension `extension`
/// (whose commands and tools are under `namespace`), read from `rel`;
/// `kind` is the folder it was read from.
pub fn parse_page(
    extension: &str,
    namespace: &str,
    slug: &str,
    rel: &str,
    text: &str,
    kind: PageKind,
) -> Result<Page, String> {
    let file: PageFile = serde_yaml::from_str(text).map_err(|e| {
        if e.to_string().contains("unknown field `hidden`") {
            return "`hidden` is no longer a key: a page with no `category` isn't listed; a page \
                    drawn only inside another is a part (parts/); rows other pages read are a \
                    query (queries/)"
                .to_string();
        }
        e.to_string()
    })?;
    let id = format!("{namespace}/{slug}");
    let renders = file
        .renders
        .clone()
        .map(Renders::into_vec)
        .unwrap_or_default();
    let resource = !renders.is_empty();
    if let Some(why) = kind_problem(&file, kind, resource) {
        return Err(why);
    }
    // A query shows nothing itself; loaded, it is a table over its last
    // loader so one runner, one text rendering and one fixture kind serve
    // every kind.
    let view = match (&file.view, kind) {
        (Some(view), _) => view.clone(),
        (None, PageKind::Query) => {
            let last = file
                .loaders
                .as_ref()
                .and_then(|m| m.keys().last())
                .and_then(|k| k.as_str())
                .ok_or_else(|| "a query needs `loaders:`: the rows it exists for".to_string())?;
            serde_yaml::from_str(&format!("{{ viz: table, from: {last} }}"))
                .map_err(|e| e.to_string())?
        }
        (None, _) => {
            return Err(format!(
                "{} needs a `view:`: what it shows (a query, in queries/, has none)",
                kind.article()
            ))
        }
    };
    let origin = PageProvenance {
        extension: extension.to_string(),
        source: None,
        running: rel.to_string(),
        deployment: None,
        bundled: false,
        running_uri: None,
    };
    let mut file = file;
    let accepts_content = file.accepts.remove(ACCEPTS_CONTENT);
    let content = file.content.as_ref();
    let content_loader = Loader::Content {
        text: content.is_some_and(|c| c.text),
        max_bytes: content
            .and_then(|c| c.max_bytes)
            .unwrap_or(DEFAULT_CONTENT_BYTES),
    };
    let mut params = file.params;
    let switch_params = switch_params(&view);
    for p in &mut params {
        if switch_params.contains(&p.name) && p.role.is_none() {
            p.role = Some(ParamRole::Filter);
        }
    }
    let params = typed(params);
    if let Some(why) = crate::pages::spec::param_problem(&params) {
        return Err(why);
    }
    let loaders = parse_loaders(
        file.loaders.unwrap_or_default(),
        &params,
        resource.then_some(content_loader),
    )?;
    let mut ids = Ids::default();
    let mut ctx = NodeCtx {
        extension,
        page_id: &id,
        title: &file.title,
        params: &params,
        origin: &origin,
        ids: &mut ids,
    };
    let view = parse_node(&view, &mut ctx)?;
    let rail = file
        .rail
        .as_ref()
        .map(|r| parse_node(r, &mut ctx))
        .transpose()?;
    // A param a column `select:`s is the page's selection (in the `#`).
    let mut nodes = Vec::new();
    view.walk(&mut nodes);
    if let Some(r) = &rail {
        r.walk(&mut nodes);
    }
    let selected: Vec<String> = nodes
        .iter()
        .filter_map(|n| match &n.kind {
            NodeKind::Viz { config: cfg, .. } => {
                Some(cfg.columns.iter().filter_map(|c| c.select.clone()))
            }
            _ => None,
        })
        .flatten()
        .collect();
    // A param the page declares `role: view` stays one: a walkthrough's
    // `step` is selected by another node's marks, yet it is shown state, not
    // a pick (no rail chip, no history entry per step).
    let mut params = params;
    for p in &mut params {
        if selected.contains(&p.name) && p.role != Some(ParamRole::View) {
            p.role = Some(ParamRole::Selection);
        }
    }
    // A whole-page action may read a row (`{{row.x}}`, `when:`): the first
    // loader's one row, as a document's row once was.
    let actions = parse_actions(file.actions, &params, false, true)?;
    if let Some(a) = actions.iter().find(|a| a.fact.is_some()) {
        return Err(format!(
            "actions: `{}`: `fact` is for a button on a line of a `detail` node",
            a.id
        ));
    }
    if let Some(a) = actions
        .iter()
        .find(|a| a.row || a.group.is_some() || a.drag)
    {
        return Err(format!(
            "actions: `{}` acts on a row: a row action goes on the viz node that shows the row",
            a.id
        ));
    }
    let alert = file.alert.map(AlertFile::into_alert).transpose()?;
    let see_also = file
        .see_also
        .into_iter()
        .map(SeeAlsoFile::into_decl)
        .collect::<Result<Vec<_>, _>>()?;
    for need in &file.needs {
        oxplow_domain::capability::check_need(need)?;
    }
    let tool = file
        .tool
        .map(|t| crate::extension::extension_commands::tool_name(namespace, &t))
        .transpose()?;
    if let Some(loader) = &accepts_content {
        if let Some(why) = accepts_content_problem(loader, &loaders, resource) {
            return Err(why);
        }
    }
    let mut page = Page {
        id,
        extension: extension.to_string(),
        slug: slug.to_string(),
        kind,
        title: file.title,
        description: file.description,
        label: file.label,
        icon: file.icon,
        category: file.category,
        keywords: file.keywords,
        params,
        renders,
        accepts: file.accepts,
        accepts_content,
        default: file.default,
        pinned: file.pinned,
        refresh: file.refresh,
        width: file.width,
        layout: Width::Reading,
        needs: file.needs,
        actions,
        alert,
        tool,
        answers: file.answers,
        badge: file.badge,
        loaders,
        view,
        rail,
        see_also,
        origin,
    };
    page.layout = page.layout_for(false);
    check_page(&page)?;
    Ok(page)
}

/// One key of a page file: its name, whether a file carries it, and
/// whether a page, a part and a query take it (`PageKind::ALL`'s order).
pub(super) type KindKey = (&'static str, fn(&PageFile) -> bool, [bool; 3]);

/// Each key a page file may carry, and whether a page, a part and a query
/// take it. One row per key: a key missing here is every kind's.
pub(super) const KIND_KEYS: &[KindKey] = &[
    ("category", |f| f.category.is_some(), [true, false, false]),
    ("keywords", |f| f.keywords.is_some(), [true, false, false]),
    ("label", |f| f.label.is_some(), [true, false, false]),
    ("icon", |f| f.icon.is_some(), [true, false, false]),
    ("for", |f| f.renders.is_some(), [true, false, false]),
    ("accepts", |f| !f.accepts.is_empty(), [true, false, false]),
    ("default", |f| f.default, [true, false, false]),
    ("pinned", |f| f.pinned, [true, false, false]),
    ("content", |f| f.content.is_some(), [true, false, false]),
    ("answers", |f| !f.answers.is_empty(), [true, false, false]),
    ("tool", |f| f.tool.is_some(), [true, false, true]),
    ("see_also", |f| !f.see_also.is_empty(), [true, false, false]),
    ("rail", |f| f.rail.is_some(), [true, false, false]),
    ("refresh", |f| f.refresh, [true, false, false]),
    ("width", |f| f.width.is_some(), [true, false, false]),
    ("actions", |f| !f.actions.is_empty(), [true, true, false]),
    ("alert", |f| f.alert.is_some(), [true, true, false]),
    ("badge", |f| f.badge.is_some(), [true, true, false]),
];

/// Why `file` can't be the `kind` its folder says. A part is drawn only
/// inside a host and a query is rows only, so each refuses the keys that
/// give a page a tab, a launcher entry or an agent-facing identity. A
/// resource page (`for:`) is a display mode of the resources it names:
/// never listed on its own, so it has no launcher section, keywords or
/// badge, and it is handed the URI it shows as its
/// `uri` param. A standalone page has no `content`.
fn kind_problem(file: &PageFile, kind: PageKind, resource: bool) -> Option<String> {
    let column = PageKind::ALL.iter().position(|k| *k == kind)?;
    for (key, given, takes) in KIND_KEYS {
        if given(file) && !takes[column] {
            let who = PageKind::ALL
                .iter()
                .enumerate()
                .filter(|(i, _)| takes[*i])
                .map(|(_, k)| format!("{} in {}/", k.article(), k.folder()))
                .collect::<Vec<_>>()
                .join(" or ");
            return Some(format!(
                "this is {}: it takes no `{key}` ({who} does)",
                kind.is_what()
            ));
        }
    }
    if kind == PageKind::Query && file.view.is_some() {
        return Some(
            "a query has no `view:`: it is rows other pages read (a page or a part shows them)"
                .into(),
        );
    }
    if let Some(p) = file.params.iter().find(|p| p.name == CONTENT) {
        return Some(format!(
            "param `{}`: `{CONTENT}` is the name of a resource page's loader, so a param can't have it",
            p.name
        ));
    }
    if !resource {
        if file.content.is_some() {
            return Some(
                "`content:` configures the `content` loader of a resource page: this page has no `for:`"
                    .into(),
            );
        }
        return None;
    }
    for (key, given) in [
        ("category", file.category.is_some()),
        ("keywords", file.keywords.is_some()),
        ("badge", file.badge.is_some()),
    ] {
        if given {
            return Some(format!(
                "a page with `for:` is a display mode of a resource, opened from the resource and never listed on its own: \
                 it takes no `{key}` (a page with no `for:` is the one the launcher and search list)"
            ));
        }
    }
    if !file.params.iter().any(|p| p.name == "uri") {
        return Some(
            "a page with `for:` is given the URI it shows: declare `params: [{ name: uri }]`"
                .into(),
        );
    }
    if let Some(max) = file.content.as_ref().and_then(|c| c.max_bytes) {
        if max == 0 || max > MAX_CONTENT_BYTES {
            return Some(format!(
                "content: `max_bytes: {max}` must be between 1 and {MAX_CONTENT_BYTES} (4 MiB)"
            ));
        }
    }
    None
}

/// The `accepts` key that names a loader, not a URI param.
pub const ACCEPTS_CONTENT: &str = "content";

/// Why `accepts: { content: <loader> }` can't be asked of a URI: the
/// daemon runs only that loader's chain (sql, rows, a read command,
/// `content`) to decide, so it can't need another page.
fn accepts_content_problem(loader: &str, loaders: &[LoaderDecl], resource: bool) -> Option<String> {
    if !resource {
        return Some(
            "`accepts: content` is for a resource page (a page with `for:`): it says what a URI's content must hold for the page to be offered"
                .into(),
        );
    }
    let Some(decl) = loaders.iter().find(|l| l.name == loader) else {
        let names: Vec<&str> = loaders.iter().map(|l| l.name.as_str()).collect();
        return Some(format!(
            "`accepts: content: {loader}` isn't a loader of the page (loaders: {})",
            names.join(", ")
        ));
    };
    let mut wanted = vec![decl.name.clone()];
    let mut at = 0;
    while let Some(current) = wanted.get(at).cloned() {
        at += 1;
        let Some(l) = loaders.iter().find(|l| l.name == current) else {
            continue;
        };
        if matches!(l.loader, Loader::Page { .. }) {
            return Some(format!(
                "`accepts: content: {loader}` reads the `page` loader `{}`: it is decided from `sql`, `rows`, read-only `command` and `content` loaders only",
                l.name
            ));
        }
        for read in &l.reads_loaders {
            if !wanted.contains(read) {
                wanted.push(read.clone());
            }
        }
    }
    None
}

/// The id of an inline page: a markdown block's or an agent's one-off.
pub const INLINE_ID: &str = "inline";

/// Parse an inline page — a ` ```oxplow-page ` block's, an agent's
/// one-off — which only reads: its loaders are queries, rows and other
/// pages' loaders; its nodes show, embed deployed pages, and never act.
pub fn parse_inline_page(text: &str) -> Result<Page, String> {
    let mut page = parse_page(
        INLINE_ID,
        INLINE_ID,
        INLINE_ID,
        INLINE_ID,
        text,
        PageKind::Page,
    )?;
    page.id = INLINE_ID.to_string();
    if let Some(why) = inline_problem(&page) {
        return Err(why);
    }
    Ok(page)
}

/// The extension a temp page (a page file on `oxplow:temp`) is under, so
/// its id is `temp/<id>`.
pub const TEMP_EXTENSION: &str = "temp";

/// The file `temp/<id>` is, by its name on `oxplow:temp`.
pub fn temp_file_name(id: &str) -> String {
    format!("{id}.yaml")
}

/// Parse a temp page: the page file `<id>.yaml` on `oxplow:temp`, an
/// agent's shown view. It has the inline rules (it only reads), is
/// `temp/<id>`, runs from its temp file (`PageProvenance.running_uri`, so
/// Definition in About works) and is never a resource page.
pub fn parse_temp_page(
    layout: &oxplow_config::layout::Layout,
    id: &str,
    text: &str,
) -> Result<Page, String> {
    let file = temp_file_name(id);
    let rel = crate::extension::extensions::shown(layout.checkout(), &layout.temp().join(&file));
    let mut page = parse_page(
        TEMP_EXTENSION,
        TEMP_EXTENSION,
        id,
        &rel,
        text,
        PageKind::Page,
    )?;
    if let Some(why) = inline_problem(&page) {
        return Err(why);
    }
    if page.is_resource_page() {
        return Err("a temp page is a view, not a display mode: it can't have `for:`".into());
    }
    page.origin.running_uri = Some(oxplow_domain::uri::build::file_uri_at(
        &file,
        Some(oxplow_domain::filesystem::TEMP),
        None,
        None,
    ));
    Ok(page)
}

/// Why `page` can't be an inline page: something in it acts.
fn inline_problem(page: &Page) -> Option<String> {
    if let Some(l) = page
        .loaders
        .iter()
        .find(|l| matches!(l.loader, Loader::Command { .. }))
    {
        return Some(format!(
            "loader `{}`: an inline page reads only through `sql`, `rows` and `page` loaders, \
             not a command; to try a page that reads one, write it as a page file in an \
             extension and run its draft (`oxplow_run_page {{ page, draft: true }}`)",
            l.name
        ));
    }
    if !page.actions.is_empty() {
        return Some("an inline page takes no actions: it shows, it never acts".into());
    }
    for node in page.nodes() {
        let why = match &node.kind {
            NodeKind::Component { .. } => Some("a component"),
            NodeKind::Slot { .. } => Some("a slot"),
            NodeKind::ActionPoint { .. } => Some("an action point"),
            NodeKind::Viz { config: cfg, .. } if !cfg.actions.is_empty() => Some("actions"),
            NodeKind::Viz { config: cfg, .. } => match cfg.viz {
                Viz::Form => Some("a form"),
                Viz::Approvals => Some("approvals"),
                Viz::Settings => Some("settings editor"),
                Viz::Terminal => Some("a terminal"),
                Viz::Editor => Some("an editor"),
                Viz::Custom => Some("a component"),
                _ => None,
            },
            _ => None,
        };
        if let Some(what) = why {
            return Some(format!(
                "node `{}`: an inline page can't hold {what}: it shows, it never acts",
                node.id
            ));
        }
    }
    None
}

/// The params named by a `switch` anywhere in `view`.
fn switch_params(view: &serde_yaml::Value) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(v: &serde_yaml::Value, out: &mut Vec<String>) {
        let Some(m) = v.as_mapping() else { return };
        if let Some(sw) = m.get("switch").and_then(|s| s.as_mapping()) {
            if let Some(p) = sw.get("param").and_then(|p| p.as_str()) {
                out.push(p.to_string());
            }
            for c in sw
                .get("children")
                .and_then(|c| c.as_sequence())
                .into_iter()
                .flatten()
            {
                walk(c, out);
            }
        }
        for key in ["stack", "grid"] {
            for c in m
                .get(key)
                .and_then(|c| c.as_sequence())
                .into_iter()
                .flatten()
            {
                walk(c, out);
            }
        }
    }
    walk(view, &mut out);
    out
}

/// A loader name: a plain lowercase identifier that can't be mistaken for
/// (or shadow) a published dataset, or be a SQL keyword.
fn loader_name_problem(name: &str) -> Option<String> {
    let plain = name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !plain {
        return Some(format!(
            "loader `{name}`: a loader's name is lowercase letters, digits and `_`, starting with a letter"
        ));
    }
    if name == CONTENT {
        return Some(format!(
            "loader `{name}`: `{CONTENT}` is the system's loader of a resource page (a page with `for:`): name it something else"
        ));
    }
    if oxplow_db::sql_tokens::is_reserved_word(name) {
        return Some(format!(
            "loader `{name}`: that name is a SQL keyword, which SQL can't name a table by: \
             name it something else"
        ));
    }
    if name.starts_with("v_") || name.starts_with("m_") || matches!(name, "temp" | "main") {
        return Some(format!(
            "loader `{name}`: that name is a dataset's (or the database's): name it something else"
        ));
    }
    None
}

/// The names `sql` reads as tables, lowercased: the one table-position
/// scanner (`oxplow_db::sql_tokens::table_reads`), less the statement's own
/// CTE names, which are no loader.
fn sql_names(sql: &str) -> Result<Vec<String>, String> {
    use oxplow_db::sql_tokens::{cte_names, table_reads};
    let ctes = cte_names(sql).map_err(|e| e.to_string())?;
    Ok(table_reads(sql)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|n| n.to_ascii_lowercase())
        .filter(|n| !ctes.contains(n))
        .collect())
}

/// The `:param` names `sql` binds, by the one SQL tokenizer.
fn sql_params(sql: &str) -> Result<Vec<String>, String> {
    use oxplow_db::sql_tokens::{tokenize, TokenKind};
    let tokens = tokenize(sql).map_err(|e| e.to_string())?;
    let mut out: Vec<String> = Vec::new();
    for t in tokens.iter().filter(|t| t.kind == TokenKind::Param) {
        if let Some(name) = t.text.strip_prefix(':') {
            if !out.iter().any(|n| n == name) {
                out.push(name.to_string());
            }
        }
    }
    Ok(out)
}

/// A resource page's `content` loader, first of its loaders.
fn content_decl(loader: Loader) -> LoaderDecl {
    LoaderDecl {
        name: CONTENT.to_string(),
        loader,
        columns: Vec::new(),
        reads: Vec::new(),
        refresh: None,
        empty: None,
        live: None,
        anchors: None,
        reads_loaders: Vec::new(),
        reads_params: vec!["uri".to_string()],
        reads_files: false,
    }
}

/// Whether `sql` reads `content` as a table (`FROM content`, `JOIN content`).
fn reads_content_table(sql: &str) -> bool {
    sql_names(sql).is_ok_and(|names| names.iter().any(|n| n == CONTENT))
}

const STANDALONE_CONTENT: &str =
    "`content` is the loader a resource page (a page with `for:`) is handed; \
     a page with no `for:` has none: query for what it shows";

/// `loaders` as declared, after the system's `content` loader when `content`
/// is given (a resource page).
/// The declared param whose bound part `name` is: a date_range's
/// `<name>_from` / `<name>_to`, a page's `<name>_limit` / `<name>_offset`.
fn part_of<'a>(params: &'a [PageParam], name: &str) -> Option<&'a str> {
    params.iter().map(|p| (p, p.kind())).find_map(|(p, kind)| {
        let parts: &[&str] = match kind {
            crate::pages::spec::ParamType::DateRange => &["_from", "_to"],
            crate::pages::spec::ParamType::Page => &["_limit", "_offset"],
            _ => return None,
        };
        parts
            .iter()
            .any(|s| name.strip_suffix(s) == Some(p.name.as_str()))
            .then_some(p.name.as_str())
    })
}

fn parse_loaders(
    loaders: serde_yaml::Mapping,
    params: &[PageParam],
    content: Option<Loader>,
) -> Result<Vec<LoaderDecl>, String> {
    let resource = content.is_some();
    let mut names: Vec<String> = Vec::new();
    if resource {
        names.push(CONTENT.to_string());
    }
    names.extend(
        loaders
            .keys()
            .map(|k| k.as_str().unwrap_or_default().to_string()),
    );
    let mut out: Vec<LoaderDecl> = content.map(content_decl).into_iter().collect();
    let offset = usize::from(resource);
    for (index, (key, value)) in loaders.into_iter().enumerate() {
        let index = index + offset;
        let name = key
            .as_str()
            .ok_or_else(|| "loaders: a loader's name is text".to_string())?
            .to_string();
        if let Some(why) = loader_name_problem(&name) {
            return Err(why);
        }
        let file: LoaderFile =
            serde_yaml::from_value(value).map_err(|e| format!("loader `{name}`: {e}"))?;
        let kinds = [
            file.sql.is_some(),
            file.command.is_some(),
            file.page.is_some(),
            file.rows.is_some(),
            file.parse.is_some(),
            file.grep.is_some(),
        ];
        if kinds.iter().filter(|k| **k).count() != 1 {
            return Err(format!(
                "loader `{name}` needs exactly one of `sql`, `command`, `page`, `rows`, `parse` \
                 or `grep`"
            ));
        }
        if file.text.is_some() && file.parse.is_none() {
            return Err(format!("loader `{name}`: `text` is for a `parse` loader"));
        }
        if file.loader.is_some() && file.page.is_none() {
            return Err(format!("loader `{name}`: `loader` is for a `page` loader"));
        }
        let earlier = &names[..index];
        let later = |reads: &str| names[index + 1..].iter().any(|n| n == reads);
        let mut reads_loaders = Vec::new();
        let mut reads_params = Vec::new();
        let check_arg = |arg: &ArgSource,
                         reads_loaders: &mut Vec<String>,
                         reads_params: &mut Vec<String>|
         -> Result<(), String> {
            match arg {
                ArgSource::Param { param } => {
                    if !params.iter().any(|p| &p.name == param) && !ViewContext::supplies(param) {
                        return Err(format!(
                            "loader `{name}`: param `{param}` isn't one of the page's"
                        ));
                    }
                    reads_params.push(param.clone());
                }
                ArgSource::Column { from } => {
                    let source = from.split('.').next().unwrap_or_default();
                    if source == CONTENT && !resource {
                        return Err(format!("loader `{name}`: {STANDALONE_CONTENT}"));
                    }
                    if !earlier.iter().any(|n| n == source) || !from.contains('.') {
                        return Err(format!(
                            "loader `{name}`: `from: {from}` names `{source}`, which isn't a loader \
                             declared before it (write `<loader>.<column>`)"
                        ));
                    }
                    if !reads_loaders.iter().any(|n| n == source) {
                        reads_loaders.push(source.to_string());
                    }
                }
                ArgSource::Literal(_) => {}
            }
            Ok(())
        };
        if !file.params.is_empty() && file.command.is_some() {
            return Err(format!(
                "loader `{name}`: a command loader takes `args`, not `params`"
            ));
        }
        let loader = if let Some(sql) = file.sql {
            for arg in file.params.values() {
                check_arg(arg, &mut reads_loaders, &mut reads_params)?;
            }
            if !resource && reads_content_table(&sql) {
                return Err(format!("loader `{name}`: {STANDALONE_CONTENT}"));
            }
            for word in sql_names(&sql).map_err(|e| format!("loader `{name}`: {e}"))? {
                if word == name {
                    continue;
                }
                if later(&word) {
                    return Err(format!(
                        "loader `{name}` reads `{word}`, which is declared after it: a loader \
                         reads only the loaders before it"
                    ));
                }
                if earlier.contains(&word) && !reads_loaders.contains(&word) {
                    reads_loaders.push(word);
                }
            }
            for p in sql_params(&sql).map_err(|e| format!("loader `{name}`: {e}"))? {
                if file.params.contains_key(&p) {
                    continue;
                }
                // A date_range's `_from`/`_to`, a page's `_limit`/`_offset`
                // follow from the param: reading one reads it.
                if let Some(whole) = part_of(params, &p) {
                    if !reads_params.iter().any(|r| r == whole) {
                        reads_params.push(whole.to_string());
                    }
                }
                if !reads_params.contains(&p) {
                    reads_params.push(p);
                }
            }
            Loader::Sql {
                sql,
                params: file.params,
            }
        } else if let Some(command) = file.command {
            oxplow_domain::CommandSpec::validate_id(&command)
                .map_err(|e| format!("loader `{name}`: {e}"))?;
            for arg in file.args.values() {
                check_arg(arg, &mut reads_loaders, &mut reads_params)?;
            }
            if file.reads.is_empty() && file.refresh.is_none() {
                return Err(format!(
                    "loader `{name}`: a command loader says what makes it run again: `reads` \
                     (the datasets it reads) or `refresh` (`manual`, or `{{ every: 30s }}`)"
                ));
            }
            Loader::Command {
                command,
                args: file.args,
                items: file.items,
            }
        } else if let Some(page) = file.page {
            let loader = file.loader.ok_or_else(|| {
                format!("loader `{name}`: a page loader names the page's `loader` it takes")
            })?;
            for arg in file.params.values() {
                check_arg(arg, &mut reads_loaders, &mut reads_params)?;
            }
            Loader::Page {
                page,
                loader,
                params: file.params,
            }
        } else if let Some(format) = file.parse {
            let format = ParseFormat::parse(&format).ok_or_else(|| {
                format!(
                    "loader `{name}`: `parse: {format}` isn't a format: {}",
                    ParseFormat::NAMES
                )
            })?;
            let text = match (file.text, file.file) {
                (Some(_), Some(_)) => {
                    return Err(format!(
                        "loader `{name}`: a `parse` loader has `text` or `file`, not both"
                    ))
                }
                (Some(arg), None) => {
                    check_arg(&arg, &mut reads_loaders, &mut reads_params)?;
                    ParseText::Arg { arg }
                }
                (None, Some(path)) => {
                    if let Some(why) = parse_file_problem(&path) {
                        return Err(format!("loader `{name}`: `file` {why}"));
                    }
                    ParseText::File { path }
                }
                (None, None) => {
                    return Err(format!(
                        "loader `{name}`: a `parse` loader says where its text comes from: \
                         `text` (a param, `{{ from: content.text }}`, or the text itself) or \
                         `file` (a path in the project)"
                    ))
                }
            };
            Loader::Parse { format, text }
        } else if let Some(grep) = file.grep {
            if let Some(why) = grep_glob_problem(&grep.files) {
                return Err(format!("loader `{name}`: `files` {why}"));
            }
            let re = super::grep::grep_regex(&grep.pattern, grep.multiline)
                .map_err(|e| format!("loader `{name}`: `match` isn't a regular expression: {e}"))?;
            let captures: Vec<String> = re.capture_names().flatten().map(String::from).collect();
            let fixed = super::grep::GREP_COLUMNS;
            if let Some(taken) = captures.iter().find(|c| fixed.contains(&c.as_str())) {
                return Err(format!(
                    "loader `{name}`: the capture `{taken}` is one of the columns every hit has \
                     (`{}`): name it something else",
                    fixed.join("`, `")
                ));
            }
            let max = grep.max.unwrap_or(GREP_MAX);
            if !(1..=GREP_MAX).contains(&max) {
                return Err(format!(
                    "loader `{name}`: `max` is from 1 to {GREP_MAX}, not {max}"
                ));
            }
            Loader::Grep {
                files: grep.files,
                pattern: grep.pattern,
                max,
                multiline: grep.multiline,
                captures,
            }
        } else {
            let rows = file.rows.unwrap_or_default();
            let mut columns: Vec<String> = Vec::new();
            for row in &rows {
                for k in row.keys() {
                    let k = k.as_str().unwrap_or_default().to_string();
                    if !columns.contains(&k) {
                        columns.push(k);
                    }
                }
            }
            let rows = rows
                .iter()
                .map(|row| {
                    columns
                        .iter()
                        .map(|c| {
                            row.get(c.as_str())
                                .map(|v| {
                                    SqlCell::from(
                                        serde_json::to_value(v).unwrap_or(serde_json::Value::Null),
                                    )
                                })
                                .unwrap_or(SqlCell::Null(()))
                        })
                        .collect()
                })
                .collect();
            Loader::Rows { columns, rows }
        };
        let reads_files = loader.reads_repo_files()
            || out
                .iter()
                .any(|d: &LoaderDecl| d.reads_files && reads_loaders.contains(&d.name));
        out.push(LoaderDecl {
            reads_files,
            name,
            loader,
            columns: file.columns,
            reads: file.reads,
            refresh: file.refresh,
            empty: file.empty,
            live: file.live,
            anchors: file.anchors,
            reads_loaders,
            reads_params,
        });
    }
    Ok(out)
}

/// Node ids handed out so far, so defaults don't collide.
#[derive(Default)]
struct Ids {
    layout: BTreeMap<&'static str, usize>,
}

impl Ids {
    fn layout(&mut self, kind: &'static str) -> String {
        let n = self.layout.entry(kind).or_default();
        *n += 1;
        if *n == 1 {
            kind.to_string()
        } else {
            format!("{kind}-{n}")
        }
    }
}

struct NodeCtx<'a> {
    extension: &'a str,
    page_id: &'a str,
    title: &'a str,
    params: &'a [PageParam],
    origin: &'a PageProvenance,
    ids: &'a mut Ids,
}

impl NodeKeys {
    /// `own`, read; a value of the wrong type is refused naming its key
    /// (YAML's own error doesn't).
    fn read(own: serde_yaml::Mapping) -> Result<Self, String> {
        let parse = |m: serde_yaml::Mapping| {
            serde_yaml::from_value::<Self>(serde_yaml::Value::Mapping(m)).map_err(|e| e.to_string())
        };
        parse(own.clone()).map_err(|why| {
            own.into_iter()
                .find_map(|(key, value)| {
                    let name = key.as_str().unwrap_or_default().to_string();
                    let one = serde_yaml::Mapping::from_iter([(key, value)]);
                    Some(format!("`{name}`: {}", parse(one).err()?))
                })
                .unwrap_or(why)
        })
    }
}

/// [`NodeKeys`]' names.
pub(super) const NODE_KEYS: [&str; 13] = [
    "id",
    "title",
    "description",
    "hide_title",
    "callout",
    "title_from",
    "icon",
    "collapsible",
    "collapsed",
    "link",
    "replaceable",
    "size",
    "when",
];

pub(super) const NODE_KINDS: &str =
    "`stack`, `grid`, `switch`, `viz`, `embed`, `slot`, `markdown`, `component` or `action_point`";

fn parse_node(value: &serde_yaml::Value, ctx: &mut NodeCtx<'_>) -> Result<Node, String> {
    let mut map = value
        .as_mapping()
        .cloned()
        .ok_or_else(|| format!("a node is a mapping with one of {NODE_KINDS}"))?;
    let take_str = |map: &mut serde_yaml::Mapping, key: &str| -> Result<Option<String>, String> {
        match map.remove(key) {
            None => Ok(None),
            Some(serde_yaml::Value::String(s)) => Ok(Some(s)),
            Some(other) => Err(format!("`{key}` is text, not {other:?}")),
        }
    };
    // What every node takes, read as one strict struct; what is left says
    // which node it is.
    let own: serde_yaml::Mapping = NODE_KEYS
        .iter()
        .filter_map(|key| map.remove(key).map(|v| ((*key).into(), v)))
        .collect();
    let NodeKeys {
        id,
        title,
        description,
        hide_title,
        callout,
        title_from,
        icon,
        collapsible,
        collapsed,
        link,
        replaceable,
        size,
        when,
    } = NodeKeys::read(own)?;
    if let Some(icon) = &icon {
        if !callout {
            return Err("`icon` is for a section with `callout: true`".to_string());
        }
        if let Some(why) = crate::extension::extension_resources::icon_problem(icon) {
            return Err(why);
        }
    }
    let collapsible = collapsible || collapsed;
    let when = when
        .map(|v| {
            parse_when(v, ctx.params).map_err(|why| match &id {
                Some(id) => format!("node `{id}`: {why}"),
                None => why,
            })
        })
        .transpose()?;
    let only = |map: &serde_yaml::Mapping, kind: &str| -> Result<(), String> {
        let extra: Vec<String> = map
            .keys()
            .filter_map(|k| k.as_str())
            .filter(|k| *k != kind)
            .map(|k| format!("`{k}`"))
            .collect();
        if extra.is_empty() {
            Ok(())
        } else {
            Err(format!("a `{kind}` node takes no {}", extra.join(", ")))
        }
    };
    let children = |seq: Option<&serde_yaml::Value>,
                    kind: &str,
                    ctx: &mut NodeCtx<'_>|
     -> Result<Vec<Node>, String> {
        seq.and_then(|s| s.as_sequence())
            .ok_or_else(|| format!("`{kind}` is a list of nodes"))?
            .iter()
            .map(|c| parse_node(c, ctx))
            .collect()
    };
    let (default_id, kind) = if map.contains_key("viz") {
        let from = take_str(&mut map, "from")?;
        let file: VizFile =
            serde_yaml::from_value(serde_yaml::Value::Mapping(map)).map_err(|e| {
                if e.to_string().contains("unknown field `hide_empty`") {
                    return "`hide_empty` is no longer a key: every section stays on the page, an \
                            empty one over its `empty:` line"
                        .to_string();
                }
                e.to_string()
            })?;
        let node_id = id
            .clone()
            .or_else(|| from.clone())
            .unwrap_or_else(|| ctx.ids.layout("view"));
        let cfg = leaf_viz(ctx, &node_id, title.as_deref(), file)?;
        (
            node_id,
            NodeKind::Viz {
                from,
                config: Box::new(cfg),
            },
        )
    } else if map.contains_key("stack") {
        only(&map, "stack")?;
        let kids = children(map.get("stack"), "stack", ctx)?;
        (ctx.ids.layout("stack"), NodeKind::Stack { children: kids })
    } else if map.contains_key("grid") {
        only(&map, "grid")?;
        let kids = children(map.get("grid"), "grid", ctx)?;
        (ctx.ids.layout("grid"), NodeKind::Grid { children: kids })
    } else if map.contains_key("switch") {
        only(&map, "switch")?;
        let sw: SwitchFile = serde_yaml::from_value(map.remove("switch").unwrap_or_default())
            .map_err(|e| format!("`switch`: {e}"))?;
        let kids = sw
            .children
            .iter()
            .map(|c| parse_node(c, ctx))
            .collect::<Result<Vec<_>, _>>()?;
        (
            ctx.ids.layout("switch"),
            NodeKind::Switch {
                param: sw.param,
                children: kids,
            },
        )
    } else if map.contains_key("embed") {
        only(&map, "embed")?;
        let e: EmbedFile = serde_yaml::from_value(map.remove("embed").unwrap_or_default())
            .map_err(|e| format!("`embed`: {e}"))?;
        let slug = e.page.rsplit('/').next().unwrap_or(&e.page).to_string();
        (
            slug,
            NodeKind::Embed {
                page: e.page,
                params: e.params,
            },
        )
    } else if map.contains_key("slot") {
        only(&map, "slot")?;
        let name = take_str(&mut map, "slot")?.unwrap_or_default();
        (name.clone(), NodeKind::Slot { name })
    } else if map.contains_key("markdown") {
        only(&map, "markdown")?;
        let text = take_str(&mut map, "markdown")?.unwrap_or_default();
        (ctx.ids.layout("markdown"), NodeKind::Markdown { text })
    } else if map.contains_key("action_point") {
        let context = match map.remove("context") {
            None => BTreeMap::new(),
            Some(v) => serde_yaml::from_value::<BTreeMap<String, ArgSource>>(v)
                .map_err(|e| format!("`context`: {e}"))?,
        };
        only(&map, "action_point")?;
        let point = take_str(&mut map, "action_point")?.unwrap_or_default();
        if !oxplow_domain::commands::is_action_point_id(&point) {
            return Err(format!(
                "`action_point: {point}` isn't an action point (`<extension>/<name>`, as `oxplow/task.new`)"
            ));
        }
        (
            ctx.ids.layout("action_point"),
            NodeKind::ActionPoint { point, context },
        )
    } else if map.contains_key("component") {
        only(&map, "component")?;
        let c: ComponentFile = serde_yaml::from_value(map.remove("component").unwrap_or_default())
            .map_err(|e| format!("`component`: {e}"))?;
        (
            c.id.clone(),
            NodeKind::Component {
                component: c.id,
                props: c.props,
                sizing: Default::default(),
            },
        )
    } else {
        return Err(format!("a node needs one of {NODE_KINDS}"));
    };
    Ok(Node {
        id: id.unwrap_or(default_id),
        title,
        description,
        hide_title,
        callout,
        title_from,
        icon,
        collapsible,
        collapsed,
        link,
        replaceable,
        size,
        when,
        kind,
    })
}

/// A viz node's config as a viz config with no query: its rows are its loader's.
fn leaf_viz(
    ctx: &NodeCtx<'_>,
    node_id: &str,
    title: Option<&str>,
    f: VizFile,
) -> Result<VizConfig, String> {
    let actions = parse_actions(
        f.actions,
        ctx.params,
        f.group.is_some(),
        holds_one_row(f.viz),
    )
    .map_err(|e| format!("node `{node_id}`: {e}"))?;
    if let Some((id, fact)) = actions.iter().find_map(|a| {
        a.fact
            .as_ref()
            .filter(|fact| f.viz != Viz::Detail || !f.columns.iter().any(|c| &c.key == *fact))
            .map(|fact| (&a.id, fact))
    }) {
        return Err(format!(
            "node `{node_id}`: actions: `{id}`: `fact: {fact}` isn't a column of this `detail`, and `fact` is for a line of one"
        ));
    }
    let cfg = VizConfig {
        id: format!("{}#{node_id}", ctx.page_id),
        extension: ctx.extension.to_string(),
        slug: node_id.to_string(),
        title: title.unwrap_or(ctx.title).to_string(),
        viz: f.viz,
        params: ctx.params.to_vec(),
        columns: f.columns,
        empty: f.empty,
        hide_header: f.hide_header,
        fold: f.fold,
        lead_format: f.lead.as_ref().and_then(LeadDecl::format),
        lead: f.lead.map(LeadDecl::column),
        chart: f.chart,
        tree: f.tree,
        timeline: f.timeline,
        spans: f.spans,
        hierarchy: f.hierarchy,
        walkthrough: f.walkthrough,
        pager: f.pager,
        graph: f.graph,
        matrix: f.matrix,
        steps: f.steps,
        sections: f.sections,
        hunks: f.hunks,
        code: f.code,
        media: f.media,
        diff: f.diff,
        editor: f.editor,
        terminal: f.terminal,
        markdown: f.markdown,
        settings: f.settings,
        form: f.form,
        custom: f.custom,
        group: f.group,
        emphasis: f.emphasis,
        reveal: f.reveal,
        single_line: f.single_line,
        chartable: f.chartable,
        depth: f.depth,
        edge: f.edge,
        fills: f.viz.fills(),
        actions,
        sizing: None,
        origin: ctx.origin.clone(),
    };
    // A custom viz's component is the extension's: checked where it loads.
    if cfg.viz != Viz::Custom {
        if let Some(why) = shape_problem(&cfg, &[]) {
            return Err(format!("node `{node_id}`: {why}"));
        }
    }
    Ok(cfg)
}

/// A section — a child of a `stack`, `grid` or `switch` — says what it is
/// with a `title`; whether that heading is drawn is `hide_title`. A slot
/// or an embed takes its title from the page it shows, so it needs none.
fn check_titles(node: &Node) -> Result<(), String> {
    for child in node.children() {
        let titled = child.title.as_deref().is_some_and(|t| !t.trim().is_empty());
        if !titled
            && !matches!(
                child.kind,
                NodeKind::Slot { .. } | NodeKind::Embed { .. } | NodeKind::ActionPoint { .. }
            )
        {
            return Err(format!(
                "node `{}` is a section and needs a `title`: give it one, and add \
                 `hide_title: true` if its heading shouldn't show (Contents and agents \
                 still read it)",
                child.id
            ));
        }
        check_titles(child)?;
    }
    Ok(())
}

/// What needs the whole page: node ids, bindings, selections, switches,
/// the badge and the answers.
fn check_page(page: &Page) -> Result<(), String> {
    // A node another extension's page may stand in for names a target
    // oxplow knows, once per page.
    let mut targets: Vec<&str> = Vec::new();
    for node in page.nodes() {
        let Some(target) = node.replaceable.as_deref() else {
            continue;
        };
        if oxplow_domain::replaceable::replaceable(target).is_none() {
            return Err(format!(
                "node `{}`: `replaceable: {target}` isn't a replaceable component ({})",
                node.id,
                oxplow_domain::replaceable::targets()
            ));
        }
        if targets.contains(&target) {
            return Err(format!("`replaceable: {target}` is placed once on a page"));
        }
        targets.push(target);
    }
    check_titles(&page.view)?;
    if let Some(rail) = &page.rail {
        check_titles(rail)?;
    }
    let mut seen: Vec<&str> = Vec::new();
    for node in page.nodes() {
        if seen.contains(&node.id.as_str()) {
            return Err(format!(
                "node id `{}` is used twice: give one an `id`",
                node.id
            ));
        }
        seen.push(&node.id);
        match &node.kind {
            NodeKind::Viz { from, config: cfg } => {
                if let Some((action, loader)) = options_loader_missing(page, cfg) {
                    return Err(format!(
                        "node `{}`: action `{action}` takes its options from `{loader}`, but there is no loader `{loader}` in `loaders:`",
                        node.id
                    ));
                }
                match from {
                    Some(from) if page.loader(from).is_none() => {
                        return Err(format!(
                            "node `{}` shows `{from}`, but there is no loader `{from}` in `loaders:`",
                            node.id
                        ));
                    }
                    None if !reads_no_rows(cfg.viz) => {
                        return Err(format!(
                            "node `{}` needs `from`: the loader whose rows it shows",
                            node.id
                        ));
                    }
                    _ => {}
                }
            }
            NodeKind::Switch { param, .. } => {
                let declared = page.params.iter().find(|p| &p.name == param);
                if declared.is_none_or(|p| p.role != Some(ParamRole::Filter)) {
                    return Err(format!(
                        "node `{}` switches on param `{param}`: declare it among the page's \
                         params as a `filter`",
                        node.id
                    ));
                }
            }
            _ => {}
        }
    }
    if let Some(b) = &page.badge {
        if page.loader(&b.loader).is_none() {
            return Err(format!(
                "badge: there is no loader `{}` in `loaders:`",
                b.loader
            ));
        }
    }
    for entry in &page.see_also {
        match entry {
            SeeAlsoDecl::Rows { from } if page.loader(from).is_none() => {
                return Err(format!(
                    "see_also: there is no loader `{from}` in `loaders:`"
                ));
            }
            SeeAlsoDecl::Page { params, .. } => {
                for source in params.values() {
                    match source {
                        ArgSource::Param { param }
                            if !page.params.iter().any(|p| &p.name == param) =>
                        {
                            return Err(format!(
                                "see_also: `param: {param}` isn't one of the page's params"
                            ));
                        }
                        ArgSource::Column { from } => {
                            let loader = from.split('.').next().unwrap_or(from);
                            if page.loader(loader).is_none() {
                                return Err(format!(
                                    "see_also: `from: {from}` names no loader `{loader}` in `loaders:`"
                                ));
                            }
                        }
                        _ => {}
                    }
                }
            }
            SeeAlsoDecl::Rows { .. } => {}
        }
    }
    for a in &page.answers {
        if a.question.trim().is_empty() {
            return Err("answers: a question is needed".into());
        }
        if let Some(name) = a
            .params
            .keys()
            .find(|k| !page.params.iter().any(|p| &p.name == *k))
        {
            return Err(format!(
                "answers: \"{}\" gives param `{name}`, which isn't one of the page's",
                a.question
            ));
        }
    }
    Ok(())
}
