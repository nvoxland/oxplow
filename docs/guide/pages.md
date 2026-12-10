# Pages

A page is a view you (or your agent) build: named SQL queries over oxplow's
data plus a tree of tables, charts and forms that shows them. It lives as a
small YAML file in your repo, shows up in the launcher (++cmd+p++), and
re-runs as the data changes. A dashboard, a settings screen and a commit
view are all pages.

The quickest way to get one is to ask your agent: "make me a page of the
tasks blocked in this stream". It knows the format. For a one-off answer
it shows a page right beside the conversation (nothing is stored) and you
can **Save as knowledge page** or **Save as Page** to keep it.

## The data

Everything oxplow tracks is exposed as read-only SQL views: `v_oxplow_task`
(the tasks of every store that fills the task model), `v_request`,
`v_thread`, `v_oxplow_knowledge_page`, `v_turn_file`, `v_agent_turn`,
`v_token_usage`, `v_fact`, and more.

Open **Catalog** from the launcher to find datasets. Open a dataset to
see its definition and the data it reads, or select **Dataset data** to
browse its rows. On a table of data, pick **Show as** to switch to a list,
number, or chart. Choose the chart's columns, then use **Save as Page**
to keep that view live.

## Writing one by hand

A page file lives in one of three folders of `.oxplow/extensions/<extension>/`.
`pages/<slug>.yaml` is a page: it opens as a tab. `parts/<slug>.yaml` is a part:
it is drawn only inside another page, a panel or a mount. `queries/<slug>.yaml`
is a query: rows only, with no view, read by other pages. The extension folder
needs an `extension.yaml`:

```yaml
# .oxplow/extensions/review/extension.yaml
manifest: 2
name: review          # must match the folder name
description: Pages for reviewing agent work
intent:
  purpose: Show what's blocked, so it gets unblocked
  examples:
    - { name: blocked, input: { page: blocked } }
```

`intent` is required: what the extension is for, and examples that
`oxplow extension test` runs. `oxplow extension new extension review` writes
this file for you. The [Extensions reference](../reference/extensions.md)
covers everything else an extension can declare.

```yaml
# .oxplow/extensions/review/pages/blocked.yaml
title: Blocked Work
params:
  - { name: thread_id, label: Thread }
answers:
  - { question: "What is blocked?" }
loaders:
  blocked:
    sql: |
      SELECT uri, title, updated_at FROM v_oxplow_task
      WHERE state = 'blocked'
view:
  viz: table            # table | list | sections | tree | number | markdown | bar | line | treemap | flame | spans | graph | matrix | walkthrough | board | pager | custom | ...
  from: blocked
  columns:
    - { key: title, label: Item, link: { kind: page, from: uri } }
    - { key: updated_at, label: Updated, format: relative, width: 120 }
  empty: Nothing is blocked.
```

A page has three parts: its **metadata** (title, params, `answers:`), its
**data** (named queries, called loaders, that run in order; a loader reads
only the ones before it, and an earlier loader reads as a table of its
name), and its **view** (a tree of nodes: `stack`, `grid`, `switch`, `viz`,
`embed`, `slot`, `markdown`, `component`).

- `params` become inputs on the page and bind as `:name`. A param named
  `stream_id` or `thread_id` is filled in with the stream you're on and its
  selected thread, so "my stream" needs no hardcoded id.
- A loader is `sql`, a read-only `command`, another page's loader (`page`),
  or inline `rows`.
- `answers:` are the questions the page answers. Your agent finds pages by
  them (`oxplow_find_page`), and `oxplow extension test` opens the page with
  each answer's params.
- Unknown keys are errors, so a typo fails loudly. `oxplow extension check`
  reports each problem as `file:line: what, and how to fix it`.

### Typed params

A param has a `type`, which picks its control: `text` (the default),
`choice` (`options: [{ value, label }]`, or `options_from:` a query whose rows
are the choices — or `'#<loader>'`, a loader of the page itself, for a list
only this page uses), `bool`, `search` (applies as you type), `branch`,
`date_range` (a preset `1d 2d 3d 7d 30d 90d all`, or `<from>..<to>`; it
gives the query `:range_from` and `:range_to`), and `page` (a page number
of a long result, 20 rows a page unless `size:` says; it gives the query
`:page_limit` and `:page_offset`, and a `pager` node under the rows sets
it: `pager: { param: page, total: <column of a count> }`).

```yaml
params:
  - { name: range, label: When, type: date_range, default: 30d, presets: [7d, 30d, 90d, all] }
  - { name: q, label: Search subjects, type: search }
  - { name: merges, label: Merges only, type: bool, default: false }
```

### Where a param lives in the address

A param's `role` says where its value rides in the page's address. The
default, `resource`, names what the page shows (the `?` part; a change
opens another resource). `role: filter` marks one that only narrows or
re-views it (a search, a range): it rides in the `#` part and a change
replaces the entry. `role: view` rides the `#` the same way, but it is state
the page or the system sets: the rail never draws it and a person never
edits it. A row you click that a column `select`s is the page's
selection (also in the `#`).

### Columns and links

A table or list takes `columns:` for headers, order and links. `format`
(`date`, `datetime`, `relative`, `bytes`, `duration`, `integer`, `percent`,
`sparkline`, `badge`, `items`) changes only what you see. An `items` column
holds a JSON array whose elements are a string or `{ "text": ..., "hint"?:
..., "uri"?: ... }`: drawn inline separated by " · ", the hint on hover, the
uri a link. `link: { kind, from }`
makes a cell clickable: `page` (any oxplow URI, such as a task's),
`file` (with `line:`), `knowledge`, `commit`, `metric`. `select: <param>` makes
a click set that param, so a detail section that reads it re-runs: master and
detail with no code.

### One section per thing

When a page is about several things, give each its own heading instead of
a table row. `viz: sections` draws one subsection per row of its loader:

```yaml
view:
  viz: sections
  from: things
  sections: { title: name, id: id, link: uri, body: summary }
  columns: [{ key: kind, label: Kind }]
```

Each row gets a heading (when `link` names a column holding a page's URI, an
arrow after the heading opens that page; the heading text is never a link), its `columns` as a short list of facts, and `body` (a column of
markdown). Give the rows a stable `id` column. The subsections are real
sections: a page with two or more sections has a Contents that lists them
under their heading, the first 10, then one "... N more". A row's `actions` are in its right-click menu. `group: <column>` (with
`group_link: <column>`) puts rows with the same value under one heading, a
section above their subsections; Contents nests both levels.

### Grouping and styling rows

`group: { by: <column> }` puts rows under a heading per value;
`emphasis: <column>` highlights rows whose value is truthy; `reveal: <column>` marks the row whose value is truthy the same way and scrolls it into view when first drawn; `lead: <column>` puts a row's text under a section's heading, as Markdown (`lead: { column: <column>, format: text }` shows it as written); `single_line: true` (a table) keeps each row on one line and cuts a long cell with "…"; `chartable: true` (a table) offers **Show as** and **Save as Page** on it, for rows worth charting; a column's `select: <param>` works on a chart too: a click on a bar, a line's point or a treemap's or flame graph's leaf picks its row, and `chart: { select_range: <param> }` on a `line` sets a `date_range` param to the span you drag across; `depth:
<column>` indents. A column's `icon: <column>` draws an icon named by that
column's value, and `tone: <column>` colours the cell (`accent`, `success`,
`warning`, `danger`, `muted`). A column's `badges: <column>` draws that column's labels (a JSON array, such as a commit's branches and tags) as pills at the right end of the cell, each in its `tone`.

### Actions

`actions:` on a page or a viz node are commands it offers: `{ id, label,
command, input }`. `"{{param.x}}"` binds a param and, on a row action
(`row: true`), `"{{row.col}}"` binds that row's column. An action runs as
the page acting for whoever pressed it, so it can't do anything you
couldn't. An action can instead open a page: `open: <column>` names the
column of its row that holds the URI, and pressing it opens that page, as a
link does. No command runs.

### Alerts

`alert:` makes a page raise an alert when it needs attention: `{ min_rows:
1 }`, or `{ column: pct, below: 80 }`.

### Embedding and mounting pages

An `embed` node shows a page or a part inline, handing it params by name. A
`slot` node is a place other extensions mount their parts at. To mount yours
into a foundation page, list it under `ui.mounts` in `extension.yaml`:

```yaml
ui:
  mounts:
    - { page: commit-tokens, at: oxplow/commit.sections }
```

The mounted part gets the host's params by name, so it declares the ones it
needs. 

| Slot | Page | Param |
|---|---|---|
| `oxplow/diff-view.sections` | a request's, a turn's or a range's diff | `change_id` |
| `oxplow/commit.sections` | a commit's page | `change_id` (the page's row) |
| `oxplow/uncommitted-changes.sections` | Uncommitted Changes; `at: { before: commit }` puts a strip above everything | `change_id` (the page's row) |
| `oxplow/new-session.sections` | the New Session page (sections `start`, `earlier`) | `thread_id` |

`at` is `start`, `end` (the default) or `{ before | after: <sibling id> }`.
`change_id` points at the page's change in `v_change`, with its analysis in
`v_change_file`, `v_change_function`, `v_change_import`, `v_change_co_change`
and `v_change_duplicate`.

### Dashboards

A dashboard is a page whose view is a `grid` of tiles, in the Dashboards
category: see [Dashboards](dashboards.md).

### One-off pages in knowledge

A fenced ` ```oxplow-page ` block in a knowledge page (or an agent's
`oxplow_show_page { spec }`) is an inline page: the same YAML, read-only (no
actions, forms or components), drawn live.

### Turning an extension off

Settings → Extensions → **Disable** turns an extension off for the
project, including the ones that ship with oxplow. Oxplow ships the required
`oxplow-foundation` extension and the optional `oxplow-bundled` extension.
The latter holds the Usage, Planning, Review, and Quality pages, Change
Analysis, the request's tests and coverage, the review packet, and the token
panels. With it off, oxplow is the plain workbench: the pages keep their
file lists and diffs, and the Metrics pages and dashboards still work.
Turning it off in Settings → Extensions changes your own choice
(`oxplow.extensions.<name>.enabled: false` in your local settings). To turn
it off for your team, set that key to false in `.oxplow/project.yaml` and commit it.

Problems show under Settings → Extensions. Agents check their work with
`oxplow_validate_extension`.

## On the page

Every page has the same layout:

- **The title row** holds what acts on the whole page: Copy, the page's own
  actions and, if the page says `refresh: true`, Refresh. The **☰** menu has
  the rest, including **About this page**, whose **Definition** opens the page's definition:
  the page's YAML and where each part of it comes from.
- **The body** is the content: the title, the description, then the nodes.
- **The side panel** has three groups. **Filters** lists each param beside
  its value; click a value to change it. **Selection** shows the row you
  clicked, when a column `select`s a param. **About this page** names the
  extension and the file to edit.

oxplow warns when a page has too many filters, sections or columns, or a
param no query reads. The warnings show in `oxplow extension check` and on
the Extensions page, each with what to do instead.

- Right-click a row → **Add Row to Agent Context**.
- **Pin to Dashboard** adds the page as a [dashboard](dashboards.md) tile.
- The agent can see what you're looking at: `oxplow_get_open_page` returns the
  page's tree (what it shows), your filters and picks, and the focused node.

## Custom components

When none of the built-in views fit, an extension can ship its own web
component and a `component` node that shows it. It runs in a
sandboxed frame: scripts and forms, no storage, no access to the app,
and no way to send data out — it can't fetch or open a socket, and a
form submits nowhere: handle `submit` in your script and run a command
with `invoke`.
If it navigates itself away, the frame can only go to this machine, and
the app ends the component and shows its table instead. It can only run
the commands it declares, and it is fed its page's data.

```yaml
# extension.yaml
custom_components:
  - id: burndown
    commands: [oxtask.task.move]    # commands it may run
    size: content                   # content (default) or fill
```

`size` is how tall the frame is. With `content` the frame is as tall as what
the component draws (no border, the page scrolls). With `fill` the frame
takes the page's height and the component scrolls itself. To scroll the page
so a part of the component shows, call `component.reveal({ top, bottom })`
(pixels from the component's top).

```yaml
# pages/burndown.yaml
title: Burndown
loaders:
  burndown:
    sql: SELECT day, remaining FROM v_my_ext_burndown
view: { component: { id: burndown, props: { color: accent } } }
```

The bundle lives in `components/burndown/` and needs an `index.html`.
It loads oxplow's client library, then its own script, and can link
oxplow's kit stylesheet:

```html
<!doctype html>
<link rel="stylesheet" href="/component-lib/oxplow-kit.css">
<div id="out" class="ox-muted"></div>
<script src="/component-lib/oxplow-component.js"></script>
<script src="app.js"></script>
```

```js
// app.js
oxplow.connect().then((component) => {
  component.applyTheme();                // the theme the kit's classes read
  const render = (data) => {
    document.getElementById("out").textContent = `${data.days.rows.length} days`;
  };
  render(component.data);                // each loader's rows, by name
  component.onUpdate(({ data }) => render(data)); // a loader changed
});
// Elsewhere, with `component` in hand:
//   await component.invoke("oxtask.task.move", { id: "tsk42", stage: "done" })
//   await component.navigate("oxplow:oxplow/task?id=tsk42&provider=oxtask")   // oxplow pages only
//   await component.navigate(uri, { newTab: true })    // open it in a new tab
//   await component.navigate(uri, { replace: true })   // take the place of this step in Back
```

`oxplow extension new component <name>` writes all of this for you.

`component` also carries `props` and the theme's CSS variables
(`tokens`). The kit stylesheet has a few classes in oxplow's look:
`ox-muted`, `ox-small`, `ox-mono`, `ox-heading`, `ox-link`, `ox-card`,
`ox-badge`, `ox-button` (add `ox-primary` for the one main action),
`ox-table`, `ox-num`, forms (`ox-form` a stack of `ox-field`s, each an
`ox-label` over an `ox-input`, `ox-select` or `ox-textarea`, with an
`ox-error` under a field that is wrong), drag and drop (`ox-drag` for what
can be picked up, plus `ox-dragging` while it is; `ox-drop-target` for
where it may land), the states `ox-ok`, `ox-waiting`, `ox-running` and
`ox-bad`, and chart series `ox-series-1` to `ox-series-8` (a `fill` for
SVG, a `background` otherwise). They only work after `applyTheme()`, which also sets the app's `color-scheme` so the frame stays transparent.
To show markdown (an item's description, say), call
`component.renderMarkdown(element, text)`, or with `{ inline: true }` for
one line. Oxplow reads it the way its own views do: `[[wikilinks]]` and
links to its pages show their titles and open them. A web link shows its
text with the address on hover, because a component can't open anything
outside oxplow. `invoke`
resolves with the command's result; a command your extension writes as
a script answers `{ result, children }` — its script's own `result`, and
the commands it composed. A
request that fails rejects with `{ code, message, field? }` — `field` is
the input a refused command names (`/title`), so your form can show the
message under it. Types for the
library are served beside it (`/component-lib/oxplow-component.d.ts`).

The frame refuses some things silently, so `oxplow extension check` reports
them as errors: an inline `<script>` or `onclick=` handler (put the code
in a `.js` file), a `type="module"` script (the scripts must be plain
scripts, since a sandboxed frame can't load modules), a script or
stylesheet from outside the bundle, and an `index.html` that doesn't
load the client library.

If the component doesn't connect within 3 seconds, or navigates itself
somewhere else, oxplow shows the page's table instead. Agents always
read the table.

A component that declares `commands` outside its extension's namespace
runs them with your rights, so the extension declares `permissions:
{ commands: [...] }`, which you approve at deploy. The loader refuses a
component that needs a command the extension doesn't declare. A component
with no such `commands` needs no permission.

A command that needs confirmation is confirmed by you in oxplow, not
inside the frame.

### A custom page

A component can also be a whole page: a page whose view is one `component`
node. With `size: fill` it fills the page under oxplow's own bar, which still draws the
title, back and forward, bookmarks and the page's actions.

```yaml
# extension.yaml
permissions: [sql.read]              # it runs its own SQL
custom_components:
  - { id: requests-since, bundle: dist/requests-since, sql: read }
# pages/requests-since.yaml
title: Requests Since
icon: history
category: Activity
params: [{ name: from }, { name: to }]
view: { component: { id: requests-since } }
```

A whole-page component's `component.page` carries the page's `params`, `streamId` and
`threadId`. It reads with its own read-only SQL, titles the page, puts
actions in the bar and opens a command's form in oxplow:

```js
oxplow.connect().then(async (component) => {
  component.applyTheme();
  const { rows } = await component.querySql(
    "SELECT uri, title FROM v_request WHERE started_at >= ?1", [component.viewParams.from]);
  await component.setTitle(`Requests since ${component.viewParams.from}`);
  await component.setActions([{ id: "refresh", label: "Refresh", primary: true }]);
  component.onAction((id) => { if (id === "refresh") location.reload(); });
  // Its view params live in its tab, so Back and a bookmark keep them:
  //   await component.setViewParams({ from: "2026-10-01" });
  //   component.onViewParams((params) => draw(params));
  // This step's own memory (scroll, what's open), back with Back:
  //   await component.setHistoryState({ scroll: 120 });
  // Its own memory for you, in every tab:
  //   await component.pageMemory.set("columns", ["title", "state"]);
  // A form oxplow shows; resolves with the result, or rejects CANCELLED:
  //   await component.openForm("oxtask.task.create", { title: "" })
});
```

`querySql` needs `sql: read` on the component and `permissions: [sql.read]` on the extension; it reads oxplow's datasets only, never writes.
`setTitle`, `setActions`, `openForm` and `showView` are a whole page's: a
component inside another page's layout can't use them. `showView(yaml)` hands oxplow an
inline page — `title`, read-only `sql` loaders under `loaders:`, a `view`
(JSON is YAML too) — to draw under the page with its own components,
live, with Save as Page and Pin to Dashboard when it is one viz over one
`sql` loader. It resolves with its first loader's rows, and a loader that
fails rejects `INVALID` with `field: "/loaders/<loader>/sql"`. A component is
fed its page's data: `component.data` holds each loader's `{ columns,
rows, truncated }` by name, `component.params` what they ran with, and
`onUpdate(({ data, params, changed }) => …)` hears each change. While one shows, the frame takes its content's height (`size: content`):
leave `html` and `body` at `height: auto`. A page can also have a `rail:` node tree: oxplow
draws it in the page's rail, and a row it picks sets the page's view
param, which the component hears through `onViewParams`. Bundled's Work
board uses view params for its filters. `viewParams`, `setViewParams` and `historyState`
are its host's view, where the host shares one: a page's component has
all of its page's params; a replacement has the keys its view's contract
lists (`v_replaceable.view`); a component on a page of its own has
the page's params. In a dashboard tile or a slot `viewParams` is null and
the component keeps its filters itself. Each kind of state has a name that says how far
it reaches: **view params** (the part of the address after `#`: how the page shows it, kept
by Back, a bookmark and a reopened tab, seen by an agent), **history
state** (this step of the tab: scroll, what's expanded) and **page
memory** (yours, in every tab of the component; JSON, 64 KB a value and
1 MB a component). Never browser storage: a component's frame has none.
`oxplow extension check` warns when a component's script uses
`localStorage` or `sessionStorage`. A component written in
TypeScript or with a library declares a `build:` ("Extensions" → "Builds"),
so only its sources are committed. A page that shows a window of time
works best this way: the component reads its window from `from` and `to`,
writes every change of it back with `setViewParams`, and follows
`onViewParams` when Back or Forward moves the tab. A default it computes ("the last week") stays out of the address, so
a bookmark doesn't freeze it to one date.

## Replacing a view

An extension can put its own page where one of oxplow's views is: the
Work board (`task.board`), the Task List's list (`task.list`) or a
task's description editor (`task.detail`). It needs no task store of its
own: a view reads `v_oxplow_task` and changes items through the task
action points (`oxplow/task.move`, `task.edit`, … and `oxplow.tasks.assign`,
`reorder`), so it works with whichever store holds the task.

```yaml
# extension.yaml
ui:
  mounts:
    - { page: swimlanes, at: task.board, version: 2 }
```

The part gets the view's props as params and must declare all of them: the
board and the list get `scope` (`thread`, `stream`, `all` or `backlog`) and
`thread_id`, and may declare `stream_id`; a board replacement also shares
the board's filters (`show`, `priority`, `q`) as its view, since the board
draws them itself; the editor gets `uri`. Settings → Integrations lists
each replaced view with a choice of whose to show (Default, oxplow's own, or
an extension); a small "replaced by" badge says whose it is, and if it can't
load, oxplow's own shows with a line saying why. Some views also share
their page's view params: the Work board (`task.board`) has
the page's `show`, `priority` and `q`, so a custom board reads them from
`component.viewParams`, writes them with `setViewParams` and follows
`onViewParams` — the same address oxplow's own page keeps. A `viz: custom` view that
changes items needs its commands declared like any component, and the
extension must declare the permissions for them.

The `task-views` example that oxplow ships is a working set of all three:
swimlanes you drag cards between, a compact list with row actions, and a
plain editor form. Copy it with `oxplow extension new --from task-views` and
change it.

## Sharing

- **Deploy:** an extension's files are its source. Nothing runs a source.
  Run `oxplow.extension.deploy { name }` (or `oxplow extension deploy
  <name>`) to make your edits live.
- **Your team:** a new extension is personal; `.oxplow/.gitignore` keeps it
  out of git. `oxplow.extension.share { name }` un-ignores it and lists it
  in `.oxplow/project.yaml`. Then you commit it. `oxplow.extension.unshare`
  reverses this.
- **Someone else's extension:** clone it into `.oxplow/extensions/<name>/`,
  list it, and deploy it.

## Collectors: bringing in outside data

An extension can declare a **collector**: a script that fetches records from
somewhere else (GitHub, a team's tracker, your CI) and prints them as JSON. Oxplow
stores them as a view like `v_github_pr` that pages can join with tasks and
requests.

```yaml
configuration:
  version: 1
  schema:
    type: object
    properties:
      GITHUB_TOKEN: { type: string, x-secret: true, title: GitHub token }
collectors:
  - id: prs
    runtime: exec
    entry: sync.sh               # inside the extension folder
    on: { every: 15m }      # or: manual
    env: [GITHUB_REPOSITORY]     # passed through from your environment
    credentials: [GITHUB_TOKEN]  # the secret setting above
    network: [api.github.com]    # the only host it may reach
    entities:
      - name: pr
        key: number
        columns: { number: int, title: text, state: text, merged_at: time }
```

The script prints:

```json
{"entities": {"pr": [{"number": 12, "title": "Fix login", "state": "open", "merged_at": null}]}}
```

Column types are `text`, `int`, `real`, `bool` and `time` (an ISO timestamp).

A collector runs code, so its extension must declare `permissions: [process.run]`, plus `network` and `secrets` for what it reaches. You approve them
when you deploy the extension (Settings → Extensions). A teammate who pulls
it deploys it themselves. A changed script needs a redeploy, which asks again
only if it adds a permission. An agent's deploy becomes a proposal you decide.
The first sync is just **Sync Now** in Settings → Data.

`process` is declared, not confined: the program runs with your authority.

Known limits:

- It only gets the environment variables it declares, plus `PATH` and `HOME`.
- It can only reach the hosts it lists under `network:` (for example
  `network: [api.github.com]`). The list is the extension's `network`
  permission, so a collector that adds a host asks again at deploy. On macOS
  this is enforced, and anything else the script tries to reach fails. Other
  systems don't enforce it yet.
- A secret is a setting of the extension with `x-secret: true`. Name it in
  `credentials:`, and the script gets its value as the environment variable of
  that name. Set it in Settings; oxplow keeps it encrypted. Values are per
  extension, and nothing reads one back: oxplow only says whether it is set.
- Collectors run from the primary stream's worktree. Their data is shared by
  every stream.

### Collectors over your own data

A collector can also compute new data from data oxplow already has, with a
Starlark or jq script instead of a program. It gets the rows of a SQL query
and returns entities in the same shape:

```yaml
collectors:
  - id: hot
    runtime: starlark            # or: jaq
    entry: collectors/hot.star
    input: "SELECT uri, title FROM v_oxplow_task WHERE json_extract(native, '$.priority') = 'high'"
    entities:
      - { name: hot_item, key: uri, columns: { uri: text, title: text } }
```

```python
def transform(input):
    return {"entities": {"hot_item": input["rows"]}}
```

Pure scripts cannot directly reach the network, files, environment, or
keychain, so they need no permission. A collector that calls
`ai.complete` or `ai.decide` also needs `permissions: [ai.compute]`, an
AI provider, and a configured role. Those model calls can send data
outside the project and use your provider account.

### Syncing only what changed

By default each run replaces a source's data. With `sync: upsert`, a run
returns only new and changed rows, plus the keys it removed:

```json
{"entities": {"pr": [{"number": 12, "title": "Fix login"}]}, "deleted": {"pr": [7]}}
```

Anything the run doesn't mention stays as it was.

### Saying that something happened

Rows tell you what is true now. To record that something *happened* (a
pull request merged), an extension declares an event type and its
collector returns events of it:

```yaml
event_types:
  types:
    - type: my_gh.merged         # <extension name with _>.<name>
      v: 1
      schema: event_types/merged.v1.json   # the payload's JSON Schema
      summary: A pull request merged.
```

```json
{"entities": {"pr": [...]}, "events": [{"type": "my_gh.merged", "payload": {"number": 12}}]}
```

The events land in the event log with the run that produced them, and you
can read them in `v_event`. Limits:

- A collector can only emit types its own extension declares.
- At most 100 events a run.
- It can't emit a type it also runs on (`on: [...]`).
- Once a `type` at a version has been recorded, its schema is fixed. A new
  shape is a new `v` with an `upcast` script.

A complete example, which pulls this repo's pull requests and a page that
matches them to tasks, is the `github` example that oxplow ships (`oxplow extension new --from github`).
