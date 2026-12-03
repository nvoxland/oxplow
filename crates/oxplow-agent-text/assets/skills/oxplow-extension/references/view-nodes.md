# The `view:` tree

`view:` is one node, usually a `stack`. An optional `rail:` is a second tree
drawn first in the page's rail, under its root's `title` as a group (bare
without one): a fact about the page as a whole (`title: About`, a `detail`
of the branch a history is of) goes there, never in a section of `view:`. Every node has an `id`: unique in the page, by
default its loader, embedded page, slot or component name, else `stack`,
`stack-2`, … Give a node an `id` to point at it: `#node=<id>` in a link
scrolls to it, and `oxplow_run_page` text prints each node under `[node
<id>]`. Any node may have `title`, `hide_title`, `replaceable` (a contract
another extension's page may take over) and `size`. A section may also have:

- `callout: true`: a panel over the rest of the page, for the state of what
  the page is about and what to do about it (a branch against its upstream,
  with Push and Pull). Its title is the first line, its facts the lines under
  it, each with the buttons that name it (`fact:`); `icon:` puts an icon by the title, and only a callout
  takes one. With `hide_title` it is one line. Use it for one such thing on a
  page, not for ordinary content.
- `title_from: <column>`: that column of its first row names it, in its
  heading and Contents; `title` stands when there is no row.
- `collapsible: true`: its heading folds it; the choice is the tab's.
  `collapsed: true` starts it folded (and makes it collapsible): for what
  few people need, such as an Advanced section's settings.
- `link: <page id>`: an arrow beside its heading opens that page (a bare slug
  is this extension's) with this page's params of the same names, so a
  section of a change's page opens another page of that change. Prefer it to a one-value `group` that only makes a
  heading.

**A section needs a `title`.** A section is a child of a `stack`, `grid` or
`switch` (in `view:` or `rail:`). Its title says what it is: it is the
heading, the entry in the nav bar's Contents menu, and the heading `oxplow_run_page`
text prints. A section with no `title`, or `title: ''`, is refused when the
page loads. Hide a heading (`hide_title: true`) only for a section that
fills the page (a diff, a terminal, the page's one tree) or is a one-line
banner or intro above the rest; a section of facts, a list, a table or a
chart among others always shows its title (the page's own title is in the
nav bar, not above the body, so the first section's heading is what tells
the reader where they are). A hidden heading is still in Contents, screen
readers and agents' text.
A page whose whole `view:` is one node needs no title, and a `slot` or
`embed` takes its title from the page it shows (an embed's own `title`
replaces it).

Related pages are not a node: the page key `see_also:` (`page-format.md`) puts
them in the rail as "See also".

## Layout

```yaml
view:
  stack:                       # children one after another (sections)
    - { title: Total, hide_title: true, viz: number, from: total }
    - title: Activity
      grid:                    # children as tiles, each at its size
        - { title: By day, viz: bar,  from: by_day, size: wide, chart: { x: day, y: n } }
        - { title: Recent, viz: list, from: recent, size: tall }
```

- `stack: [nodes]`; `grid: [nodes]` (a child's `size`: `small` default,
  `wide`, `tall`, `full`).
- `description: <sentence>` on any section: what it holds and what the
  person does there. The page shows it as a ⓘ after the heading (the
  sentence is its hover), and `oxplow_run_page` prints it under the
  heading. Write one where the heading alone would leave a reader
  guessing (an Alerts section: what lands there and how it leaves).
- `switch: { param, children }` shows the one child whose `id` equals the
  param's value (else the first). The page's own view as a switch lists its
  children in the rail as links; a switch inside the body (under a `stack`)
  draws as tabs, each tab its child's `title`. Either way its param is never
  among the rail's Filters. Loaders only hidden children show do not run.
  Children may be switches.
- `when:` on any node shows it only while params say: `when: { empty: [q,
  author] }` while every listed param is empty (absent, null or blank),
  `when: { not_empty: [q, author] }` while one is set. Two nodes with the
  opposite `when` are "this view until a filter is set, that one after"
  (Git History: its graph, then its table of matches). A hidden node's
  loaders do not run. Each name must be a param of the page.
- `{ markdown: "text" }`: static text. `{ component: { id, props } }`: one of
  the extension's custom components, fed the page's loaders
  (`commands-and-forms.md`). Its size comes from the component's `size:`.

## `viz`

`{ viz: <kind>, from: <loader>, columns?, empty?, hide_header?, lead?, actions?, <role block> }`.
Rows come from the loader (a viz has no query). A viz that reads no rows
(`approvals`) has no `from`. A section is never left out for being
empty: it stays over its `empty:` line, so write one worth reading
("No commands.", "Nothing to commit."); a `form` over a loader with no
rows draws its `empty:` line instead of its fields.
`hide_header: true` leaves a table's header row out, for columns that explain
themselves.
`fold: true` starts the rows closed under a row count, for a long list
nobody reads by default.
`lead: <column>` puts that column's first-row text under the node's
heading, above its viz: what a thing is, above its facts (null or blank
draws nothing, no gap). It reads as Markdown (paragraphs, lists, `code`: a
commit message, a description); `lead: { column: <column>, format: text }`
shows it as written, line breaks kept, for text whose `*` or `_` are
literal (a log line, a command). With `title_from: <column>` the row names
the heading too (a commit: its subject heads, its body is the lead).

- `table`: rows. `list`: one line per row, headlined by the first column
  (in a rail panel, one dense line, the other columns small beside it).
  `icons`: each row as its first column's `icon` alone, side by side, the
  column's value the hover and its `link` what a click opens — a list made
  small, such as a panel's collapsed view (`columns: [{ key, icon, link }]`).
  `number`: the first cell, big. `markdown`: the first row's text
  (`markdown: { text: <column>, base?: <column> }`; `base` holds the URI of
  the file the text came from, so its relative links and images are that
  file's folder's; an action with `edit: true` makes it an
  editor, its Save that action: bind one input to `{{row.<text column>}}`
  and fix the rest with `fixed: [slug]`).
- `pager`: Back, the page numbers and Next under a long result:
  `pager: { param, total }`, `param` a `type: page` param of the page,
  `total` the column of the loader's first row holding how many rows there
  are. The page slices its own rows with `:<param>_limit` and
  `:<param>_offset`; give the pager a `count(*)` loader of its own. Nothing
  shows for one page.

  ```yaml
  params:
  - { name: page, type: page, size: 50 }
  loaders:
    rows: { sql: "SELECT … ORDER BY at LIMIT :page_limit OFFSET :page_offset" }
    count: { sql: "SELECT count(*) AS n FROM …" }
  view:
    stack:
    - { id: rows, from: rows, viz: table }
    - { id: pages, from: count, viz: pager, pager: { param: page, total: n } }
  ```
- `bar`: `chart: { x, y }`. `line`: `chart: { x, y, series?, targets?, select_range? }`
  (`targets`: a target line from that column's last value).
- `treemap` and `flame` (an icicle) draw a tree of sized nodes: `hierarchy: {
  size, path? | id + parent?, label?, color? }`. Nest by `path` (`a/b/c.rs`:
  every folder is a node) or by `id` and `parent`. A node is the larger of
  its own `size` and its children's sum (a turn's time holds its calls').
  `color` is a number on a sequential scale of up to five quantile steps,
  each holding about the same number of values, with a legend of each
  step's real range (`120 and up`); a folder takes its files' size-weighted
  mean; or any other value a series colour each.
  A node with children drills in (breadcrumbs and Escape go back out); a
  leaf picks its row when a column selects, else follows the first column's
  link. A flame graph has a Find box that dims what doesn't match. Use a
  treemap for "where is the size" (lines, churn, coverage), a flame graph
  for "where did the time go" (a request's turns and calls, a build).

  ```yaml page
  title: Hotspots
  params: [{ name: stream_id }]
  loaders:
    files:
      sql: |
        SELECT path, max(end_line) AS lines FROM v_symbol
        WHERE stream_id = :stream_id GROUP BY path
  view:
    id: map
    title: Files by length
    viz: treemap
    from: files
    hierarchy: { path: path, size: lines }
    columns: [{ key: path, link: { kind: file } }]
  ```
- A chart's marks are its rows: give a column `select: <param>` and a click
  on a bar, a line's point or a treemap's or flame graph's leaf picks that row, as a table row
  does, and other nodes that read the param follow (a chart that filters a
  table). The marks are one tab stop; the arrow keys move between them. `select_range: <param>` (a `line`, a `type: date_range` param):
  dragging across the chart sets the param to the span, drawn shaded; the
  query reads `:<param>_from` and `:<param>_to`.

  ```yaml page
  title: Visits by day
  params:
  - name: day
  - { name: span, type: date_range, role: filter }
  loaders:
    days: { sql: "SELECT date(visited_at) AS day, min(visited_at) AS at, count(*) AS n FROM v_page_visit GROUP BY 1 ORDER BY 1" }
    pages:
      sql: |
        SELECT label, count(*) AS n FROM v_page_visit
        WHERE (:day IS NULL OR date(visited_at) = :day)
          AND (:span_from IS NULL OR visited_at >= :span_from)
          AND (:span_to IS NULL OR visited_at < :span_to)
        GROUP BY 1 ORDER BY 2 DESC
  view:
    stack:
    - { id: by_day, title: By day, viz: bar, from: days, chart: { x: day, y: n }, columns: [{ key: day, select: day }] }
    - { id: trend, title: Trend, viz: line, from: days, chart: { x: at, y: n, select_range: span } }
    - { id: pages, title: Pages, viz: table, from: pages }
  ```
- `spans`: rows as spans of time on one axis — a trace, a build's timings,
  a request's turns and tool calls. `spans: { start, label, end?, lane?, id?,
  parent?, tone?, uri?, select_range? }`: `end` empty draws a moment (a
  diamond); `lane` is the row of the chart (a subject); `parent` names
  another row's `id` and draws it under that span; `tone` is a tone
  (`danger`, `success`, …) or any value, coloured per value with a legend;
  `uri` is what a click opens (a column's `select` picks instead). A drag
  across the times zooms in; `select_range` names a `date_range` param a
  drag across the lanes sets. Rows with no start are counted, not drawn; past
  1000 spans the deepest are left out first (a request keeps its turns and
  loses calls), and zooming in lays out the window's spans again. One lane per subject with `tone` its
  state is a state band.

  ```yaml page
  title: Test runs
  loaders:
    runs:
      sql: |
        SELECT id, command AS lane, captured_at AS finish,
               strftime('%Y-%m-%dT%H:%M:%fZ', julianday(captured_at) - coalesce(duration_ms, 0) / 86400000.0) AS start,
               coalesce(failed, 0) || ' failed' AS label,
               CASE WHEN coalesce(failed, 0) > 0 THEN 'danger' ELSE 'success' END AS tone
        FROM v_test_run ORDER BY captured_at DESC LIMIT 200
  view:
    id: runs
    title: Test runs
    viz: spans
    from: runs
    spans: { start: start, end: finish, lane: lane, label: label, tone: tone }
  ```
- `tree`: `tree: { id, parent, label, value?, count? }`. `value` and `count`
  name columns drawn beside the label (one line, the whole value on hover; `(n)`).
  A level at a time: `lazy: <param>`
  (a param with a `default`, the top level) and `branch: <column>`, one
  level per param value (`WHERE parent = :folder`); a folder opens by
  setting the param to its `id`.
- A tree of files: `tree: { path, status? }` in place of `id`/`parent`/
  `label`. Return one row per file (`SELECT path, status …`); the tree makes
  the folders, joins a chain of lone folders into one row, and draws
  `status` (`added`, `modified`, `deleted`, `renamed`, `untracked`,
  `conflicted`) as a coloured A M D R U C at the row's end, a folder with
  the marks under it. Declare a column with `key: <the path column>` for its
  `link`; it is drawn by the file's name. For the stream's own files read
  foundation's query: `{ page: oxplow/worktree-files, loader: files, params:
  { stream_id: { param: stream_id }, show: changed_untracked } }` (`show`:
  `changed`, `changed_untracked`, or `all` — one `folder`, for a lazy tree).
- `sections`: one subsection per row, in row order: `sections: { title:
  <column>, id?, link?, body?, group?, group_link? }`. Use it when a page is about several
  things (every extension, every failing check, every page of one): each
  thing gets a headed section, not a table row (a wide table is for data
  that is really tabular). A heading is never a link: when `link` names a
  column holding a URI, an arrow after the heading text ("Open <heading>")
  opens that page. Under its heading a subsection draws the viz's `columns` as a short
  facts list, then `body` (a column of markdown). Its `id` column (default:
  a column named `id`, else the title) keys the subsection (`data-node`
  `<node id>/<id>`), so give it a stable one. The viz's row `actions` are
  in each subsection's right-click menu (`when:` per row, as for a row).
  `group: <column>` (and `group_link: <column of URIs>`) puts rows with
  the same value (groups in the order each first appears) under one group
  heading, a section one level above the rows' subsections, with the same
  arrow when `group_link` is set; a row with no group value stays at the
  groups' level. The
  subsections are real sections: their heading is one level below the
  section the viz is in. A page with two or more sections has a Contents menu in the nav bar
  (a `sections` viz's rows and groups count), which lists up to 10 of them
  under their parent (per group too) and then one "... N more" that goes to
  the parent (or the group). It stays in
  the reading column. An agent reads each as a `###` heading with its facts
  and body.
- `board`: groups as columns of cards: `group: { by: <column>, values:
  [<columns in order>] }`. `timeline`, `steps`: ordered events or stages.
- `graph`: rows as edges, laid out in layers (what depends on what sits
  above it): `graph: { source, target, label?, weight?, certainty?,
  source_group?, target_group?, select? }`. Each distinct end is a node; a
  repeated edge adds up its `weight`; an edge whose `certainty` isn't
  `exact` is dashed and reads as approximate; a group draws its nodes in a
  cluster. A node click focuses it (its neighbours stay, Show all or Escape
  undoes it) and sets the `select` param to the node. Past 50 nodes the most
  connected are drawn and the rest counted: aggregate first (files to
  folders, crates) and filter. Build edges from data — `v_code_relation`
  (imports, resolved to `target_path`), `v_event.cause`,
  `v_contribution_run.parent_run_id`, task links — never from edges you
  write by hand. There is no dataset of calls or implementations: the
  `oxplow_code_call_hierarchy` and `oxplow_code_references` tools answer
  them on request. The table holds a row per stream: filter
  `stream_id = :stream_id` (a declared param), or a file repeats.

  ```yaml page
  title: Folder imports
  params: [{ name: stream_id }]
  loaders:
    edges:
      sql: |
        SELECT rtrim(path, replace(path, '/', '')) AS source,
               rtrim(target_path, replace(target_path, '/', '')) AS target,
               count(*) AS n
        FROM v_code_relation
        WHERE stream_id = :stream_id AND kind = 'import' AND target_path IS NOT NULL
        GROUP BY 1, 2 HAVING source <> target
  view:
    id: map
    title: Folder imports
    viz: graph
    from: edges
    graph: { source: source, target: target, weight: n }
  ```
- `matrix`: rows as the cells of a grid, each coloured by its value — what
  touches what, at scale (folder by folder imports, file by week churn, test
  by run results): `matrix: { row, column, value, label?, square? }`. A number
  `value` uses the shared quantile scale (up to five steps, each about the
  same number of cells, so skewed counts keep their differences) with its
  legend of each step's range; a text `value`
  takes a series colour each (a test's `pass`, `fail`). `label` is the
  cell's text (the value when absent). A repeated (row, column) adds up its
  numbers. The order is first seen, one sequence for both axes: a name that is both
  a row and a column keeps its order relative to the others on both, not
  the same index (rows `app, db` and columns `db, domain`: `db` is row 1
  and column 0). A NULL never replaces a value; a cell with only NULLs is
  not drawn. A number is a finite decimal (text counts once trimmed; `nan`,
  `inf`, `0x10` are text). Keyboard: left and right move along a row, up and
  down along a column, Home and End to the first and last cell. At most 40 rows and 40 columns, the
  ones with the largest totals; the left-out counts are said: aggregate in
  SQL (`GROUP BY`, the folder of a path) to fit. A column's `select` on a
  cell picks its row; else the viz's first `link` opens. `square: true`
  is for a matrix of one kind of thing by itself (crate by crate): the rows
  and the columns are then the same keys in the same order (the union of
  both, first seen), so the diagonal is a key with itself and is drawn
  apart; the 40 limit counts the union, and the text form says the axes are
  shared. Cells are as wide as their widest value text, but shrink to
  fit the page's width (down to 18px; a cell narrower than its text draws no
  number, its colour, tooltip and the legend carry it). Only when even that
  does not fit does it scroll sideways, the row labels held in view.
  Use a `graph` for
  a few things with arrows, a `matrix` for many with a count.

  ```yaml page
  title: Folder import matrix
  params: [{ name: stream_id }]
  loaders:
    imports:
      sql: |
        SELECT rtrim(path, replace(path, '/', '')) AS importer,
               rtrim(target_path, replace(target_path, '/', '')) AS imported,
               count(*) AS n
        FROM v_code_relation
        WHERE stream_id = :stream_id AND kind = 'import' AND target_path IS NOT NULL
        GROUP BY 1, 2
  view:
    id: grid
    title: Which folder imports which
    viz: matrix
    from: imports
    matrix: { row: importer, column: imported, value: n }
  ```
- `walkthrough`: a guided walk through code, one step at a time, each beside
  the code it explains. `walkthrough: { title, body?, step? }` (`body` is
  Markdown; `step` a `role: view` param holding the step, so a link or a
  reload opens it). The code comes from the loader's `anchors: <column>`:
  each row's anchor — a symbol URI (`oxplow:oxplow/symbol?path=…&symbol=…`,
  from `v_symbol.uri`, exactly as stored, percent-encoding included) or a file URI with `#lines=a-b` — is resolved by
  core in the reader's stream, so the code shown is that worktree's, never
  text you copied. Pin each anchor to the version you read it at
  (`&rev=git:<HEAD sha>` for committed code, `&rev=snap:<id>` for a
  snapshot): a step whose code changed since says so, one whose code isn't
  in the stream says that. Write the steps in the order a reader should
  meet them; say what the code does and why, not what it says line by line.

  ```yaml page
  title: How a request is recorded
  params:
  - { name: step, role: view, default: '0' }
  loaders:
    steps:
      anchors: anchor
      rows:
      - title: A turn opens
        body: The harness's prompt hook opens a turn and its request.
        anchor: "oxplow:oxplow/symbol?path=src/hooks/ingest.rs&rev=git:0123456789abcdef0123456789abcdef01234567&symbol=ingest"
      - title: Its tool calls are logged
        body: Each call is recorded as it starts and ends.
        anchor: "oxplow:oxplow/file?path=src/hooks/ingest.rs&rev=git:0123456789abcdef0123456789abcdef01234567#lines=40-60"
  view:
    id: walk
    title: How a request is recorded
    viz: walkthrough
    from: steps
    walkthrough: { title: title, body: body, step: step }
  ```

  **Link another node to the steps.** A node beside the walkthrough (spans,
  flame, a chart, a table) can follow the walk with no second param.
  Give its rows a column that holds the step they belong to and let that
  column `select` the walkthrough's own `step` param: the marks of the
  current step are highlighted, and a click on a mark moves the walk to its
  step. The value is the step's **0-based position** in the walkthrough's
  rows (the first step is `0`, as the param's default). Reordering or
  inserting steps means renumbering that column in the loader's SQL. A param
  you declare `role: view` stays `view` (the walk's position is state, not a
  pick that makes a history entry). A `graph` does not follow the walk
  through a column `select`: it reads only `graph.select`, which sets a
  param to the picked node's id (not a step position).

  ```yaml page
  title: Calls beside the walk
  params:
  - { name: step, role: view, default: '0' }
  loaders:
    steps:
      rows:
      - { title: A call starts, body: It is recorded as it starts. }
      - { title: A call ends, body: Its end closes the record. }
    calls:
      sql: |
        SELECT c.tool, c.started_at, c.ended_at,
               CASE WHEN c.ended_at IS NULL THEN 0 ELSE 1 END AS step
        FROM v_tool_call c ORDER BY c.started_at DESC LIMIT 100
  view:
    stack:
    - id: walk
      title: How a call is recorded
      viz: walkthrough
      from: steps
      walkthrough: { title: title, body: body, step: step }
    - id: calls
      title: Recent calls
      viz: spans
      from: calls
      spans: { start: started_at, end: ended_at, label: tool }
      columns: [{ key: step, select: step }]
  ```
- `code`: each row's file read-only, on a filesystem at a revision (a
  column each; none: the working tree): `code: { path, filesystem?,
  revision?, lines?, sync? }`. `diff`: the first row's file between two
  revisions: `diff: { path, from, to, lines?, base? }` (several files:
  `hunks`). `editor`: edits the first row's working-tree file: `editor: {
  path, filesystem?, lines? }` (the person saves it; only the local
  working tree). `media`: each row's file shown as what it is, an image or
  a PDF, from its bytes: `media: { path, filesystem?, revision? }` (a file
  that is neither says so).
- `embed`: the first row's web page (`http`/`https`) in a sandboxed window:
  `embed: { url: <column> }`. `terminal`: a terminal.
- `form`: one command's input (`commands-and-forms.md`).
- `settings`: the Settings editor over rows of `v_config_value` (its
  columns; select `*`): each setting's title, control from its schema,
  value, where it comes from, and Save. `settings: { level: project }`
  saves every change at that level and offers no level choice; without it
  a person chooses. The way for a page to let a person edit your
  extension's settings (`commands-and-forms.md` "Editing your settings on
  a page").
- `custom`: `custom: { component: <id>, props }`, a sandboxed component;
  reach for it only when no built-in viz fits. Its size comes from the
  component's `size:` in `custom_components:` (`content`, the default: as
  tall as what it draws; `fill`: the page's height, the component scrolls).

An inline page (`markdown-blocks.md`) may not use `form`, `approvals`,
`terminal`, `editor`, `custom`, actions, components or slots.

### Example: `sections`

```yaml page
title: Things
loaders:
  things:
    sql: |
      SELECT name AS id, name, uri, kind, summary, failing FROM v_thing ORDER BY name
view:
  stack:
    - title: Things
      viz: sections
      from: things
      sections: { title: name, id: id, link: uri, body: summary }
      columns:
        - { key: kind, label: Kind }
      empty: Nothing here yet.
      actions:
        - { id: fix, label: Repair, command: x.thing.repair, row: true,
            when: failing, input: { name: "{{row.id}}" } }
```

To put the rows under a heading each, add `group: owner` and
`group_link: owner_uri` (columns of the loader) to `sections:`: a "Problems"
page with the extension as the group and each problem a subsection.

Each `things` row is a subsection of "Things": the name as a heading
with an arrow to its page, "Kind" as a fact, `summary` as markdown, and Repair in
its right-click menu where `failing` is set. A "Problems" line is one more
`body` line (a link in markdown); nesting is by what the SQL puts in
`body`.

## Columns

`columns: [{ key, label?, width?, format?, link?, select?, highlight?,
expand?, icon?, tone?, badges?, unit?, when?, parents? }]` (a column the viz doesn't list still
exists for actions and links).

- `width` is pixels; the rest share the space. `format`: `date`,
  `datetime`, `relative` (how long ago), `bytes`, `duration`
  (milliseconds), `integer`, `percent` (a 0-1 fraction), `sparkline` (a
  JSON array of numbers), `badge` (a pill in the column's `tone`),
  `markdown` (inline markdown on its line: emphasis, code and links, a
  wikilink by its title; a description's `first_sentence(body)`),
  `snippet` (a search hit's `snippet`: each match between « and » drawn
  marked; an agent reads it without them), `items`,
  `marks`, `lanes` and `source` (below). It changes only what the person sees;
  agents read the raw values (but for `items`, `marks` and `source`).
- `format: marks`: short marks drawn tight, each in its own colour, a JSON
  array of strings or `{ "text": ..., "tone"?: ..., "hint"?: ..., "gap"?: true }` (tone:
  `accent`, `success`, `warning`, `danger`, `muted`; hint: its hover; `gap`:
  it starts a new group, a dot before it). For
  counts that read by colour: `4A 5M · +179 −175 · 2U`. An agent reads them joined
  by spaces.
- `format: lanes`: `{ key: <id column>, format: lanes, parents: <column> }`
  on a `table` draws each row's part of a graph, like `git log --graph`.
  `parents` is a result column holding a JSON array of ids, first parent
  first. The table draws each child before its parents, otherwise in the
  loader's order (newest first). Not with `group` or `depth`. `lanes` needs `parents` and
  `parents` needs `lanes`. An agent's page text leaves this column out.
- `badges: <column>`: that column's labels as pills before the cell's text, each in its tone (default accent)
  (a commit's branches and tags). Its value is a JSON array of strings or
  `{ "text": ..., "tone"?: ..., "hint"?: ... }`; build it in SQL with
  `json_group_array(name)`. Leave the badges column out of `columns`. An
  agent reads it as a column of its own, after this one.
- `format: items`: the value is a JSON array of items, each a string or
  `{ "text": ..., "hint"?: ..., "uri"?: ... }`, drawn inline separated by
  " · " in a `detail` or `sections` fact, a `table` or `list` cell. `hint`
  is the item's hover text, `uri` makes it a link. Build the array in SQL
  (`json_group_array(json_object('text', name, 'hint', why))`). An agent
  reads `text (hint) · text`.
- `format: source`: who caused the row, a JSON object `{ "kind": "agent" |
  "you" | "extension" | "page", "label": ..., "uri"?: ... }`, drawn as the
  chip oxplow's Alerts rows use (the kind's icon and the label, a link with
  a `uri`). Build it in SQL (`json_object('kind', 'agent', 'label',
  th.title, 'uri', uri('oxplow/page', 'page', 'thread-tasks', 'thread', 'thr'
  || th.id))`). An agent reads `agent in <label>`, `extension <label>`.
- `link: { kind, from? }` makes cells clickable: `page` (any URI: a task's `v_oxplow_task.uri`, `oxplow:oxplow/commit?sha=…`), `file` (a path;
  `line: <column>`), `knowledge` (a page's URI), `commit`, `metric`, `request` (a
  request's id, `v_request.id`: opens its Changes page).
  `from` names the column holding the id (default: the column itself).
- `select: <param>`: a click sets that param to the column's value, and
  the page shows the picked row as its selection (master and detail with
  no code: loaders that read the param run again). Give the detail an
  `empty:` that says what to click.
- `highlight: <param>`: marks the param's value in the cell's text (use it
  with a search param). `expand: <part>` (or a page): opens it under the row, its
  params taking the row's same-named columns.
- `icon: <column>` draws an icon named by that column's value (a task
  state, a file status, `epic`, `knowledge`, `file`, `folder`, `commit`, …);
  `tone: <column>`: `accent`, `success`, `warning`, `danger`, `muted`.
  `when: <column>` (a `detail`): the fact is drawn only while that column
  of the row is truthy, as an action's `when`; a fact that holds only
  sometimes (a merge's second parent) rather than a section of its own.
  Unknown values draw nothing.

Row styling on `list`/`table`: `group: { by: <column>, link?, labels?, compact?, grown? }` (`labels: { stored_value: Heading }` names a heading in plain words) puts rows
under a heading per value. On a `list` in a rail panel, `compact: { Ready: 2 }`
shows that many of a group's rows, then "+N more" (it grows the panel), and
`grown: { Ready: 10 }` does the same in the grown panel (there "+N more"
opens the panel's page); a group not named shows all, and a page shows all; `emphasis: <column>` highlights rows whose value
is truthy; `reveal: <column>` (`list`, `table`) marks the row whose value is
truthy the same way and scrolls it into view when first drawn;
`single_line: true` (`table`) keeps each row on one line, a long cell cut
with "…" (its whole text on hover): for a log-like table of long
subjects; `chartable: true` (`table`) offers the person **Show as** (list,
number, bar, line, treemap) and **Save as Page** on it: set it when the
rows are data worth charting (counts, values over time, a query's
result), not on a table of records; `depth: <column>` nests (a full-width list draws a parent and
the deeper rows after it as one panel; a rail panel's list and a table
indent); `edge: <column>` (a tone: `danger`,
`warning`, `success`, `accent`, `muted`) draws a coloured bar down the row's
left side.

## Actions

`actions: [{ id, label, command, input, row?, group?, all?, when?, form?,
also?, submit?, help?, confirm?, prominent?, icon?, submenu?, drag?, key?, edit? }]` on a viz node (a
row action) or the page (`page-format.md`).

- `input` is the command's input; `"{{param.x}}"` binds a page param and,
  with `row: true` (an action in the row's menu: its right-click, or a table row's ☰), `"{{row.col}}"` binds that
  row's column, which the loader must return even when `columns:` doesn't
  show it. e.g. `{ id: finish, label: Finish, point:
  oxplow/task.move, row: true, context: { uri: "{{row.uri}}", stage:
  done } }`.
- A viz node's action without `row` is a button under its rows. `all:
  true` says it acts on every row shown (a Clear, a Retry all): the
  button appears only while there are rows. Leave it off a button that
  needs no rows (an Add, a New…).
- Every titled section stays on the page, empty or not, over its `empty:`
  line: give each one worth reading ("No notices.", not "No rows.").
- `enabled: <column>` on a button over a viz that holds one row (`detail`,
  `form`, `number`): the button is drawn but disabled unless that column of
  the row is truthy, and the server refuses it then too. `when` hides a
  button; use `enabled` when the button should stay in its place (a Push
  with nothing to push).
- `fact: <column>` on a button over a `detail`: the button sits on that
  column's line, beside what it acts on, instead of under the section.
- `form: true` opens the command's form instead of running it. `group:
  <value>` puts the button in that group's heading. `prominent: true` keeps
  one a button in the nav bar (only for what a person comes to do);
  `icon:` names an icon (`plus`, `pencil`, `play`, …) or an svg in the
  extension (`assets/<name>.svg`).
- `also: [<action id>]` on a form action puts those actions of the node in
  its form, as buttons beside its own: an Edit… form with a Remove, `{ id:
  edit, label: Edit…, row: true, form: true, primary: true, also: [remove],
  … }`. They run on the form's row (when its `when` offers them there) and
  are shown only in that form, not in the row's menu.
- `help:` is the action's hover, for a person: what pressing it does when
  the label alone doesn't say. Write it plainly, without ids or input
  names; leave it off when the label says it all. The command's summary is
  never shown as a hover.
- A form's button is the action's label without its `…` ("Add Provider").
  A form that changes something that exists names its button `submit:
  Save`, since its Edit… saves rather than edits.
- A page's actions without `row` or `group` go in its ☰ menu. Copy and Add
  to Context are on every page: don't declare them.
- An action runs as the page acting for whoever pressed it.
- `open: <column>` instead of `command` opens the URI that column of the row
  holds, and runs nothing (`page-format.md` "Whole-page actions").

## `embed`

```yaml
- { embed: { page: acme/picked, params: { total: { from: first.total } } } }
```

Shows a part, or another page, inline. Its params flow **by name**: the embed's
`params` first, else the host's param of that name, else that column of the
host loaders' first rows, in loader order. Embedded nodes are
`<embed-id>/<node-id>`.

## `slot`

```yaml
- { slot: sections }
```

A named place other extensions mount parts at (`ui-contributions.md`). The
mounted part runs as an embed: its params by name from the host; its node id
is the part id with `.` for `/` (`beta.extra`).

The YAML binds; logic is SQL or a read command, never the view.
