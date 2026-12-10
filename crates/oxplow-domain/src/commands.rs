//! Commands: the one write path (`.context/commands.md`). Pure data here — the spec a command
//! declares, who is running it, and what running it produced. The bus
//! that executes them lives in `oxplow-app`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use specta::Type;

use crate::events::schema::ActorKind;
use crate::events::validate_type_name;
use crate::ids::{AgentSessionId, StreamId, ThreadId};
use crate::{DomainError, EventId};

/// The surface a run comes through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum Invoker {
    Human,
    Agent,
    Page,
    Job,
}

/// Whether a person's run must be confirmed by them first (the second
/// click). An agent's run doesn't ask: what an agent may call is its
/// harness's to decide. An effect's run is kept as a proposal, a job's or
/// oxplow's is refused. Ordered weakest first, so an operation's floor
/// compares: a declaration may ask more than its operation's
/// `confirm_at_least`, never less.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Type, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Confirm {
    Never,
    Always,
    /// Irreversible; presented as destructive and always confirmed.
    Destructive,
}

impl Confirm {
    pub fn required(&self) -> bool {
        !matches!(self, Confirm::Never)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    Stable,
    Experimental,
}

/// Whether the handler runs inside the bus's transaction (with the command run
/// row and `command.executed`), or outside it, against a system the bus
/// doesn't own — a VCS, a provider process, a collector's script — and is
/// recorded after it returns (`External`). A `Dispatch` command decides
/// per input (the `task.*` verbs: oxplow's own items in the
/// transaction, another provider's through its process) and then runs
/// exactly as one or the other. A test lists the `External` and the
/// `Dispatch` commands, so each one is a reviewed choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Atomicity {
    Tx,
    External,
    Dispatch,
}

/// What a run changes, and so whether it is recorded and who may make it —
/// a scope's (`Scope::access`) and a command's (`CommandSpec::access`, the
/// strongest among the scopes it needs). Ordered weakest first. Not where
/// its handler runs: that is the operation's handler, in the bus's
/// transaction or outside it (`config.write`'s `set` is one transaction,
/// the file written after it commits; `providers.sync` commits each batch
/// in its own).
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    Type,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// Changes only what the person sees (open a page, find in a file).
    View,
    /// Reads, changes nothing (`sql.read`).
    Read,
    /// Changes oxplow's own records (filing and editing tasks): recorded,
    /// open to any thread.
    Record,
    /// Changes something outside oxplow's records — files, git, processes,
    /// the configuration: recorded, and an agent's or job's run must be
    /// bound to an open thread (the worktree it changes).
    #[default]
    Write,
}

impl Access {
    /// A `View` or a `Read`: runs without a `command.executed` event (a
    /// polling agent must not fill the log) and leaves a command run row
    /// with no input or result, on a read snapshot, can't ask for a
    /// confirmation, and any thread may run it.
    pub fn reads_only(self) -> bool {
        matches!(self, Access::View | Access::Read)
    }

    /// A `Record` or a `Write`: recorded, and logs `command.executed`.
    pub fn records(self) -> bool {
        !self.reads_only()
    }

    /// A `Write`: a gated actor's run must be bound to an open thread.
    pub fn needs_thread(self) -> bool {
        self == Access::Write
    }
}

/// What a command declares about itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type, JsonSchema)]
pub struct CommandSpec {
    /// The command id: `<namespace>.<area>.<verb>`, snake_case —
    /// `oxplow.thread.mark`, `acme_pr.issue.close`. The namespace
    /// is its owner's (`oxplow` for core and oxplow's own extensions, an
    /// extension's declared `namespace:` otherwise), so two extensions'
    /// areas never collide. (A person reads the command's label, not its
    /// id.)
    pub id: String,
    /// One sentence for `list_commands` and the launcher.
    pub summary: String,
    /// JSON Schema for the input.
    #[specta(type = crate::Json)]
    pub input_schema: Value,
    /// JSON Schema of its result, when its operation declares one: what an
    /// MCP client gets as structured content beside the text.
    #[serde(default)]
    #[specta(type = Option<crate::Json>)]
    pub output_schema: Option<Value>,
    /// A model's tool call inside a durable job may run it: only a
    /// command its extension declared for that, and a job of the same
    /// extension names in its `tools`. Anyone else — a person, an agent, a
    /// page acting for either — may run every command: oxplow puts no wall
    /// between a person and their agent (the agent's harness says what it
    /// may call).
    #[serde(default)]
    pub job: bool,
    pub confirm: Confirm,
    /// What a person is told when it asks, in place of its input and, for a
    /// destructive one, the generic warning: `{{field}}` is that input.
    #[serde(default)]
    pub confirm_says: Option<String>,
    /// The handler returns an inverse, so `commands.undo` can apply it.
    pub undoable: bool,
    pub lifecycle: Lifecycle,
    pub atomicity: Atomicity,
    pub access: Access,
    /// The scopes its handler calls (`sql.read`) and the capabilities, or
    /// their features (`snapshots.contents`), it needs active; unmet, it
    /// isn't offered and doesn't run (`.context/commands.md`).
    pub needs: Vec<String>,
    /// How a person meets it — label, group, where it's offered and how
    /// it runs from there. `None`: it isn't offered to a person by itself
    /// (a step other commands compose, an agent's tool). Boxed: it is
    /// large and most commands have none, and specs are moved and listed
    /// by the hundred.
    #[serde(default)]
    pub ui: Option<Box<CommandUi>>,
    /// The scope operation behind it, when it is one: where it runs (a
    /// window scope's runs in the window) and what it does.
    #[serde(default)]
    pub op: Option<OpRef>,
    /// Top-level input fields its record leaves out — a file's content —
    /// kept as their size (`{ "omitted_bytes": n }`). The reserved `*`
    /// marker omits the entire input, including non-object inputs: the run is still
    /// recorded, the command run log doesn't grow by every file saved.
    #[serde(default)]
    pub unrecorded: Vec<String>,
}

impl CommandSpec {
    /// `input` as its record keeps it: each [`Self::unrecorded`] field
    /// replaced by its size.
    pub fn recorded_input(&self, input: &Value) -> Value {
        if self.unrecorded.iter().any(|field| field == "*") {
            return serde_json::json!({ "omitted_bytes": serialized_input_size(input) });
        }
        let mut out = input.clone();
        if let Some(o) = out.as_object_mut() {
            for field in &self.unrecorded {
                if let Some(v) = o.get_mut(field) {
                    let bytes = match &*v {
                        Value::String(s) => s.len(),
                        other => serialized_input_size(other),
                    };
                    *v = serde_json::json!({ "omitted_bytes": bytes });
                }
            }
        }
        out
    }
}

/// Count private JSON without allocating a serialized payload for the record.
fn serialized_input_size(input: &Value) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Counter(0);
    serde_json::to_writer(&mut count, input).expect("JSON values serialize to a counting writer");
    count.0
}

/// An operation of a scope (`scope: tabs.write`, `op: open`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type, JsonSchema)]
pub struct OpRef {
    pub scope: String,
    pub op: String,
}

/// A command as a person meets it. Agents ignore it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommandUi {
    /// What a person reads: `Pull Changes`, `New Task…`.
    pub label: String,
    /// What search lists it under: `Git`, `Tasks`.
    #[serde(default)]
    pub group: Option<String>,
    /// More words search matches it by.
    #[serde(default)]
    pub keywords: Vec<String>,
    /// The ref kind it acts on (`task`, `request`): offered on that
    /// ref's page and rows. `None`: it needs no ref, and search offers it.
    #[serde(default)]
    pub about: Option<About>,
    /// A column of `about`'s dataset row (the dataset its resource
    /// resolves through) that must be truthy — not null, 0, `""` or false —
    /// for the command to be offered on a ref of that kind: the same rule
    /// as a page action's `when`. A ref whose state fails it isn't offered
    /// the command at all (the daemon answers, `ref_commands`). Needs
    /// `about`; the column is checked against the dataset when the
    /// extensions load. Absent, every ref of the kind is offered it.
    #[serde(default)]
    pub about_when: Option<String>,
    /// A function of the command's `entry:` script that decides, for each
    /// link of `about`'s kind that passes `about.accepts`, whether the
    /// command is offered on it: called with `{ uri, kind, url?, path? }`,
    /// offered when it returns `True`. The logic a pattern can't say (a
    /// URL of a host the extension's settings name). Needs `about`; the
    /// function is checked against the script when the extension loads.
    #[serde(default)]
    pub about_if: Option<String>,
    /// The named action point it joins (`<namespace>/<name>`, declared
    /// by an extension's `action_points:`): the point's page places it,
    /// and it runs with the point's context as its input. Excludes
    /// `about` (an item command). Its `input` binds the context's keys
    /// (`{ parent: "{{context.parent}}" }`, a key the page left out stays
    /// unset); without one the input is the whole context.
    #[serde(default)]
    pub at: Option<String>,
    /// With `at`, at a point that names its item (`item:`): the stores
    /// whose items it acts on (`{ store: <id> | [ids] }`, as `about`'s
    /// `accepts`); the point offers it only for an item of one of them.
    #[serde(default)]
    pub accepts: Option<ItemAccepts>,
    /// The input it runs with. A string that is exactly `{{stream}}`,
    /// `{{thread}}`, `{{uri}}` or `{{uri.id}}` is bound from where it runs;
    /// a binding there's nothing for makes it unavailable there.
    #[serde(default)]
    #[specta(type = Option<crate::Json>)]
    pub input: Option<Value>,
    /// What gathers its input — a page (a tab id, `oxplow:oxplow/page?page=new-task`) or one
    /// of the window's own forms (`new-thread`, `commit`): choosing it
    /// opens that rather than running it.
    #[serde(default)]
    pub form: Option<String>,
    /// The page to open once it ran: a tab id whose `{{result.<field>}}`
    /// takes the result's field (`oxplow:oxplow/dashboard?id={{result.id}}`).
    #[serde(default)]
    pub open_after: Option<String>,
    /// It runs as a background task (a slow call out: pull, push) whose
    /// failure is reported, rather than awaited where it was chosen.
    #[serde(default)]
    pub background: bool,
    /// The key that runs it, as `Ctrl/Cmd+S` / `Ctrl/Cmd+Shift+N`
    /// (`Ctrl/Cmd` is Cmd on macOS, Ctrl elsewhere).
    #[serde(default)]
    pub shortcut: Option<String>,
    /// Its shortcut runs it while the person types in a field too (Save,
    /// Find); otherwise typing keeps it.
    #[serde(default)]
    pub while_typing: bool,
    /// Where the menu bar shows it.
    #[serde(default)]
    pub menu: Option<MenuPlace>,
    /// When it's offered — in search, the menu bar and by its shortcut —
    /// in VS Code's when-clause syntax over the window's context keys
    /// (`crate::when`): `fileShown && pageDirty`, `streamKind == worktree`.
    /// Absent, always.
    #[serde(default)]
    pub when: Option<String>,
}

/// `ui.about`: the resource kind (the short form, a string) or the object
/// form `{ resource, accepts? }` that also filters the items.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type, JsonSchema)]
#[serde(untagged)]
pub enum About {
    Kind(String),
    Item(AboutItem),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AboutItem {
    pub resource: String,
    #[serde(default)]
    pub accepts: Option<ItemAccepts>,
}

impl About {
    /// The resource kind, in either form.
    pub fn resource(&self) -> &str {
        match self {
            Self::Kind(k) => k,
            Self::Item(i) => &i.resource,
        }
    }

    /// The store filter, when the object form gives one.
    pub fn accepts(&self) -> Option<&ItemAccepts> {
        match self {
            Self::Kind(_) => None,
            Self::Item(i) => i.accepts.as_ref(),
        }
    }
}

/// A `ui.about` command's filter on the item it is offered on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemAccepts {
    /// The store ids of the item URI's `store` param it is offered on:
    /// one id or a list; each is an exact id, or a renderer's `accepts`
    /// rule (`present`, `absent`, an anchored id pattern).
    #[serde(default)]
    pub store: Option<StoreFilter>,
    /// About a web link (`about: https` / `http`): the URLs it is offered
    /// on, a pattern over the whole URL in the param-pattern dialect
    /// (anchored `^…$`; Rust and the desktop read it alike).
    #[serde(default)]
    pub url: Option<String>,
    /// About a file or a directory (`oxplow/file`, `oxplow/dir`): the
    /// worktree paths it is offered on, a glob or a list of them
    /// (`**/*.ipynb`; `*` stops at `/`).
    #[serde(default)]
    pub path: Option<StoreFilter>,
}

/// The URL schemes a command may be about (`ui.about: https`) and a page
/// may draw (`for: https`): a web link is named by its scheme.
pub const WEB_SCHEMES: &[&str] = &["https", "http"];

/// Whether `resource` is a web link's scheme ([`WEB_SCHEMES`]).
pub fn is_web_resource(resource: &str) -> bool {
    WEB_SCHEMES.contains(&resource)
}

/// One store id or a list of them (and one glob or a list, for `path`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type, JsonSchema)]
#[serde(untagged)]
pub enum StoreFilter {
    One(String),
    Many(Vec<String>),
}

impl StoreFilter {
    /// The rules, as a list.
    pub fn rules(&self) -> Vec<&str> {
        match self {
            Self::One(s) => vec![s.as_str()],
            Self::Many(v) => v.iter().map(String::as_str).collect(),
        }
    }
}

/// Whether `id` is an action point's id: `<namespace>/<name>`, the name
/// dotted lowercase words (`oxplow/task.new`).
pub fn is_action_point_id(id: &str) -> bool {
    let word = |w: &str| {
        let mut c = w.chars();
        c.next().is_some_and(|c| c.is_ascii_lowercase())
            && c.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    };
    id.split_once('/')
        .is_some_and(|(ns, name)| word(ns) && name.split('.').all(word))
}

/// What a command's `ui.input` binds from where it runs: the stream and
/// thread on screen (their bare ids), and the URI it is about (and that
/// URI's key).
pub const UI_INPUT_BINDINGS: &[&str] = &["stream", "thread", "uri", "uri.id"];

/// The window's own forms: a `ui.form` that isn't a page's ref
/// (`App.tsx` `openForm`). A closed list that only shrinks
/// (`fixtures/window_forms.json` pins it): a form is a page's form, and
/// `commit` already is one.
pub const WINDOW_FORMS: &[&str] = &["new-thread"];

/// The menu bar's menus (`menuBar.ts` `MenuId`).
pub const MENU_BARS: &[&str] = &["file", "edit"];

impl CommandUi {
    /// The input a command at an action point runs with, from the point's
    /// `context`: its `input` with each whole `{{context.<key>}}` string
    /// replaced by that key's value (`{{context.<key>.<param>}}`: a param of the
    /// URI that value is) (an object entry whose key the context
    /// lacks is left out), else the whole context. At a point with an
    /// `item`, `{{uri}}` is the item's URI and `{{uri.<param>}}` one of its
    /// params (`{{uri.id}}`), as an item command's are.
    pub fn point_input(
        &self,
        context: &serde_json::Map<String, Value>,
        item: Option<&crate::uri::OxplowUri>,
    ) -> Value {
        fn bind(
            v: &Value,
            ctx: &serde_json::Map<String, Value>,
            item: Option<&crate::uri::OxplowUri>,
        ) -> Option<Value> {
            match v {
                Value::String(s) => match crate::template::whole_placeholder(s) {
                    Some(p) if p.scope == "context" => match p.name.split_once('.') {
                        // `context.<key>.<param>`: a param of the URI at `key`.
                        Some((key, param)) => {
                            let uri = crate::uri::OxplowUri::parse(ctx.get(key)?.as_str()?).ok()?;
                            uri.params().get(param).map(|v| Value::String(v.clone()))
                        }
                        None => ctx.get(&p.name).cloned(),
                    },
                    Some(p) if p.scope == "uri" => {
                        let item = item?;
                        if p.name.is_empty() {
                            Some(Value::String(item.to_string()))
                        } else {
                            item.params().get(&p.name).map(|v| Value::String(v.clone()))
                        }
                    }
                    _ => Some(v.clone()),
                },
                Value::Array(items) => Some(Value::Array(
                    items.iter().filter_map(|i| bind(i, ctx, item)).collect(),
                )),
                Value::Object(map) => Some(Value::Object(
                    map.iter()
                        .filter_map(|(k, x)| Some((k.clone(), bind(x, ctx, item)?)))
                        .collect(),
                )),
                other => Some(other.clone()),
            }
        }
        match &self.input {
            Some(template) => bind(template, context, item).unwrap_or(Value::Null),
            None => Value::Object(context.clone()),
        }
    }

    /// What's wrong with it, as `(field, message)` — what a window would
    /// otherwise meet only by its not working.
    pub fn problem(&self) -> Option<(String, String)> {
        use crate::template::{placeholders, whole_placeholder};
        let bad = |field: &str, message: String| Some((format!("/ui/{field}"), message));
        if self.label.trim().is_empty() {
            return bad("label", "a `ui.label` says what a person reads".into());
        }
        if let Some(about) = &self.about {
            let kind = about.resource();
            if !is_web_resource(kind) && kind.parse::<crate::uri::ResourceName>().is_err() {
                return bad(
                    "about",
                    format!(
                        "`{kind}` isn't a resource (`<extension>/<name>`) or a web link's scheme \
                         (`https`, `http`)"
                    ),
                );
            }
            if let Some(accepts) = about.accepts() {
                if accepts.url.is_some() && !is_web_resource(kind) {
                    return bad(
                        "about/accepts/url",
                        format!("`url` filters a web link: give it `about: https` (not `{kind}`)"),
                    );
                }
                if let Some(path) = &accepts.path {
                    if !matches!(kind, "oxplow/file" | "oxplow/dir") {
                        return bad(
                            "about/accepts/path",
                            format!(
                                "`path` filters a file or a directory: give it `about: oxplow/file` \
                                 or `oxplow/dir` (not `{kind}`)"
                            ),
                        );
                    }
                    if path.rules().is_empty() {
                        return bad(
                            "about/accepts/path",
                            "`path` names at least one glob".into(),
                        );
                    }
                }
            }
        }
        if let Some(column) = &self.about_when {
            if self.about.is_none() {
                return bad(
                    "about_when",
                    "`about_when` is a column of what the command is about: give it an `about`"
                        .into(),
                );
            }
            let mut chars = column.chars();
            let name = chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !name {
                return bad(
                    "about_when",
                    format!(
                        "`{column}` isn't a column name: name one column of the dataset that is \
                         truthy where the command is offered (no `!`, no expression)"
                    ),
                );
            }
        }
        if let Some(func) = &self.about_if {
            if self.about.is_none() {
                return bad(
                    "about_if",
                    "`about_if` decides on what the command is about: give it an `about`".into(),
                );
            }
            let mut chars = func.chars();
            let name = chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !name {
                return bad(
                    "about_if",
                    format!(
                        "`{func}` isn't a function name: name a function of the command's script"
                    ),
                );
            }
        }
        if let Some(about) = &self.about {
            if about
                .accepts()
                .and_then(|a| a.store.as_ref())
                .is_some_and(|s| s.rules().is_empty())
            {
                return bad(
                    "about/accepts/store",
                    "`store` names at least one store id".into(),
                );
            }
        }
        if let Some(point) = &self.at {
            if !is_action_point_id(point) {
                return bad(
                    "at",
                    format!(
                        "`{point}` isn't an action point (`<extension>/<name>`, as `oxplow/task.new`)"
                    ),
                );
            }
        }
        if let Some(accepts) = &self.accepts {
            if self.about.as_ref().is_some_and(|a| a.accepts().is_some()) {
                return bad(
                    "accepts",
                    "one store filter: a command with an `about` and an `at` takes `about.accepts` \
                     for both; drop `accepts`"
                        .into(),
                );
            }
            if self.at.is_none() {
                return bad(
                    "accepts",
                    "`accepts` filters a point command by its item's store: give it an `at` \
                     (an item command's goes in `about: { resource, accepts }`)"
                        .into(),
                );
            }
            if accepts.store.as_ref().is_some_and(|s| s.rules().is_empty()) {
                return bad(
                    "accepts/store",
                    "`store` names at least one store id".into(),
                );
            }
        }
        if let Some(form) = &self.form {
            if self.input.is_some() {
                return bad(
                    "input",
                    "a command with a `form` gathers its input there — drop `input`".into(),
                );
            }
            let page = crate::uri::OxplowUri::parse(form).is_ok();
            if !page && !WINDOW_FORMS.contains(&form.as_str()) {
                return bad(
                    "form",
                    format!(
                        "`{form}` is neither a page's ref (`oxplow:oxplow/page?page=new-task`) nor one of the \
                         window's forms ({})",
                        WINDOW_FORMS.join(", ")
                    ),
                );
            }
        }
        for s in self
            .input
            .as_ref()
            .map(crate::template::strings)
            .unwrap_or_default()
        {
            let Some(p) = placeholders(s).into_iter().next() else {
                continue;
            };
            let key = p.key();
            if whole_placeholder(s).is_none() {
                return bad(
                    "input",
                    format!("`{s}`: a binding is the whole string (`\"{{{{{key}}}}}\"`)"),
                );
            }
            if p.scope == "context" && !p.name.is_empty() {
                if self.at.is_none() {
                    return bad(
                        "input",
                        format!("`{{{{{key}}}}}` binds an action point's context: give it an `at`"),
                    );
                }
                continue;
            }
            if !UI_INPUT_BINDINGS.contains(&key.as_str()) {
                return bad(
                    "input",
                    format!(
                        "`{{{{{key}}}}}` isn't a binding ({})",
                        UI_INPUT_BINDINGS
                            .iter()
                            .map(|b| format!("`{{{{{b}}}}}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                );
            }
            if p.scope == "uri" && self.about.is_none() && self.at.is_none() {
                return bad(
                    "input",
                    format!(
                        "`{{{{{key}}}}}` binds the URI it is about: give it an `about` (or an `at` \
                         of a point with an `item`)"
                    ),
                );
            }
        }
        if let Some(open) = &self.open_after {
            for p in placeholders(open) {
                if p.scope != "result" || p.name.is_empty() {
                    return bad(
                        "open_after",
                        format!(
                            "`{{{{{}}}}}`: it takes the result's fields (`{{{{result.<field>}}}}`)",
                            p.key()
                        ),
                    );
                }
            }
            // A whole `{{result.<field>}}` is a ref the result names: there
            // is nothing to check until it has run.
            let sample =
                crate::template::splice::<()>(open, |_| Ok("1".into())).unwrap_or_default();
            if whole_placeholder(open).is_none() && crate::uri::AnyUri::parse(&sample).is_err() {
                return bad("open_after", format!("`{open}` isn't a ref to open"));
            }
        }
        if let Some(menu) = &self.menu {
            if !MENU_BARS.contains(&menu.bar.as_str()) {
                return Some((
                    "/ui/menu/bar".into(),
                    format!("`{}` isn't a menu ({})", menu.bar, MENU_BARS.join(", ")),
                ));
            }
        }
        None
    }

    /// The page to open once it ran: `open_after` with each
    /// `{{result.<field>}}` taken from `result`. A field the result lacks
    /// is an error naming it — nothing opens, rather than a page whose id
    /// is empty.
    pub fn open_after_for(&self, result: &Value) -> Result<Option<String>, String> {
        let Some(open) = &self.open_after else {
            return Ok(None);
        };
        crate::template::splice(open, |p| match result.get(&p.name) {
            Some(Value::String(s)) => Ok(s.clone()),
            Some(v) if !v.is_null() => Ok(v.to_string()),
            _ => Err(format!("its result has no `{}` to open", p.name)),
        })
        .map(Some)
    }
}

/// A command's place in the menu bar: which menu, the group it sits in
/// (VS Code's: groups are sorted by name and drawn apart by a separator)
/// and where in the group (lowest first).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MenuPlace {
    /// `file` or `edit`.
    pub bar: String,
    /// Its group (`1_project`, `2_save`); absent, the menu's first.
    #[serde(default)]
    pub group: Option<String>,
    pub order: u32,
}

/// The namespace oxplow's own commands are under: core's and its shipped
/// extensions' (`oxplow-bundled`, …) alike, so a command moving between
/// them keeps its id.
pub const OXPLOW_NAMESPACE: &str = "oxplow";

/// The namespace of a command id — its first segment.
pub fn namespace_of(id: &str) -> &str {
    id.split('.').next().unwrap_or_default()
}

impl CommandSpec {
    /// A command id is `<namespace>.<area>.<verb>`: exactly three
    /// snake_case segments.
    pub fn validate_id(id: &str) -> Result<(), DomainError> {
        let three = id.split('.').count() == 3;
        if three && validate_type_name(id).is_ok() {
            return Ok(());
        }
        Err(DomainError::Invalid(format!(
            "command id `{id}` must be `<namespace>.<area>.<verb>` in snake_case \
             (e.g. `oxplow.thread.mark`)"
        )))
    }
}

/// Who is running a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Actor {
    Human,
    Agent {
        /// The agent session acting, when it came through one — over MCP,
        /// the session whose bearer the request carried. Two sessions on
        /// one thread are two actors.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<AgentSessionId>,
        /// The agent's thread: its session's, over MCP.
        thread_id: Option<ThreadId>,
        stream_id: Option<StreamId>,
    },
    /// A page acting for whoever pressed one of its actions (its
    /// `<extension>/<page>`, `#<node>` for a node's).
    Page {
        page_id: String,
        on_behalf_of: Box<Actor>,
    },
    /// An extension's custom component acting for whoever uses it (its
    /// `invoke`, `querySql`), wherever it is shown:
    /// what acts is the component a person approved when its extension
    /// was deployed. A page's invoker class.
    Component {
        /// `<extension>/<component id>`.
        component: String,
        on_behalf_of: Box<Actor>,
    },
    System,
    /// An extension's effect reacting to an event (`effects:`, P8.D8):
    /// an agent's rights and gates, for the thread and stream the event
    /// happened in (an open thread for a write, its own stream's VCS), and never a
    /// confirmation — a command that asks becomes a proposal for a person.
    Effect {
        /// `<extension>/<effect id>`.
        effect: String,
        /// The triggering event's thread, when it has one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<ThreadId>,
        /// The triggering event's stream, when it has one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stream_id: Option<StreamId>,
    },
    /// A host-dispatched extension job. Generic command admission denies
    /// this invoker; identity is derived only from a validated host token.
    Job {
        job_id: String,
        attempt: u32,
        fence: u64,
        thread_id: Option<ThreadId>,
        stream_id: Option<StreamId>,
    },
}

impl Actor {
    /// Build the attribution actor for a host-owned job execution.
    /// This does not grant generic command access or confirmation authority.
    pub fn job(
        identity: &crate::job_run_context::JobExecutionIdentity,
        thread_id: Option<ThreadId>,
        stream_id: Option<StreamId>,
    ) -> Actor {
        let token = identity.attempt_fence();
        Actor::Job {
            job_id: identity.job_id().as_str().to_owned(),
            attempt: token.attempt,
            fence: token.fence,
            thread_id,
            stream_id,
        }
    }

    pub fn kind(&self) -> ActorKind {
        match self {
            Actor::Human => ActorKind::Human,
            Actor::Agent { .. } => ActorKind::Agent,
            Actor::Page { .. } => ActorKind::Page,
            Actor::Component { .. } => ActorKind::Component,
            Actor::System => ActorKind::System,
            Actor::Effect { .. } => ActorKind::Effect,
            Actor::Job { .. } => ActorKind::Job,
        }
    }

    /// Whether this actor may confirm a run that asks: a person, directly
    /// or through a page they used. An agent, an effect and oxplow itself
    /// never can.
    pub fn may_confirm(&self) -> bool {
        match self {
            Actor::Human => true,
            Actor::Page { on_behalf_of, .. } | Actor::Component { on_behalf_of, .. } => {
                on_behalf_of.may_confirm()
            }
            Actor::Agent { .. } | Actor::System | Actor::Effect { .. } | Actor::Job { .. } => false,
        }
    }

    /// Whether a run of this actor's that asks is kept as a proposal for
    /// a person (an agent's, an effect's) rather than asking it directly.
    pub fn proposes(&self) -> bool {
        match self {
            Actor::Agent { .. } | Actor::Effect { .. } => true,
            Actor::Page { on_behalf_of, .. } | Actor::Component { on_behalf_of, .. } => {
                on_behalf_of.proposes()
            }
            Actor::Human | Actor::System | Actor::Job { .. } => false,
        }
    }

    /// An agent, or a page acting for one (at any depth). Agent-only
    /// rules — the agent policy, "can never confirm" — apply to both.
    pub fn is_agent_driven(&self) -> bool {
        match self {
            Actor::Agent { .. } => true,
            Actor::Page { on_behalf_of, .. } | Actor::Component { on_behalf_of, .. } => {
                on_behalf_of.is_agent_driven()
            }
            Actor::Human | Actor::System | Actor::Effect { .. } | Actor::Job { .. } => false,
        }
    }

    /// The thread an agent's gates apply to, for an actor that has them:
    /// an agent (or a page acting for one) its own, an effect its event's.
    /// `None` for a person or oxplow itself.
    pub fn gated_thread(&self) -> Option<Option<ThreadId>> {
        match self {
            Actor::Effect { thread_id, .. } => Some(*thread_id),
            Actor::Job { thread_id, .. } => Some(*thread_id),
            Actor::Page { on_behalf_of, .. } | Actor::Component { on_behalf_of, .. } => {
                on_behalf_of.gated_thread()
            }
            other => other.agent_thread(),
        }
    }

    /// An effect whose event carries no thread (a project-level fact: a
    /// contribution's health, a config change). A write needs an open
    /// thread because it changes that thread's worktree; this one acts for
    /// no thread and writes into no worktree, so that rule doesn't apply to
    /// it. Its approval and its confirmation still
    /// do.
    pub fn is_anchorless_effect(&self) -> bool {
        matches!(
            self,
            Actor::Effect {
                thread_id: None,
                ..
            }
        )
    }

    /// Whether this actor works only in its own stream (VCS commands): an
    /// agent (or a page acting for one), or an effect, in its event's.
    pub fn confined_to_own_stream(&self) -> bool {
        match self {
            Actor::Page { on_behalf_of, .. } | Actor::Component { on_behalf_of, .. } => {
                on_behalf_of.confined_to_own_stream()
            }
            _ => self.is_agent_driven() || matches!(self, Actor::Effect { .. } | Actor::Job { .. }),
        }
    }

    /// The agent behind this actor, if any (see [`Self::is_agent_driven`]).
    pub fn agent_thread(&self) -> Option<Option<ThreadId>> {
        match self {
            Actor::Agent { thread_id, .. } => Some(*thread_id),
            Actor::Page { on_behalf_of, .. } | Actor::Component { on_behalf_of, .. } => {
                on_behalf_of.agent_thread()
            }
            Actor::Human | Actor::System | Actor::Effect { .. } | Actor::Job { .. } => None,
        }
    }

    /// Who pressed a page or a component acting: its `on_behalf_of`. None
    /// for any other actor.
    pub fn presser(&self) -> Option<&Actor> {
        match self {
            Actor::Page { on_behalf_of, .. } | Actor::Component { on_behalf_of, .. } => {
                Some(on_behalf_of)
            }
            _ => None,
        }
    }

    pub fn invoker(&self) -> Invoker {
        match self {
            Actor::Human | Actor::System => Invoker::Human,
            Actor::Agent { .. } | Actor::Effect { .. } => Invoker::Agent,
            Actor::Page { on_behalf_of, .. } | Actor::Component { on_behalf_of, .. }
                if on_behalf_of.invoker() == Invoker::Job =>
            {
                Invoker::Job
            }
            Actor::Page { .. } | Actor::Component { .. } => Invoker::Page,
            Actor::Job { .. } => Invoker::Job,
        }
    }

    /// The `source` an event or command run row records: `human`, `agent:thr3`,
    /// `oxplow:oxplow/page?page=acme/blocked`, `system`, `effect:acme/notify`.
    pub fn source(&self) -> String {
        match self {
            Actor::Human => "human".into(),
            Actor::Agent {
                thread_id: Some(t), ..
            } => format!("agent:{t}"),
            Actor::Agent {
                thread_id: None, ..
            } => "agent".into(),
            // Its page, by its URI; a node's id (`#<node>`) is in `actor_id`.
            Actor::Page { page_id, .. } => {
                let page = page_id.split_once('#').map_or(page_id.as_str(), |(p, _)| p);
                crate::uri::build::page_uri(page, &[])
            }
            // It is its contribution, by its ref.
            Actor::Component { component, .. } => {
                let (namespace, id) = component.split_once('/').unwrap_or(("", component));
                crate::contribution::ContributionId::new(
                    namespace,
                    crate::contribution::ContributionKind::CustomComponent,
                    id,
                )
                .reference()
                .to_string()
            }
            Actor::System => "system".into(),
            Actor::Effect { effect, .. } => crate::uri::build::effect_source(effect),
            // The run, by its ref; its attempt and fence are on the run's row.
            Actor::Job { job_id, .. } => crate::uri::build::job_run_uri(job_id),
        }
    }

    /// The id part of `source`, for the command run's `actor_id`.
    pub fn id(&self) -> Option<String> {
        match self {
            Actor::Agent {
                thread_id: Some(t), ..
            } => Some(t.to_string()),
            Actor::Page { page_id, .. } => Some(page_id.clone()),
            Actor::Component { component, .. } => Some(component.clone()),
            Actor::Effect { effect, .. } => Some(effect.clone()),
            Actor::Job {
                job_id,
                attempt,
                fence,
                ..
            } => Some(format!("{job_id}:{attempt}:{fence}")),
            _ => None,
        }
    }

    pub fn thread_id(&self) -> Option<ThreadId> {
        match self {
            Actor::Agent { thread_id, .. }
            | Actor::Effect { thread_id, .. }
            | Actor::Job { thread_id, .. } => *thread_id,
            Actor::Page { on_behalf_of, .. } | Actor::Component { on_behalf_of, .. } => {
                on_behalf_of.thread_id()
            }
            _ => None,
        }
    }

    /// The agent's stream, when the transport carried it (through a page
    /// chain too, like [`Self::thread_id`]).
    pub fn stream_id(&self) -> Option<StreamId> {
        match self {
            Actor::Agent { stream_id, .. }
            | Actor::Effect { stream_id, .. }
            | Actor::Job { stream_id, .. } => *stream_id,
            Actor::Page { on_behalf_of, .. } | Actor::Component { on_behalf_of, .. } => {
                on_behalf_of.stream_id()
            }
            _ => None,
        }
    }

    /// The agent session acting (through a page chain too, like
    /// [`Self::thread_id`]).
    pub fn session_id(&self) -> Option<AgentSessionId> {
        match self {
            Actor::Agent { session_id, .. } => *session_id,
            Actor::Page { on_behalf_of, .. } | Actor::Component { on_behalf_of, .. } => {
                on_behalf_of.session_id()
            }
            _ => None,
        }
    }

    /// This actor with the agent behind it (directly or through a page)
    /// in `stream`, which its transport didn't carry. Anyone else is
    /// unchanged.
    pub fn in_stream(&self, stream: StreamId) -> Actor {
        match self {
            Actor::Agent {
                session_id,
                thread_id,
                ..
            } => Actor::Agent {
                session_id: *session_id,
                thread_id: *thread_id,
                stream_id: Some(stream),
            },
            Actor::Page {
                page_id,
                on_behalf_of,
            } => Actor::Page {
                page_id: page_id.clone(),
                on_behalf_of: Box::new(on_behalf_of.in_stream(stream)),
            },
            Actor::Component {
                component,
                on_behalf_of,
            } => Actor::Component {
                component: component.clone(),
                on_behalf_of: Box::new(on_behalf_of.in_stream(stream)),
            },
            other => other.clone(),
        }
    }

    /// The anchors every event this actor causes carries.
    pub fn anchors(&self) -> crate::events::Anchors {
        crate::events::Anchors {
            thread_id: self.thread_id(),
            stream_id: self.stream_id(),
            agent_session_id: self.session_id(),
            ..crate::events::Anchors::default()
        }
    }
}

/// A command by name with its input — what an inverse is, and what
/// `run_command` receives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CommandCall {
    pub name: String,
    #[specta(type = crate::Json)]
    pub input: Value,
}

/// What a confirmation prompt shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Preview {
    pub command: String,
    pub summary: String,
    pub input: Value,
    pub destructive: bool,
    /// What the person is asked about beyond the command and its input,
    /// one line each: the permissions a deploy adds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>,
}

/// A completed run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CommandOutcome {
    #[specta(type = crate::Json)]
    pub result: Value,
    /// The `command_run` row; `None` for a `Read` command.
    #[specta(type = Option<crate::JsNumber>)]
    pub command_run_id: Option<i64>,
    /// The `command.executed` event; `None` for a `Read` command.
    pub event_id: Option<EventId>,
    /// Present when the command is undoable: `commands.undo(command_run_id)`
    /// runs it.
    pub inverse: Option<CommandCall>,
}

/// Why a run did not complete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CommandError {
    /// No command of that name (for this actor's view).
    Unknown { name: String },
    /// The input failed the schema; `field` is the JSON pointer when known.
    Invalid {
        field: Option<String>,
        message: String,
    },
    /// The invoker or the agent policy refused it.
    Denied { reason: String },
    /// A person has to confirm first. Nothing was written. Boxed so the
    /// error stays small on the hot `Result` paths.
    NeedsConfirmation { preview: Box<Preview> },
    /// An agent's run needed a person's confirmation, so it was kept as a
    /// proposal (its id, `proposal`) for a person to approve or decline.
    /// Nothing ran; nothing else was written.
    Proposed {
        proposal: i64,
        preview: Box<Preview>,
        /// The ids of the pending proposals of the same call it replaced.
        supersedes: Vec<i64>,
    },
    /// The handler failed.
    Failed { message: String },
    /// The system outside oxplow it reached couldn't answer just now — it
    /// erred, timed out, or asked to wait (`retry_after_ms`): the one
    /// failure worth sending again by itself. Whatever else fails
    /// is `Failed` and waits for a person.
    Unavailable {
        message: String,
        retry_after_ms: Option<u64>,
    },
    /// The database stayed busy through the run's retries, or its disk is
    /// full; nothing was written. Worth retrying.
    Busy { message: String },
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CommandError::Unknown { name } => write!(f, "unknown command `{name}`"),
            CommandError::Invalid {
                field: Some(p),
                message,
            } => write!(f, "invalid input at `{p}`: {message}"),
            CommandError::Invalid {
                field: None,
                message,
            } => write!(f, "invalid input: {message}"),
            CommandError::Denied { reason } => write!(f, "denied: {reason}"),
            CommandError::NeedsConfirmation { preview } => {
                write!(f, "`{}` needs confirmation", preview.command)?;
                if !preview.details.is_empty() {
                    write!(f, ": {}", preview.details.join("; "))?;
                }
                Ok(())
            }
            CommandError::Proposed {
                proposal,
                preview,
                supersedes,
            } => {
                write!(
                    f,
                    "`{}` needs a person's approval; it is recorded as proposal {proposal}",
                    preview.command
                )?;
                if !preview.details.is_empty() {
                    write!(f, " ({})", preview.details.join("; "))?;
                }
                if !supersedes.is_empty() {
                    let ids: Vec<String> = supersedes.iter().map(i64::to_string).collect();
                    write!(f, " (replaces proposals {})", ids.join(", "))?;
                }
                Ok(())
            }
            CommandError::Failed { message } => write!(f, "command failed: {message}"),
            CommandError::Unavailable { message, .. } => {
                write!(f, "command failed: {message}")
            }
            // What the person reads: not the database's own words (those are
            // in `message`, for the log).
            CommandError::Busy { .. } => write!(
                f,
                "oxplow couldn't save just now: it is busy saving its own data in the background, or the disk is full. This was not done and nothing was changed. Try again in a moment; if it still fails, check that the disk has free space."
            ),
        }
    }
}

impl std::error::Error for CommandError {}

impl From<DomainError> for CommandError {
    fn from(e: DomainError) -> Self {
        match e {
            DomainError::Invalid(m) => CommandError::Invalid {
                field: None,
                message: m,
            },
            DomainError::Busy(m) => CommandError::Busy { message: m },
            other => CommandError::Failed {
                message: other.to_string(),
            },
        }
    }
}

/// A compiled input schema. Wraps the validator so the bus needs no
/// schema-library dependency of its own.
pub struct InputValidator {
    validator: jsonschema::Validator,
    schema: Value,
}

impl InputValidator {
    pub fn compile(schema: &Value) -> Result<Self, DomainError> {
        let validator = jsonschema::validator_for(schema)
            .map_err(|e| DomainError::Invariant(format!("input schema: {e}")))?;
        Ok(Self {
            validator,
            schema: schema.clone(),
        })
    }

    /// The first violation, as `Invalid { field: <JSON pointer>, … }`,
    /// saying what the schema accepts there (the object's fields, or the
    /// value's choices and what its field is for) and quoting the
    /// schema's example input, so the caller can fix it in one more call.
    pub fn check(&self, input: &Value) -> Result<(), CommandError> {
        use jsonschema::error::ValidationErrorKind as Kind;
        match self.validator.iter_errors(input).next() {
            None => Ok(()),
            Some(err) => {
                let path = err.instance_path().to_string();
                let at = schema_at(&self.schema, &path);
                let accepted = match err.kind() {
                    Kind::AdditionalProperties { .. } | Kind::Required { .. } => {
                        at.and_then(|s| accepted_fields(&self.schema, s))
                    }
                    Kind::AnyOf { .. }
                    | Kind::OneOfNotValid { .. }
                    | Kind::Enum { .. }
                    | Kind::Constant { .. } => at
                        .and_then(|s| accepted_values(&self.schema, s))
                        .map(|values| match field_description(&self.schema, &path) {
                            Some(about) => format!("{values}. {about}"),
                            None => values,
                        }),
                    _ => None,
                };
                let mut message = match accepted {
                    Some(a) => format!("{err}. {a}"),
                    None => err.to_string(),
                };
                if let Some(example) = self.example() {
                    message.push_str(&format!(". Example input: {example}"));
                }
                Err(CommandError::Invalid {
                    field: if path.is_empty() { None } else { Some(path) },
                    message,
                })
            }
        }
    }

    /// The schema's first `examples` entry: a whole input that fits.
    pub fn example(&self) -> Option<&Value> {
        schema_example(&self.schema)
    }
}

/// A schema's first `examples` entry (JSON Schema's own keyword): the
/// example input a command declares beside its schema.
pub fn schema_example(schema: &Value) -> Option<&Value> {
    schema.get("examples")?.as_array()?.first()
}

/// "`field`: <its description>" for the field at `instance`, when its
/// schema (or the property naming it) has one.
fn field_description(root: &Value, instance: &str) -> Option<String> {
    let name = instance.rsplit('/').next().filter(|n| !n.is_empty())?;
    let parent = schema_at(root, &instance[..instance.len() - name.len() - 1])?;
    let property = parent.get("properties")?.get(name)?;
    let description = property
        .get("description")
        .or_else(|| resolved(root, property).get("description"))?
        .as_str()?;
    Some(format!("`{name}`: {description}"))
}

/// `node` with its `$ref`s followed, and an optional field's `T | null`
/// (`anyOf` with one non-null branch) narrowed to `T`.
fn resolved<'a>(root: &'a Value, mut node: &'a Value) -> &'a Value {
    for _ in 0..16 {
        if let Some(r) = node.get("$ref").and_then(Value::as_str) {
            match r.strip_prefix('#').and_then(|p| root.pointer(p)) {
                Some(next) => node = next,
                None => return node,
            }
            continue;
        }
        let branches = node
            .get("anyOf")
            .or_else(|| node.get("oneOf"))
            .and_then(Value::as_array);
        let non_null: Vec<&Value> = branches
            .into_iter()
            .flatten()
            .filter(|b| b.get("type").and_then(Value::as_str) != Some("null"))
            .collect();
        match non_null.as_slice() {
            [only] if branches.is_some_and(|b| b.len() > 1) => node = only,
            _ => return node,
        }
    }
    node
}

/// The subschema describing the value at `instance` (a JSON pointer) in
/// `root`, through `properties` and `items`.
fn schema_at<'a>(root: &'a Value, instance: &str) -> Option<&'a Value> {
    let mut node = resolved(root, root);
    for token in instance.split('/').skip(1) {
        let token = token.replace("~1", "/").replace("~0", "~");
        node = match node.get("properties").and_then(|p| p.get(&token)) {
            Some(prop) => prop,
            None => node.get("items")?,
        };
        node = resolved(root, node);
    }
    Some(node)
}

/// "Accepted: a (required), b, c" for an object schema: the required
/// fields first.
fn accepted_fields(root: &Value, node: &Value) -> Option<String> {
    let node = resolved(root, node);
    let props = node.get("properties")?.as_object()?;
    let required: Vec<&str> = node
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let fields: Vec<String> = required
        .iter()
        .filter(|k| props.contains_key(**k))
        .map(|k| format!("{k} (required)"))
        .chain(
            props
                .keys()
                .filter(|k| !required.contains(&k.as_str()))
                .cloned(),
        )
        .collect();
    Some(format!("Accepted: {}", fields.join(", ")))
}

/// "Expected one of: …" for a schema that is a choice of literal values
/// (`enum`, `const`, or branches of them).
fn accepted_values(root: &Value, node: &Value) -> Option<String> {
    fn collect(root: &Value, node: &Value, out: &mut Vec<String>) {
        let node = resolved(root, node);
        if let Some(values) = node.get("enum").and_then(Value::as_array) {
            out.extend(values.iter().map(Value::to_string));
        }
        if let Some(value) = node.get("const") {
            out.push(value.to_string());
        }
        for key in ["anyOf", "oneOf"] {
            for branch in node
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                collect(root, branch, out);
            }
        }
    }
    let mut values = Vec::new();
    collect(root, node, &mut values);
    values.dedup();
    (!values.is_empty()).then(|| format!("Expected one of: {}", values.join(", ")))
}

#[cfg(test)]
mod tests {
    /// A command that finds the database busy says so in plain words, with no
    /// SQL in them.
    #[test]
    fn a_busy_command_says_what_is_busy_in_plain_words() {
        let said = CommandError::Busy {
            message: "sql: database is locked".into(),
        }
        .to_string();
        assert!(said.contains("busy"), "{said}");
        assert!(said.contains("nothing was changed"), "{said}");
        assert!(!said.contains("sql"), "{said}");
        assert!(!said.contains("locked"), "{said}");
        // A full disk is the same error, and waiting doesn't end it.
        assert!(said.contains("free space"), "{said}");
    }

    /// The window's own forms only shrink: a new form is a page's form, not
    /// code in the window. A name missing from the golden is a new window
    /// form; a golden name missing from the list is one that left — take it
    /// out of the golden too.
    #[test]
    fn the_window_forms_only_shrink() {
        let golden: Vec<String> =
            serde_json::from_str(include_str!("../fixtures/window_forms.json"))
                .expect("the golden is a JSON list");
        let added: Vec<&&str> = WINDOW_FORMS
            .iter()
            .filter(|f| !golden.iter().any(|g| g == **f))
            .collect();
        assert!(
            added.is_empty(),
            "new window forms {added:?}: make it a page's form"
        );
        let left: Vec<&String> = golden
            .iter()
            .filter(|g| !WINDOW_FORMS.contains(&g.as_str()))
            .collect();
        assert!(
            left.is_empty(),
            "left the list: {left:?} — remove it from the golden"
        );
    }

    use super::*;
    use serde_json::json;

    fn ui(v: Value) -> CommandUi {
        serde_json::from_value(v).unwrap()
    }

    /// A command about web links (`about: https`) or about files and
    /// directories narrows them by the URL (`accepts.url`, a pattern) or
    /// the path (`accepts.path`, globs); each filter only where it can hold.
    #[test]
    fn a_link_command_filters_by_url_or_path_where_one_is() {
        for good in [
            json!({ "label": "Open PR", "about": "https" }),
            json!({ "label": "Open PR", "about": { "resource": "https", "accepts": { "url": "^https://github[.]com/[A-Za-z0-9/_-]+$" } } }),
            json!({ "label": "Jupyter", "about": { "resource": "oxplow/file", "accepts": { "path": "**/*.ipynb" } } }),
            json!({ "label": "Here", "about": { "resource": "oxplow/dir", "accepts": { "path": ["src/**", "lib"] } } }),
        ] {
            assert_eq!(ui(good.clone()).problem(), None, "{good}");
        }
        for (bad, field, says) in [
            (
                json!({ "label": "X", "about": { "resource": "oxplow/file", "accepts": { "url": "^x$" } } }),
                "/ui/about/accepts/url",
                "web link",
            ),
            (
                json!({ "label": "X", "about": { "resource": "https", "accepts": { "path": "*.md" } } }),
                "/ui/about/accepts/path",
                "file or a directory",
            ),
            (
                json!({ "label": "X", "about": { "resource": "oxplow/file", "accepts": { "path": [] } } }),
                "/ui/about/accepts/path",
                "at least one",
            ),
            (
                json!({ "label": "X", "about": "ftp" }),
                "/ui/about",
                "isn't a resource",
            ),
        ] {
            let (f, message) = ui(bad.clone()).problem().expect("refused");
            assert_eq!(f, field, "{bad}");
            assert!(message.contains(says), "{bad}: {message}");
        }
    }

    /// `about_if` names a function of the command's script that decides,
    /// per link, whether it is offered: it needs an `about`, and is a name.
    #[test]
    fn about_if_is_a_function_name_with_an_about() {
        assert_eq!(
            ui(json!({ "label": "PR", "about": "https", "about_if": "is_pr" })).problem(),
            None
        );
        let (field, message) = ui(json!({ "label": "PR", "about_if": "is_pr" }))
            .problem()
            .expect("no about");
        assert_eq!(field, "/ui/about_if");
        assert!(message.contains("`about`"), "{message}");
        let (field, _) = ui(json!({ "label": "PR", "about": "https", "about_if": "is pr()" }))
            .problem()
            .expect("not a name");
        assert_eq!(field, "/ui/about_if");
    }

    /// What a window would meet only by its not working is refused when
    /// the command registers, naming the field: a binding that isn't one,
    /// a ref binding with no `about`, a placeholder inside text, a form
    /// that isn't a page or one of the window's, an `open_after` that
    /// takes anything but the result's fields or isn't a ref, a menu that
    /// isn't the menu bar's.
    #[test]
    fn a_command_ui_is_checked_where_it_is_declared() {
        for good in [
            json!({ "label": "New", "input": { "thread": "{{thread}}", "n": 1 } }),
            json!({ "label": "Finish", "about": "oxplow/task", "input": { "uri": "{{uri}}", "id": "{{uri.id}}" } }),
            json!({ "label": "New Task…", "form": "oxplow:oxplow/page?page=new-task" }),
            json!({ "label": "New Thread…", "form": "new-thread" }),
            json!({ "label": "New", "open_after": "oxplow:oxplow/dashboard?id={{result.id}}" }),
            json!({ "label": "New", "open_after": "oxplow:oxplow/agent_session?id={{result.id}}" }),
            // A result field that is itself the ref to open.
            json!({ "label": "New", "open_after": "{{result.page}}" }),
            json!({ "label": "Save", "menu": { "bar": "file", "order": 1 } }),
            json!({ "label": "Reopen", "about": "oxplow/agent_session", "about_when": "reopenable" }),
        ] {
            assert_eq!(ui(good.clone()).problem(), None, "{good}");
        }
        for (bad, field, says) in [
            (json!({ "label": " " }), "/ui/label", "what a person reads"),
            (
                json!({ "label": "X", "input": { "t": "{{tread}}" } }),
                "/ui/input",
                "`{{tread}}`",
            ),
            (
                json!({ "label": "X", "input": { "r": "{{uri}}" } }),
                "/ui/input",
                "`about`",
            ),
            (
                json!({ "label": "X", "input": { "t": "on {{thread}}" } }),
                "/ui/input",
                "the whole string",
            ),
            (
                json!({ "label": "X", "form": "oxplow:oxplow/page?page=new-task", "input": { "a": 1 } }),
                "/ui/input",
                "`form`",
            ),
            (
                json!({ "label": "X", "form": "new-task" }),
                "/ui/form",
                "(new-thread)",
            ),
            (
                json!({ "label": "X", "about": "Task" }),
                "/ui/about",
                "isn't a resource",
            ),
            (
                json!({ "label": "X", "about_when": "reopenable" }),
                "/ui/about_when",
                "`about`",
            ),
            (
                json!({ "label": "X", "about": "oxplow/agent_session", "about_when": "!closed" }),
                "/ui/about_when",
                "a column",
            ),
            (
                json!({ "label": "X", "open_after": "oxplow:oxplow/page?id={{row.id}}&page=x" }),
                "/ui/open_after",
                "{{result.",
            ),
            (
                json!({ "label": "X", "open_after": "nowhere" }),
                "/ui/open_after",
                "a ref",
            ),
            (
                json!({ "label": "X", "menu": { "bar": "view", "order": 1 } }),
                "/ui/menu/bar",
                "file, edit",
            ),
        ] {
            let (f, message) = ui(bad.clone()).problem().expect("refused");
            assert_eq!(f, field, "{bad}");
            assert!(message.contains(says), "{bad}: {message}");
        }
    }

    /// `ui.at` joins an action point (its input binds `{{context.<key>}}`)
    /// and `ui.about` takes the object form with a store filter; each is
    /// checked where it is declared.
    #[test]
    fn at_and_about_accepts_are_checked_where_declared() {
        for good in [
            json!({ "label": "New Task", "at": "oxplow/task.new" }),
            json!({ "label": "New Task", "at": "oxplow/task.new", "input": { "parent": "{{context.parent}}", "n": 1 } }),
            json!({ "label": "New Task", "at": "oxplow/task.new", "form": "oxplow:oxplow/page?page=new-task" }),
            json!({ "label": "Fix", "about": { "resource": "oxplow/task" } }),
            json!({ "label": "Move", "at": "oxplow/task.move", "about": { "resource": "oxplow/task", "accepts": { "store": "oxtask" } } }),
            json!({ "label": "Move", "at": "oxplow/task.move", "about": "oxplow/task", "accepts": { "store": "oxtask" } }),
            json!({ "label": "Fix", "about": { "resource": "oxplow/task", "accepts": { "store": "oxtask" } } }),
            json!({ "label": "Fix", "about": { "resource": "oxplow/task", "accepts": { "store": ["a", "b"] } } }),
        ] {
            assert_eq!(ui(good.clone()).problem(), None, "{good}");
        }
        for (bad, field, says) in [
            (
                json!({ "label": "X", "at": "task.new" }),
                "/ui/at",
                "action point",
            ),
            (
                json!({ "label": "X", "at": "oxplow/Task New" }),
                "/ui/at",
                "action point",
            ),
            (
                json!({ "label": "X", "at": "oxplow/task.new", "about": { "resource": "oxplow/task", "accepts": { "store": "a" } }, "accepts": { "store": "a" } }),
                "/ui/accepts",
                "one store filter",
            ),
            (
                json!({ "label": "X", "input": { "p": "{{context.parent}}" } }),
                "/ui/input",
                "`at`",
            ),
            (
                json!({ "label": "X", "input": { "p": "{{uri}}" } }),
                "/ui/input",
                "`about`",
            ),
            (
                json!({ "label": "X", "about": { "resource": "oxplow/task", "accepts": { "store": [] } } }),
                "/ui/about/accepts/store",
                "at least one",
            ),
            (
                json!({ "label": "X", "about": { "resource": "Task" } }),
                "/ui/about",
                "isn't a resource",
            ),
        ] {
            let (f, message) = ui(bad.clone()).problem().expect("refused");
            assert_eq!(f, field, "{bad}");
            assert!(message.contains(says), "{bad}: {message}");
        }
    }

    /// A point command's input binds the context's keys; a key the page
    /// left out stays unset.
    #[test]
    fn a_point_commands_input_binds_the_context() {
        let u = ui(
            json!({ "label": "N", "at": "oxplow/task.new", "input": { "parent": "{{context.parent}}", "thread": "{{context.thread_id}}", "k": 1 } }),
        );
        let ctx = json!({ "thread_id": 3 });
        assert_eq!(
            u.point_input(ctx.as_object().unwrap(), None),
            json!({ "thread": 3, "k": 1 })
        );
        let plain = ui(json!({ "label": "N", "at": "oxplow/task.new" }));
        assert_eq!(plain.point_input(ctx.as_object().unwrap(), None), ctx);
    }

    /// At a point with an item, `{{uri}}` and `{{uri.<param>}}` bind the
    /// item's URI and one of its params; without an item they leave the
    /// key out.
    #[test]
    fn a_point_commands_input_binds_its_items_uri() {
        let u = ui(
            json!({ "label": "M", "at": "oxplow/task.move", "input": { "id": "{{uri.id}}", "whole": "{{uri}}", "stage": "{{context.stage}}" } }),
        );
        assert_eq!(u.problem(), None);
        let ctx = json!({ "stage": "done" });
        let item = crate::uri::OxplowUri::parse("oxplow:oxplow/task?id=tsk7&store=oxtask").unwrap();
        assert_eq!(
            u.point_input(ctx.as_object().unwrap(), Some(&item)),
            json!({ "id": "tsk7", "whole": item.to_string(), "stage": "done" })
        );
        assert_eq!(
            u.point_input(ctx.as_object().unwrap(), None),
            json!({ "stage": "done" })
        );
    }

    /// A context value that is a URI binds one of its params as
    /// `{{context.<key>.<param>}}` (a parent task's URI, its store's id); a
    /// value that isn't a URI, or lacks the param, leaves the key out.
    #[test]
    fn a_context_uri_binds_one_of_its_params() {
        let u = ui(
            json!({ "label": "E", "at": "oxplow/task.edit", "input": { "parent": "{{context.parent.id}}", "whole": "{{context.parent}}" } }),
        );
        let ctx = json!({ "parent": "oxplow:oxplow/task?id=tsk3&provider=oxtask" });
        assert_eq!(
            u.point_input(ctx.as_object().unwrap(), None),
            json!({ "parent": "tsk3", "whole": "oxplow:oxplow/task?id=tsk3&provider=oxtask" })
        );
        let bad = json!({ "parent": "tsk3" });
        assert_eq!(
            u.point_input(bad.as_object().unwrap(), None),
            json!({ "whole": "tsk3" })
        );
    }

    /// `open_after` is bound from the run's result by the same tokenizer;
    /// a field the result lacks opens nothing, rather than a page whose
    /// id is empty.
    #[test]
    fn open_after_is_bound_from_the_result() {
        let u =
            ui(json!({ "label": "New", "open_after": "oxplow:oxplow/dashboard?id={{result.id}}" }));
        assert_eq!(
            u.open_after_for(&json!({ "id": 7 })),
            Ok(Some("oxplow:oxplow/dashboard?id=7".to_string()))
        );
        let err = u.open_after_for(&json!({})).unwrap_err();
        assert!(err.contains("`id`"), "{err}");
        assert_eq!(
            ui(json!({ "label": "New" })).open_after_for(&json!({})),
            Ok(None)
        );
        let whole = ui(json!({ "label": "New", "open_after": "{{result.page}}" }));
        assert_eq!(
            whole.open_after_for(&json!({ "page": "oxplow:oxplow/knowledge?id=lib&store=oxwiki" })),
            Ok(Some(
                "oxplow:oxplow/knowledge?id=lib&store=oxwiki".to_string()
            ))
        );
    }

    /// A view runs as a read does; a record is recorded but open to any
    /// thread; only a write needs an open thread.
    #[test]
    fn what_each_access_asks_of_a_run() {
        let all = [Access::View, Access::Read, Access::Record, Access::Write];
        let reads: Vec<bool> = all.iter().map(|a| a.reads_only()).collect();
        assert_eq!(reads, [true, true, false, false]);
        let records: Vec<bool> = all.iter().map(|a| a.records()).collect();
        assert_eq!(records, [false, false, true, true]);
        let thread: Vec<bool> = all.iter().map(|a| a.needs_thread()).collect();
        assert_eq!(thread, [false, false, false, true]);
        let mut sorted = all;
        sorted.sort();
        assert_eq!(sorted, all, "weakest first");
        assert_eq!(Access::default(), Access::Write);
        assert_eq!(
            serde_json::to_value(all).unwrap(),
            json!(["view", "read", "record", "write"])
        );
    }

    /// A refused input says what would have been accepted there, so a
    /// caller fixes it in one more call instead of one field at a time.
    #[test]
    fn an_invalid_input_names_what_is_accepted_there() {
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct Create {
            title: String,
            #[serde(default)]
            body: Option<String>,
            #[serde(default)]
            state: Option<crate::tasks::Bucket>,
        }
        let schema = serde_json::to_value(schemars::schema_for!(Create)).unwrap();
        let v = InputValidator::compile(&schema).unwrap();
        let message = |input: Value| match v.check(&input) {
            Err(CommandError::Invalid { message, .. }) => message,
            other => panic!("{other:?}"),
        };

        let unknown = message(json!({ "title": "t", "description": "d" }));
        assert!(
            unknown.contains("'description' was unexpected"),
            "{unknown}"
        );
        assert!(
            unknown.contains("Accepted: title (required), body, state"),
            "{unknown}"
        );

        let missing = message(json!({ "body": "b" }));
        assert!(
            missing.contains("Accepted: title (required), body, state"),
            "{missing}"
        );

        let state = message(json!({ "title": "t", "state": "ready" }));
        assert!(
            state.contains(
                r#"Expected one of: "backlog", "todo", "in_progress", "blocked", "done", "canceled""#
            ),
            "{state}"
        );
    }

    /// A refused input quotes the schema's example input, so a caller
    /// that guessed the shape sees a whole right one; a refused value
    /// also says what its field is for (its description).
    #[test]
    fn an_invalid_input_quotes_the_example_and_the_fields_description() {
        let schema = json!({
            "type": "object",
            "properties": {
                "title": { "type": "string" },
                "state": {
                    "description": "The canonical state; the list's own name goes in `native_state`.",
                    "enum": ["todo", "done"]
                }
            },
            "required": ["title"],
            "additionalProperties": false,
            "examples": [{ "title": "Fix the login loop", "state": "todo" }]
        });
        let v = InputValidator::compile(&schema).unwrap();
        let message = |input: Value| match v.check(&input) {
            Err(CommandError::Invalid { message, .. }) => message,
            other => panic!("{other:?}"),
        };
        // The quoted example, parsed back (its key order is serde_json's).
        let quoted = |message: &str| -> Value {
            let (_, example) = message
                .split_once(". Example input: ")
                .unwrap_or_else(|| panic!("no example in {message}"));
            serde_json::from_str(example).unwrap()
        };
        let example = json!({ "title": "Fix the login loop", "state": "todo" });

        let unknown = message(json!({ "title": "t", "description": "d" }));
        assert_eq!(quoted(&unknown), example, "{unknown}");

        let state = message(json!({ "title": "t", "state": "ready" }));
        assert!(
            state.contains(
                "`state`: The canonical state; the list's own name goes in `native_state`."
            ),
            "{state}"
        );
        assert_eq!(quoted(&state), example, "{state}");

        // No example declared: nothing is added.
        let bare =
            InputValidator::compile(&json!({ "type": "object", "required": ["x"] })).unwrap();
        match bare.check(&json!({})) {
            Err(CommandError::Invalid { message, .. }) => {
                assert!(!message.contains("Example"), "{message}")
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn actors_know_their_invoker_source_and_kind() {
        let agent = Actor::Agent {
            session_id: None,
            thread_id: Some(ThreadId::new(3)),
            stream_id: None,
        };
        assert_eq!(agent.invoker(), Invoker::Agent);
        assert_eq!(agent.source(), "agent:thr3");
        assert_eq!(agent.id().as_deref(), Some("thr3"));
        assert_eq!(agent.kind(), ActorKind::Agent);
        let page = Actor::Page {
            page_id: "acme/blocked".into(),
            on_behalf_of: Box::new(agent.clone()),
        };
        assert_eq!(page.invoker(), Invoker::Page);
        assert_eq!(page.source(), "oxplow:oxplow/page?page=acme/blocked");
        assert_eq!(page.thread_id(), Some(ThreadId::new(3)));
        assert_eq!(Actor::Human.source(), "human");
        assert_eq!(Actor::System.invoker(), Invoker::Human);
        let effect = Actor::Effect {
            effect: "acme/notify".into(),
            thread_id: None,
            stream_id: None,
        };
        assert_eq!(effect.invoker(), Invoker::Agent);
        assert_eq!(effect.source(), "effect:acme/notify");
        assert_eq!(effect.id().as_deref(), Some("acme/notify"));
        assert_eq!(effect.kind(), ActorKind::Effect);
    }

    /// A custom component acts as itself, for the person (or agent) using
    /// it: its own source and kind, a page's invoker class, and everything
    /// else from who it acts for.
    #[test]
    fn a_component_acts_as_itself_for_who_uses_it() {
        let agent = Actor::Agent {
            session_id: Some(AgentSessionId::new(5)),
            thread_id: Some(ThreadId::new(3)),
            stream_id: Some(StreamId::new(1)),
        };
        let component = |on: Actor| Actor::Component {
            component: "acme/board".into(),
            on_behalf_of: Box::new(on),
        };
        let shown = component(Actor::Human);
        assert_eq!(shown.kind(), ActorKind::Component);
        assert_eq!(shown.invoker(), Invoker::Page);
        assert_eq!(
            shown.source(),
            "oxplow:oxplow/custom_component?custom_component=acme/board"
        );
        assert_eq!(shown.id().as_deref(), Some("acme/board"));
        assert!(shown.may_confirm());
        assert!(!shown.proposes());
        let driven = component(agent.clone());
        assert!(driven.is_agent_driven() && !driven.may_confirm() && driven.proposes());
        assert_eq!(driven.thread_id(), Some(ThreadId::new(3)));
        assert_eq!(driven.stream_id(), Some(StreamId::new(1)));
        assert_eq!(driven.session_id(), Some(AgentSessionId::new(5)));
        assert_eq!(driven.gated_thread(), agent.gated_thread());
        assert!(driven.confined_to_own_stream());
        let moved = component(Actor::Agent {
            session_id: None,
            thread_id: Some(ThreadId::new(3)),
            stream_id: None,
        })
        .in_stream(StreamId::new(2));
        assert_eq!(moved.stream_id(), Some(StreamId::new(2)));
        assert_eq!(
            moved.source(),
            "oxplow:oxplow/custom_component?custom_component=acme/board"
        );
    }

    /// An agent's session is its own and anchors what it causes; a page
    /// acting for it carries it too. A recorded actor from before sessions
    /// (no `session_id`) reads as one with none, and one with none writes
    /// none.
    #[test]
    fn an_agents_session_anchors_what_it_causes() {
        let agent = Actor::Agent {
            session_id: Some(AgentSessionId::new(5)),
            thread_id: Some(ThreadId::new(3)),
            stream_id: Some(StreamId::new(1)),
        };
        assert_eq!(agent.session_id(), Some(AgentSessionId::new(5)));
        assert_eq!(
            agent.anchors().agent_session_id,
            Some(AgentSessionId::new(5))
        );
        let page = Actor::Page {
            page_id: "acme/blocked".into(),
            on_behalf_of: Box::new(agent),
        };
        assert_eq!(page.session_id(), Some(AgentSessionId::new(5)));
        let old: Actor = serde_json::from_value(
            serde_json::json!({"kind": "agent", "thread_id": "thr3", "stream_id": "str1"}),
        )
        .unwrap();
        assert_eq!(old.session_id(), None);
        assert!(serde_json::to_value(&old)
            .unwrap()
            .get("session_id")
            .is_none());
    }

    /// Only a person confirms — directly or through a page they used.
    #[test]
    fn only_a_person_may_confirm() {
        let agent = Actor::Agent {
            session_id: None,
            thread_id: None,
            stream_id: None,
        };
        let page = |on: Actor| Actor::Page {
            page_id: "acme/x".into(),
            on_behalf_of: Box::new(on),
        };
        assert!(Actor::Human.may_confirm());
        assert!(page(Actor::Human).may_confirm());
        for actor in [
            agent.clone(),
            page(agent),
            Actor::System,
            Actor::Effect {
                effect: "acme/notify".into(),
                thread_id: None,
                stream_id: None,
            },
        ] {
            assert!(!actor.may_confirm(), "{actor:?}");
        }
    }

    #[test]
    fn a_command_id_is_namespace_area_verb() {
        assert!(CommandSpec::validate_id("oxplow.task.transition").is_ok());
        assert!(CommandSpec::validate_id("acme_pr.issue.close").is_ok());
        for bad in [
            "task.transition",
            "transition",
            "oxplow.task.transition.now",
            "Oxplow.task.transition",
            "oxplow..transition",
        ] {
            assert!(CommandSpec::validate_id(bad).is_err(), "{bad}");
        }
        assert_eq!(namespace_of("oxplow.task.create"), "oxplow");
    }

    #[test]
    fn input_validation_names_the_field() {
        let v = InputValidator::compile(&json!({
            "type": "object",
            "required": ["id"],
            "properties": { "id": { "type": "string" }, "n": { "type": "integer" } },
            "additionalProperties": false
        }))
        .unwrap();
        v.check(&json!({"id": "tsk1"})).unwrap();
        let err = v.check(&json!({"id": "tsk1", "n": "x"})).unwrap_err();
        assert!(
            matches!(&err, CommandError::Invalid { field: Some(f), .. } if f == "/n"),
            "{err:?}"
        );
        let err = v.check(&json!({})).unwrap_err();
        assert!(matches!(err, CommandError::Invalid { .. }));
        assert!(err.to_string().contains("id"), "{err}");
    }
}
