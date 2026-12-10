# Every key of a page file

Made from oxplow's page parser. A key that isn't here is refused. How to use
them is in `references/page-format.md`, `references/loaders.md` and
`references/view-nodes.md`; this says what each takes.

## The file

A page (`pages/`), a part (`parts/`) or a query (`queries/`).

- `title` (text, required) — Its name.
- `description` (text) — What it is for, in a sentence.
- `label` (text) — What its tab says, when not its title: `{{param.<name>}}` and `{{row.<column>}}` (its first loader's first row), with `|short`, `|basename` or `|url`. Only on a page.
- `icon` (text) — Its icon, by lucide name. Only on a page.
- `category` (`Work` or `Code` or `Git` or `Activity` or `Knowledge` or `Data` or `Dashboards` or `System`) — The launcher section that lists it; none: opened only from elsewhere. Only on a page.
- `keywords` (text) — More words that find it in search. Only on a page.
- `params` (list of [PageParam](#pageparam)) — What it takes: filters, and the values its URI holds.
- `for` (text or list of text) — The resource types it draws, which makes it a resource page: it gets the URI as `uri`, and what the system knows of it as the loader `content`. Only on a page.
- `accepts` (map of name to text) — Which of those resources it takes: per URI param `present`, `absent` or an id pattern its value matches; and `content: <loader>`, a loader that must give a row. Only on a page.
- `default` (true or false) — It is the page those resources open with: only for a resource type this extension declares. Only on a page.
- `pinned` (true or false) — Its tabs are pinned: they lead the strip. Only on a page.
- `refresh` (true or false) — Its ☰ has Refresh, for a page that reads outside oxplow. Only on a page.
- `width` (`reading` or `full`) — `full` or `reading`: overrides the width its views give it. Only on a page.
  - `reading`: A bounded, centered reading column.
  - `full`: Every pixel.
- `needs` (list of text) — The capabilities it can't run without: it says which is missing instead of failing.
- `actions` (list of [ActionFile](#actionfile)) — Commands on the whole page: its ☰ menu, or buttons. Only on a page or a part.
- `alert` ([AlertFile](#alertfile)) — When its rows say something needs attention. Only on a page or a part.
- `tool` (text) — The name of an agent tool that runs it. Only on a page or a query.
- `answers` (list of [PageAnswer](#pageanswer)) — The questions it answers, which is how an agent finds it. Only on a page.
- `badge` ([Badge](#badge)) — The count beside its name in the launcher. Only on a page or a part.
- `content` ([ContentFile](#contentfile)) — How the `content` loader of a resource page reads. Only on a page.
- `loaders` (map of name to [LoaderFile](#loaderfile)) — Where its rows come from, by name, in order: a later one may read an earlier one.
- `view` ([NodeKeys](#nodekeys)) — What it shows: a node. A query has none.
- `rail` ([NodeKeys](#nodekeys)) — A node drawn in the Details rail. Only on a page.
- `see_also` (list of [SeeAlsoFile](#seealsofile)) — Related pages: "See also" in the Details rail. Only on a page.

## NodeKeys

A node of `view` or `rail`: one of `stack`, `grid`, `switch`, `viz`, `embed`, `slot`, `markdown`, `component` or `action_point` says which, and every node also takes:

- `id` (text) — Its name in the page: unique, and what a link to the section names. Left out, it is the node's loader, page or kind.
- `title` (text) — Its heading.
- `description` (text) — What the section holds, in a sentence: the ⓘ beside its heading.
- `hide_title` (true or false) — Draw no heading; the title still names it for Contents and agents.
- `callout` (true or false) — Draw it as a panel that stands apart: the state of what the page is about, and what to do about it.
- `title_from` (text) — The column of its first row that is its heading.
- `icon` (text) — The icon beside a callout's heading, by lucide name.
- `collapsible` (true or false) — Its heading folds it.
- `collapsed` (true or false) — It starts folded (and is collapsible).
- `link` (text) — The page the arrow beside its heading opens (`<extension>/<slug>`; a bare slug is this extension's).
- `replaceable` (text) — A contract under which another extension may draw in its place.
- `size` (`small` or `wide` or `tall` or `full`) — Its size in a grid.
- `when` (map of name to list of text) — It shows only while the page's params say: `{ empty: [params] }` (every one is empty) or `{ not_empty: [params] }` (one is set).

`stack` and `grid` hold a list of nodes, `slot` the slot's name, `markdown` the
text, `action_point` the point's name (with `context`, what it is run about).

### A `viz` node

- `from` (text) — The loader its rows come from.
- `viz` (`table` or `list` or `icons` or `number` or `markdown` or `bar` or `line` or `treemap` or `flame` or `tree` or `timeline` or `spans` or `detail` or `sections` or `board` or `graph` or `matrix` or `walkthrough` or `steps` or `pager` or `code` or `diff` or `editor` or `hunks` or `form` or `approvals` or `settings` or `terminal` or `media` or `custom`, required) — How the rows are drawn (`references/view-nodes.md`).
  - `table`: Rows and columns.
  - `list`: One line per row: the first column (or the first `columns` entry) is the headline, the rest are secondary.
  - `icons`: Each row as its icon alone, side by side: the first `columns` entry's `icon`, its value the hover and accessible name, its `link` what a click opens. A small view of a list (a rail panel's collapsed view); an agent reads it as the list.
  - `number`: A single value: the first column of the first row.
  - `markdown`: The first row's text (`markdown: { text }`, else its first column), rendered as markdown; with an `edit` action, edited.
  - `bar`: Bars: `chart.x` labels, `chart.y` values.
  - `line`: A line over `chart.x` (a time or number), `chart.y` values, one line per `chart.series` value when set.
  - `treemap`: Nested rectangles, each node of the `hierarchy` sized by its size and coloured by its `color`; a node with children drills in.
  - `flame`: An icicle (flame) graph of the `hierarchy`: each level a row, each node as wide as its share of its parent; a node with children zooms in. Where a request's time went, which code holds the lines.
  - `tree`: Rows nested by `tree.parent` (a row's parent is the row whose `tree.id` it names; none, or one not in the result, is a root), each shown as `tree.label`.
  - `timeline`: Rows in time order (`timeline.at`), each shown as `timeline.label`, linked through `timeline.ref` when set.
  - `spans`: Rows as spans of time on a shared time axis: each from `spans.start` to `spans.end` (none: a moment), in its `spans.lane`, under its `spans.parent` span, coloured by `spans.tone`. A trace, a build's timings, a request's turns and tool calls; with one lane per subject and `tone` its state, a state band.
  - `detail`: The first row as label/value pairs (the displayed columns).
  - `sections`: One subsection per row, in row order: a heading (`sections.title`, linked through `sections.link`), the row's `columns` as a short facts list and its `sections.body` as markdown. The subsections are real sections of the page: in Contents (up to a cap), each with the viz's row actions.
  - `board`: The rows as cards in columns, one column per `group` value (its `values` first, in order, empty ones too); a card is drawn as a list row. A drag action moves a card between columns.
  - `graph`: Rows as the edges of a graph (`graph.source` → `graph.target`), laid out in layers: what depends on what, what caused what. A node click focuses its neighbours and, with `graph.select`, sets that param to the node; an edge that isn't `exact` draws dashed.
  - `matrix`: A grid of rows by columns, each cell coloured by its value (`matrix.row`, `matrix.column`, `matrix.value`): what touches what, at scale. A number is a step of the shared sequential scale, text a series colour; a repeated (row, column) adds its numbers. A cell click picks its row (a column's `select`) or follows the viz's link. At most 40 rows and 40 columns, the largest by total.
  - `walkthrough`: A guided walk through code: one step at a time (`walkthrough.title`, its `body` as Markdown), each beside the code its loader's `anchors` resolved in the reader's stream, marked when it changed since the step was written. Previous and Next, the arrow keys; `step` names the param that holds the step, so a link or a reload opens it.
  - `steps`: An ordered checklist: `steps.label`, with `steps.status` (`done`, `active`, `failed`, anything else pending).
  - `pager`: Links to the pages of a long result: Back, the page numbers and Next. `pager.param` is the page's `type: page` param it sets, `pager.total` the column of the first row holding how many rows there are in all. Nothing shows for one page.
  - `code`: Per row, the file `code.path` at revision `code.revision`, read-only, at full size: its `code.lines` marked and revealed, the editors side by side (scrolling together with `code.sync`).
  - `diff`: The first row's file `diff.path` between revisions `diff.from` and `diff.to`, at full size, read-only; `diff.lines` revealed on the newer side.
  - `editor`: The working tree's file `editor.path` (the first row's), edited at full size: its buffer shared with every tab showing it, saved through `oxplow.file.save`, `editor.lines` revealed.
  - `hunks`: Per row, the diff of the file `hunks.path` between the revisions `hunks.from` and `hunks.to` (`working`, `snap:<id>`, `<vcs>:<rev>`), read-only.
  - `form`: A form for command `form.command`: its fields from the command's input schema, prefilled from `form.defaults` (placeholders bound like an action's) and the query's first row, if the viz has one. Submitting runs the command as the viz.
  - `approvals`: The pending proposals an agent raised, each with Approve and Decline: core's consent component. The viz reads `v_command_proposal` itself and decides through the person-only path, so the viz needs no query beyond `SELECT 1`; its params `thread` (a thread ref) and `setting` (a config key) narrow the list.
  - `settings`: Standard registry-backed settings forms.
  - `terminal`: A terminal per row (`terminal.of`: an `oxplow/terminal` shell's URI or an `oxplow/agent_session`'s), kept running while hidden, at full size; `terminal.title` names it in the strip that picks among several; an agent row's `conversation` says what it is bound to.
  - `media`: Per row, the file `media.path` on `media.filesystem` at `media.revision`, shown as what it is — an image in the page, a PDF in a frame — at full size, from the file's bytes.
  - `custom`: The extension's own web component (`custom.component`), in a sandboxed frame; its rows are what it shows and what an agent reads (as a table).
- `columns` (list of [PageColumn](#pagecolumn)) — How each column of the rows is shown; left out, every column as it is.
- `empty` (text) — What it says when there are no rows.
- `hide_header` (true or false) — A table leaves out its header row.
- `fold` (true or false) — The rows start folded under a count; a click opens them.
- `lead` (text or `{ column: text, format: markdown or text }`) — A column whose first row's text is a paragraph under the heading: `lead: <column>`, or `lead: { column, format: markdown | text }`.
- `chart` ([VizChart](#vizchart)) — For `bar` and `line`: the columns it draws.
- `tree` ([VizTree](#viztree)) — For `tree`: the columns that nest the rows.
- `timeline` ([VizTimeline](#viztimeline)) — For `timeline`: when each row happened and what it says.
- `spans` ([VizSpans](#vizspans)) — For `spans`: the columns that place each row in time.
- `hierarchy` ([VizHierarchy](#vizhierarchy)) — For `treemap` and `flame`: how the rows nest and what sizes them.
- `walkthrough` ([VizWalkthrough](#vizwalkthrough)) — For `walkthrough`: what each step says.
- `pager` ([VizPager](#vizpager)) — For `pager`: the param it sets and the total it counts to.
- `graph` ([VizGraph](#vizgraph)) — For `graph`: the columns that make each row an edge.
- `matrix` ([VizMatrix](#vizmatrix)) — For `matrix`: the columns that place and colour each cell.
- `steps` ([VizSteps](#vizsteps)) — For `steps`: each step's text and status.
- `sections` ([VizSections](#vizsections)) — For `sections`: the columns of each row's subsection.
- `hunks` ([VizHunks](#vizhunks)) — For `hunks`: the file and the two revisions each row compares.
- `code` ([VizCode](#vizcode)) — For `code`: the file each row shows.
- `media` ([VizMedia](#vizmedia)) — For `media`: the image or PDF each row shows.
- `diff` ([VizDiff](#vizdiff)) — For `diff`: the first row's file and its two revisions.
- `editor` ([VizEditor](#vizeditor)) — For `editor`: the working tree's file the first row names.
- `terminal` ([VizTerminal](#vizterminal)) — For `terminal`: the columns of each row's terminal.
- `markdown` ([VizMarkdown](#vizmarkdown)) — For `markdown`: the column that is the text.
- `settings` ([VizSettings](#vizsettings)) — For `settings`: where its changes are saved.
- `form` ([FormSpec](#formspec)) — For `form`: the command it submits and the values it starts from.
- `custom` ([VizCustom](#vizcustom)) — For `custom`: the component and its props.
- `group` ([VizGroup](#vizgroup)) — For `list` and `table`: the rows under a heading per value.
- `emphasis` (text) — For `list`, `table` and `tree`: a column whose truthy value highlights the row.
- `reveal` (text) — For `list`, `table` and `tree`: a column whose truthy value marks the row and brings it into view.
- `single_line` (true or false) — For `table`: each row on one line, a long cell cut with "…".
- `chartable` (true or false) — For `table`: its rows are data a chart can draw, so the page offers Show as.
- `depth` (text) — For `list` and `table`: a column whose integer value indents the row.
- `edge` (text) — For `list` and `table`: a column whose value is a tone (`danger`, `warning`, …) drawn as a bar down the row's left edge.
- `actions` (list of [ActionFile](#actionfile)) — Commands it offers: on a row (`row: true`), or as buttons.

### `embed:`

- `page` (text, required) — The page drawn here (`<extension>/<slug>`; a bare slug is this extension's).
- `params` (map of name to `{ param: text }` or `{ from: text }` or any value) — Its params.

### `switch:`

- `param` (text, required) — The choice param whose value is the id of the child shown.
- `children` (list of [NodeKeys](#nodekeys), required) — The nodes it chooses from.

### `component:`

- `id` (text, required) — One of the extension's `custom_components`.
- `props` (any value) — Handed to the component as is.

## PageParam

A value the viewer (or an agent) can set when running the viz, bound into the query as `:name`.

- `name` (text, required) — Its name: `:name` in SQL, `{{param.name}}` elsewhere.
- `label` (text) — What the person reads beside it; left out, its name.
- `default` (true or false or number or text) — Used when the caller doesn't supply the param.
- `options` (list of [ChoiceOption](#choiceoption)) — The values it takes, when it's a choice: a panel shows them as a toggle in its header, a viz page as a select. Its `default` must be one; a run supplying another is refused.
- `options_from` (text) — A viz whose rows are the values it takes, when it's a choice whose options aren't fixed (`value`, `label`, optional `group` — the form `choices` contract): a slug of this extension, or `<extension>/<slug>`; a loaded viz has the whole id. The page runs it with the params it declares of the page's, so an `end` picker's viz can leave out what `start` is. Its options aren't known at load, so no `default` is needed and any text is taken. Exclusive with `options`.
- `type` (`text` or `choice` or `bool` or `date_range` or `branch` or `search` or `page`) — What it holds, and so how a page draws it. Left out, it is a `choice` when it has `options` or `options_from`, else `text`; a loaded viz always says.
  - `text`: Any value; a text box.
  - `choice`: One of its `options`; a select.
  - `bool`: True or false, bound as 1 or 0; a checkbox.
  - `date_range`: A span of time: a preset (`7d`, `all`) or `<from>..<to>` (dates or times, either end empty for open). Its own value is that text; the query also gets `:<name>_from` and `:<name>_to` (RFC 3339, NULL for an open end), a date's `to` the day after so the day counts.
  - `branch`: A branch's name, NULL for every branch; a select of the branches.
  - `search`: Text to look for, trimmed, NULL when empty; a box that applies as you type.
  - `page`: A page number of a long result, 1 first; its `size` rows a page. The query also gets `:<name>_limit` (the size) and `:<name>_offset` (the rows before the page). Always `role: view`: a `pager` viz sets it, and each page is an entry to come back to.
- `role` (`resource` or `filter` or `selection` or `view`) — What it is to the page, and so where it rides in the page's URI: a `resource` (the default) names what the page shows, in the URI's `?`; `filter` narrows how it shows it, in the URI's `#` view. A `selection` follows from the columns and is never written: a param a column of the viz (or of a part of the page) selects, in the view too, unless the page declares it `view` (that stays). A loaded viz always says.
  - `resource`: Names what the page shows (its URI's `?`); a control in the page's rail whose change opens another resource.
  - `filter`: Narrows how the page shows it (its URI's `#` view); a control in the page's rail whose change replaces the view.
  - `selection`: The row a click picked; the rail shows that row, never an input.
  - `view`: State the page or the system sets (its URI's `#` view, like a filter), never a person: the rail does not draw it.
- `presets` (list of text) — A `date_range`'s quick picks, of `1d 2d 3d 7d 30d 90d all`; the default is `1d 7d 30d all`.
- `size` (number) — A `page`'s rows per page (20 unsaid).

## ActionFile

A viz action as written in a viz file.

- `id` (text, required) — Unique within the viz.
- `label` (text, required) — What it says.
- `command` (text) — The command it runs (`oxplow.thread.mark`). One of `command` or `open`.
- `open` (text) — Instead of a command: the column of the row (the page's, the viz's or the row's own) that holds the URI to open. No command runs.
- `point` (text) — Instead of a command: an action point; the command that answers it for the `context` runs. `command` then names which, when several do.
- `input` (any value) — The command's input; `{{param.<name>}}` / `{{row.<column>}}` bound.
- `context` (any value) — With `point`: the point's context, bound as `input` is.
- `row` (true or false) — Offered on each row (right-click), `{{row.*}}` bound to it.
- `group` (text) — The `group` heading (its `by` value) it's a button in.
- `form` (true or false) — Open the command's form, starting from `input`, instead of running.
- `fixed` (list of text) — A form action's fields that keep `input`'s values (shown, not editable).
- `fields` (list of text or [FormFieldSpec](#formfieldspec)) — A form action's fields as the person sees them: the only ones shown, in this order, each a name or `{ name, label, help }`.
- `about` (text) — A row action's form: the row's column that says what it is about.
- `choices` (map of name to text or [ChoiceSpec](#choicespec)) — A form action's fields picked from a list: field → the viz whose rows are its choices.
- `then` (`open` or `replace` or `stay` or `close`) — What becomes of the viz's page when the command opens one: `open` (default), `replace`, `stay` or `close`.
  - `open`: The page opens in this tab; Back returns to the viz's page.
  - `replace`: The page takes this tab and the viz's page leaves its history: Back never returns to a submitted form. A page that can't live in a tab (an agent session) closes this one and is focused.
  - `stay`: Nothing opens; the viz's page stays (a form for the next entry).
  - `close`: The viz's page closes (it showed what the command removed).
- `when` (text) — A row action's column: offered only on rows where it is truthy.
- `enabled` (text) — A button over one row, pressable only while this column is truthy (`when` hides it, this disables it).
- `fact` (text) — The column of a `detail` whose line it is drawn on.
- `primary` (true or false) — The row action a click on the row runs.
- `prominent` (true or false) — A page action shown as a button in the nav bar, not in its ☰.
- `submenu` (text) — The ☰ submenu a page action is in.
- `icon` (text) — The icon drawn for it.
- `drag` (true or false) — A row action a drop runs, binding where the row landed.
- `bulk` (true or false) — Offered for every marked row at once.
- `key` (text) — The key that runs it on the cursor (or marked) rows.
- `edit` (true or false) — The Save of a `markdown` viz's editor: the text fills the field bound to `{{row.<the text column>}}`.
- `all` (true or false) — A whole-viz action over every row the viz shows: offered only while there are rows.
- `options_from` (text) — A row action that is one entry per row of this page's loader of that name (`value`, `label`, `group`?): `{{option.value}}` / `{{option.label}}` the one pressed.
- `current` (text) — With `options_from`: the row's column holding its option now.
- `also` (list of text) — A form action's other actions, as buttons in its form.
- `submit` (text) — A form action's submit button, when its label is the wrong verb.
- `help` (text) — Its hover, for a person.

## AlertFile

`alert:` as written in a viz file (snake_case keys).

- `min_rows` (number) — It fires at this many rows or more. This or `column`.
- `column` (text) — The column of the first row watched, with `above` or `below`.
- `above` (number) — It fires when the column is more than this.
- `below` (number) — It fires when the column is less than this.
- `label` (text) — What the badge says; left out, the row count or the column's name.

## PageAnswer

A question a page answers, with the params that answer it: what an agent finds the page by, what the person is offered (on the pages of `about`'s resource), and a test of the page.

- `question` (text, required) — The question, as a person asks it.
- `about` (text) — The resource type whose pages offer it (`oxplow/file`).
- `params` (map) — The page's params that answer it.
- `skill` (text) — The shipped skill whose text must name what the page reads (oxplow's own extensions).

## Badge

What a page's badge counts: a loader's first row's `column` (else its first), or its row count when the column isn't a number.

- `loader` (text, required) — The loader it counts.
- `column` (text) — A column of its first row that is the count; left out, its first. One that is no number counts the rows.

## ContentFile

A resource page's `content:` key.

- `text` (true or false) — Read a file's text too.
- `max_bytes` (number) — The most bytes of the text read.

## LoaderFile

- `sql` (text) — A read-only query over the published datasets: the page's params as `:name`, an earlier loader as a table of its name.
- `command` (text) — A read-only command whose result is the rows.
- `args` (map of name to `{ param: text }` or `{ from: text }` or any value) — With `command`: its input.
- `items` (text) — With `command`: the field of its result whose list is the rows; none: the result itself.
- `page` (text) — Another page, whose loader `loader` gives the rows.
- `loader` (text) — With `page`: which of its loaders.
- `params` (map of name to `{ param: text }` or `{ from: text }` or any value) — With `page`, that page's params; with `sql`, more values to bind.
- `rows` (list of map) — The rows, written here.
- `parse` (text) — Read one text as rows: `csv`, `tsv`, `json` or `yaml`.
- `text` (`{ param: text }` or `{ from: text }` or any value) — With `parse`: where the text comes from.
- `file` (text) — With `parse`: a file of the project to read, in place of `text`.
- `grep` ([GrepFile](#grepfile)) — The lines of the project's files that match a pattern.
- `columns` (list of [PageColumn](#pagecolumn)) — How its columns are shown, for every node that reads it.
- `reads` (list of text) — With `command`: the datasets it reads, so it runs again when they change.
- `refresh` (`manual` or `{ every: text }`) — When a loader that reads outside the datasets runs again: `manual`, or every so often (`30s`).
- `empty` (text) — What a node says when it has no rows.
- `live` (text) — A column of URIs: a row whose URI names something that is gone is left out.
- `anchors` (text) — A column of anchors (a symbol or a file's lines) resolved in the reader's stream: each row gains `anchor_path`, `anchor_from`, `anchor_to` and `anchor_state`.

## NodeKeys

The keys every node takes, beside the one that says what it is (`NODE_KINDS`) and that one's own.

- `id` (text) — Its name in the page: unique, and what a link to the section names. Left out, it is the node's loader, page or kind.
- `title` (text) — Its heading.
- `description` (text) — What the section holds, in a sentence: the ⓘ beside its heading.
- `hide_title` (true or false) — Draw no heading; the title still names it for Contents and agents.
- `callout` (true or false) — Draw it as a panel that stands apart: the state of what the page is about, and what to do about it.
- `title_from` (text) — The column of its first row that is its heading.
- `icon` (text) — The icon beside a callout's heading, by lucide name.
- `collapsible` (true or false) — Its heading folds it.
- `collapsed` (true or false) — It starts folded (and is collapsible).
- `link` (text) — The page the arrow beside its heading opens (`<extension>/<slug>`; a bare slug is this extension's).
- `replaceable` (text) — A contract under which another extension may draw in its place.
- `size` (`small` or `wide` or `tall` or `full`) — Its size in a grid.
- `when` (map of name to list of text) — It shows only while the page's params say: `{ empty: [params] }` (every one is empty) or `{ not_empty: [params] }` (one is set).

## SeeAlsoFile

A `see_also:` entry as the page file holds it.

- `page` (text) — A page to link to.
- `params` (map of name to `{ param: text }` or `{ from: text }` or any value) — With `page`: its params.
- `from` (text) — Instead of `page`: a loader with a link per row (`title`, `uri`, `description`?).

## PageColumn

How one result column is shown.

- `key` (text, required) — Result column name.
- `label` (text) — Header text; defaults to `key`.
- `link` ([ColumnLink](#columnlink)) — The page its cells open.
- `unit` (text) — A column of the same row holding this one's unit (`ms`, `%`, `lines`): a number shows as a metric value in it.
- `icon` (text) — A column of the same row naming an icon drawn before the cell (`done`, `in_progress`, `epic`, `knowledge`, …; a fixed vocabulary, an unknown name draws none).
- `tone` (text) — A column of the same row naming the cell's tone: `accent`, `success`, `warning`, `danger` or `muted` (anything else is plain).
- `badges` (text) — A column of the same row holding short labels drawn as pills before the cell's text (a commit's branches and tags): a JSON array, each element a string or `{ "text": …, "tone"?: …, "hint"?: … }`, as `marks` reads. An agent reads them as a column of their own, after this one.
- `width` (number) — Its width in pixels; the columns without one share the rest.
- `format` (`date` or `datetime` or `relative` or `bytes` or `duration` or `integer` or `percent` or `sparkline` or `badge` or `snippet` or `markdown` or `items` or `marks` or `lanes` or `source`) — How its value reads; else as the query returned it (a timestamp in local time, a number with its `unit`).
  - `date`: A timestamp's date.
  - `datetime`: A timestamp's date and time.
  - `relative`: A timestamp as how long ago (`3 h ago`).
  - `bytes`: A byte count (`1.2 MB`).
  - `duration`: Milliseconds as a duration (`1.4 s`, `3 m`).
  - `integer`: A whole number with separators (`12,345`).
  - `percent`: A fraction 0–1 as a percentage (`42%`).
  - `sparkline`: A series (a JSON array of numbers) as a small line, with its latest value.
  - `badge`: A short value as a pill, in the column's `tone`.
  - `snippet`: A search hit's snippet (`oxplow.search.find`'s `snippet`): its text, each match between « and » drawn marked, the marks never shown. An agent reads the text without them.
  - `markdown`: Inline markdown (a description's `first_sentence`), drawn on its line: emphasis, code and links (a wikilink opens its page, by its title); a block's marks unwrap. An agent reads it as written.
  - `items`: A list of items (a JSON array): each element is a string or `{ "text": …, "hint"?: …, "uri"?: … }`, drawn inline separated by ` · `; `hint` is the item's hover text, `uri` makes it a link. An agent reads them joined by ` · `, a hint in parentheses.
  - `marks`: Short marks (a JSON array): each element is a string or `{ "text": …, "tone"?: …, "hint"?: … }`, drawn as small tight letters, each in its own `tone` (`accent`, `success`, `warning`, `danger`, `muted`) — a file's A/M/D, a change's `+3 −1`. `hint` is the mark's hover. An agent reads them joined by spaces, a hint in parentheses.
  - `lanes`: The lanes of the graph the rows form, as `git log --graph` draws them: the column's value is the row's id and `parents` names the column of its parents' ids. For a `table`, whose rows are drawn in the order given, each child before its parents. An agent reads no lanes.
  - `source`: Who caused it (a JSON object `{ "kind": "agent" | "you" | "extension" | "page", "label": …, "uri"?: … }`): a small chip with the kind's icon, a link when it has a `uri` (an agent's thread, an extension's page). An agent reads `<kind> <label>` (`agent in <label>`; "You" alone).
- `highlight` (text) — A param of the viz: the cell's text is drawn with every case-insensitive occurrence of its current value marked.
- `select` (text) — A param of the viz that clicking a row sets to this column's value, re-running what reads it (a document's other sections): master and detail. The row whose value it holds is drawn selected. A param the page declares `role: view` (a walkthrough's `step`) keeps that role: its mark clicks set it without making it a selection.
- `expand` (text) — A viz (`<slug>` of this extension or `<extension>/<slug>`) the row opens into: run with the row's values (the params it declares), its result drawn under the row.
- `when` (text) — A column of the same row that must be truthy (not null, 0, `""` or false) for a `detail` to draw this fact: a merge's second parent only on a merge. The same word, with the same rule, as an action's.
- `parents` (text) — For `format: lanes`: the column of the same row holding its parents' ids (a JSON array, first parent first).

## VizChart

Which result columns a chart viz draws from.

- `x` (text) — The column along the bottom: a label, or a time for `line`.
- `y` (text) — The column of the value drawn.
- `series` (text) — `line` only: a column whose values each get a chart of their own.
- `targets` (text) — `line` only: a column whose values each draw a horizontal target line across the chart (a metric's target, a budget).
- `select_range` (text) — `line` only: a `date_range` param of the viz that dragging across the chart sets to the span dragged (`<from>..<to>`, RFC 3339), the span drawn shaded while the param holds it: a brush that narrows what the page's other nodes read.

## VizTree

`tree` viz: which columns nest the rows.

- `id` (text) — The column of the row's id, which a child's `parent` names.
- `parent` (text) — The column of its parent's id; none: at the top.
- `label` (text) — The column of its text.
- `path` (text) — A tree over paths, in place of `id`/`parent`/`label`: each row a file (or a folder), its folders made from its path, a folder that holds one folder and nothing else joined with it (`a/b`). A lazy one reads id, parent and label from it alone.
- `status` (text) — A column of core's change statuses (`added`, `modified`, `deleted`, `renamed`, `untracked`, `conflicted`), each row's drawn as a coloured letter at its end (A M D R U C); a made folder shows the marks of what is under it.
- `value` (text) — The column a row's value reads from, beside its label: one line, the whole of it on hover.
- `count` (text) — The column of how many a row holds, drawn `(n)` beside its label.
- `lazy` (text) — A lazy tree: the viz param a branch's children are read with. The run's rows are one level (the param's `default` is the top level); a branch opens by running the viz again with the param set to the row's `id`, its rows spliced under it. Needs `branch`.
- `branch` (text) — A lazy tree's rows that open: the column that is truthy on them. A row with children in the result nests them as an eager tree does.

## VizTimeline

`timeline` viz: when each row happened and what it says.

- `at` (text) — The column of when it happened.
- `label` (text) — The column of what it says.
- `uri` (text) — A column holding the URI each entry links to.

## VizSpans

`spans` viz: which columns place each row on the time axis.

- `start` (text) — When it began (a time, or a number of ms). A row with none isn't drawn, and the viz says how many.
- `end` (text) — When it ended; none (a moment, or one still open) draws a marker.
- `label` (text) — Its text, on the bar and in its hover.
- `lane` (text) — The row of the chart it is drawn in (a subject: the agent, the tests, a worker); none: one lane.
- `id` (text) — Its id, which a child's `parent` names.
- `parent` (text) — The span it is part of: drawn under it, in its lane.
- `tone` (text) — What colours it: a tone (`accent`, `success`, `warning`, `danger`, `muted`) as is, any other value a chart series colour per value.
- `uri` (text) — A column holding the URI a span opens.
- `select_range` (text) — A `date_range` param of the viz that dragging across the lanes sets to the span dragged, drawn shaded while the param holds it (a drag on the time axis zooms instead).

## VizHierarchy

`treemap` and `flame` vizes: how the rows nest and what sizes them.

- `path` (text) — A `/`-separated path: its folders are the nodes above it (a file tree, a module path). Exclusive with `id` and `parent`.
- `id` (text) — The node's id, which a child's `parent` names.
- `parent` (text) — Its parent's `id`; none, or one not in the result: a root.
- `label` (text) — Its text; else the path's last part, else the id.
- `size` (text) — Its size: a node is the larger of its own size and its children's sum (a turn's time holds its calls'; a folder has none of its own).
- `color` (text) — What colours it: a number on a sequential scale (a folder takes its leaves' size-weighted mean), any other value a series colour.

## VizWalkthrough

`walkthrough` viz: what each step says. The code beside it is its row's `anchor_path`, `anchor_from`, `anchor_to` and `anchor_state`, which a loader's `anchors: <column>` adds.

- `title` (text) — The step's title.
- `body` (text) — What the step says, as Markdown.
- `step` (text) — A param of the viz holding the step shown (0-based), so a link or a reload opens that step; none: the first step, kept in the view.

## VizPager

`pager` viz: the page param it sets and the column of its total.

- `param` (text, required) — The page's `type: page` param.
- `total` (text) — The column of the first row holding how many rows there are.

## VizGraph

`graph` viz: which columns make each row an edge.

- `source` (text) — The node the edge leaves (its id and label).
- `target` (text) — The node it reaches.
- `label` (text) — Its text, on the edge and in the agent's text.
- `weight` (text) — How heavy it is (a count): a thicker line.
- `certainty` (text) — How sure it is: anything but `exact` (or none) draws dashed and reads as approximate.
- `source_group` (text) — The cluster the source and the target are drawn in.
- `target_group` (text) — The same for the target.
- `select` (text) — A param of the viz a node click sets to the node's id.

## VizMatrix

`matrix` viz: which columns place and colour each cell.

- `row` (text) — The row a cell is in (its label on the left).
- `column` (text) — The column a cell is in (its label on top).
- `value` (text) — What colours the cell: a number (the shared sequential scale) or text (a series colour each).
- `label` (text) — The cell's text; the value when absent.
- `square` (true or false) — The rows and the columns are the same keys in the same order (the union of both, first seen), so the diagonal is a key with itself.

## VizSteps

`steps` viz: each step's text and status.

- `label` (text) — The column of the step's text.
- `status` (text) — The column of its status.

## VizSections

`sections` viz: the columns of each row's subsection. The row's other displayed `columns` are its facts.

- `title` (text) — The column holding the heading's text.
- `id` (text) — A column holding a stable key for the row, which names its subsection: `id` when the result has one, else the title.
- `link` (text) — A column holding a URI the heading's arrow opens.
- `body` (text) — A column of markdown drawn under the heading and the facts.
- `group` (text) — A column whose value groups the rows: rows with the same value (in the order each first appears) go under one heading, a section one level above the rows' subsections. A row with no value is drawn outside any group, at the groups' level.
- `group_link` (text) — A column holding a URI the group heading's arrow opens (read from the group's first row).

## VizHunks

`hunks` viz: the file and the two revisions each row diffs.

- `path` (text) — A column holding the file's path.
- `from` (text) — A column holding the older revision.
- `to` (text) — A column holding the newer revision.

## VizCode

`code` viz: the file each row shows, read-only, at a revision; the lines it marks and reveals; whether the editors scroll together.

- `path` (text) — A column holding the file's path.
- `filesystem` (text) — A column holding the filesystem's id; none or empty, the local one.
- `revision` (text) — A column holding the revision, the filesystem's own word; none or empty, its current content (the working tree locally).
- `lines` (text) — A column holding `12-40` (or `12`): the lines marked and revealed.
- `sync` (true or false) — Several rows' editors scroll together, each from its marked lines.

## VizMedia

`media` viz: the file each row shows as what it is (an image, a PDF), on a filesystem at a revision.

- `path` (text) — A column holding the file's path.
- `filesystem` (text) — A column holding the filesystem's id; none or empty, the local one.
- `revision` (text) — A column holding the revision, the filesystem's own word; none or empty, its current content (the working tree locally).

## VizDiff

`diff` viz: the first row's file, between two revisions, at full size.

- `path` (text) — A column holding the file's path.
- `from` (text) — A column holding the older revision.
- `to` (text) — A column holding the newer revision.
- `lines` (text) — A column holding a line (or `12-40`: its start) to reveal on the newer side.
- `base` (text) — A column naming the older side as the header says it (`vs HEAD`); else the `from` revision, shortened.

## VizEditor

`editor` viz: the working tree's file the first row names, and the lines it reveals.

- `path` (text) — A column holding the file's path.
- `filesystem` (text) — A column holding the filesystem's id; the editor edits only the local working tree, so any other is shown as a refusal.
- `lines` (text) — A column holding `12` (or `12-40`: its start): the line revealed.
- `blame` (text) — A column that, truthy, opens the file with its git blame shown (Git ▸ Annotate with Git Blame from outside the editor).

## VizTerminal

`terminal` viz: the columns of each row's terminal.

- `of` (text) — Its URI: an `oxplow/terminal` or `oxplow/agent_session`.
- `title` (text) — A column holding the text over it.
- `conversation` (text) — What the agent is bound to; a change opens it again.
- `thread` (text) — The agent's thread (its URI): where its Escape interrupt is logged.

## VizMarkdown

`markdown` viz: which column of the first row is the text. Without it, the first column. A viz with an `edit` action names it: the text is what the editor saves. `base` is a column holding the URI the text came from (a file's): the desktop resolves the text's relative links and images against that file's folder, on its filesystem and revision.

- `text` (text) — The column of the first row that is the text; left out, the first.
- `base` (text) — A column holding the URI the text came from: its relative links and images are read from that file's folder.

## VizSettings

`settings` viz: with `level`, every change it saves goes to that level (an extension page's "for this project" settings) and it offers no level choice; without, a person chooses per setting.

- `level` (`local` or `project` or `global`) — Every change it saves goes to this level, and it offers no choice of one.
  - `local`: This person's override for this project (`<state>/local.yaml`).
  - `project`: The project's shared value (`.oxplow/project.yaml`).
  - `global`: The person's default across projects (`global.yaml`).

## FormSpec

`form` viz: the command it submits and the values it starts from.

- `command` (text) — The command it submits.
- `defaults` (any value) — Input values the form starts with (`{{param.x}}` placeholders bound).
- `fixed` (list of text) — Fields shown but not editable: their values are `defaults`', imposed again on submit (an item's `ref`).
- `mode` (`create` or `edit`) — Whether it gathers something new (`create`) or edits what is saved (`edit`: Save when changed, Discard).
  - `create`: Gathers something new; after a submit it starts again.
  - `edit`: Edits what is saved: it starts from the saved values, Save is offered only when changed, and Discard puts them back.
- `fields` (list of text or [FormFieldSpec](#formfieldspec)) — The fields to show, in order: a name, or `{ name, visible_if, secret }`. The rest keep their starting values and are submitted with them. None: every field.
- `choices` (map of name to text or [ChoiceSpec](#choicespec)) — Fields picked from a list: each names a viz (`<extension>/<slug>`) run with the form's params, whose rows are the choices (`value`, `label`, optional `group`).
- `then` (`open` or `replace` or `stay` or `close`) — What becomes of the page after a submit whose command opens one.
  - `open`: The page opens in this tab; Back returns to the viz's page.
  - `replace`: The page takes this tab and the viz's page leaves its history: Back never returns to a submitted form. A page that can't live in a tab (an agent session) closes this one and is focused.
  - `stay`: Nothing opens; the viz's page stays (a form for the next entry).
  - `close`: The viz's page closes (it showed what the command removed).
- `again` ([FormAgain](#formagain)) — A second submit: it runs the same command, then the form starts again with the `keep` fields' values carried over.
- `submit` (text) — Its button, when the node's title is the wrong words for it (a tab named for what it gathers, a button for what it does). None: the node's title.

## VizCustom

A `custom` viz's component and the props it starts with.

- `component` (text) — One of the extension's `custom_components` ids.
- `props` (any value) — Handed to the component as is.

## VizGroup

`group` on a `list` or `table`: the rows under a heading per distinct value of `by`, in the order each first appears; `link` makes the heading a link, read from the group's first row.

- `by` (text, required) — The column whose value groups the rows (not shown as a cell).
- `link` ([ColumnLink](#columnlink)) — The heading's arrow (its page); `from` defaults to `by`.
- `values` (list of text) — The groups in this order, shown even when no row has the value (an empty board column is still somewhere to drop); values the rows have beyond these follow, in the order each first appears.
- `labels` (map of name to text) — The heading to show for a value, where the value itself (what a drop binds as `{{group.value}}`) reads badly: `in_progress: In progress`. A value with none shows as it is.
- `compact` (map of name to number) — A list drawn compact (a rail panel): the rows a group shows, by value (`Ready: 2`), then "+N more" after it, which grows the panel (as the list's own "+N more" does). A group not named shows every row, and the list isn't cut at the panel's row cap.
- `grown` (map of name to number) — The same, for a panel grown to the whole rail: there "+N more" opens the page the panel's header opens. A page shows every row.

## ChoiceOption

One value a choice param takes, and what the viewer sees for it.

- `value` (text, required) — The value the param takes.
- `label` (text, required) — What the person sees for it.
- `icon` (text) — An icon oxplow draws, by lucide name: where the choice is a panel header's toggle, the option is that icon alone, its label the hover.

## FormFieldSpec

- `name` (text, required) — The field of the command's input.
- `label` (text) — What the person reads over the field; absent, the schema's `title`, else the name humanized (`native_rename` → "Native rename").
- `help` (text) — A line under the field, written for the person. Absent, none: the command's schema `description` is for agents and is never shown.
- `visible_if` (map of name to list of true or false or number or text or true or false or number or text) — Shown only while each named field's value is one of these; hidden, it is neither required nor submitted.
- `secret` (true or false) — Masked, never kept in a draft, and blank leaves it out of the input; the command must keep it out of its record (`unrecorded`).
- `from` (text) — An object field whose children are the rows of this viz (`<extension>/<slug>`: `name`, `title`, `kind` of `enum`, `text` or `number`, `values`, `read_only`), run with the form's params. The field's value is the object of those children; it is read again when the viz's data changes.

## ChoiceSpec

- `from` (text, required) — The loader (`<extension>/<page>#<loader>`) or viz whose rows are the choices: `value`, `label` and an optional `group`.
- `params` (map) — Its params, bound as the form's input is.
- `open` (true or false) — The choices are suggestions: the person may type another value.

## GrepFile

A `grep` loader's keys.

- `files` (text, required) — The files it searches: a glob from the project root.
- `match` (text, required) — A regular expression; each named group is a column.
- `max` (number) — The most rows it returns.
- `multiline` (true or false) — The pattern sees the whole file, so a match may span lines.

## ColumnLink

Makes a column's cells link to a page.

- `kind` (`file` or `knowledge` or `commit` or `request` or `metric` or `page` or `diff-at` or `compare`, required) — What the value names.
  - `file`: `oxplow:oxplow/file?path=<path>`; the value is a repo-relative path.
  - `knowledge`: A knowledge page; the value is its URI (`oxplow:oxplow/knowledge?id=<id>&store=<store>`).
  - `commit`: A git commit; the value is a sha.
  - `request`: A request's Changes page; the value is a request id (`v_request.id`, or `req<id>`).
  - `metric`: A metric's page; the value is a metric key.
  - `page`: Any oxplow page by its tab id (`oxplow:oxplow/task?id=<id>&provider=oxtask`, `oxplow:oxplow/commit?sha=<sha>`, `oxplow:oxplow/page?page=git-dashboard`, …), e.g. `v_page_visit.page_id`.
  - `diff-at`: A file's diff within a change: the value is the path; `line`, `base` and `head` name the columns holding the line and the change's `base_revision` / `head_revision` (join `v_change`).
  - `compare`: Two line ranges side by side: the value is `path:start-end|peer:start-end`; `head` names a column with the revision to read (`working`, `snap:<id>`, `git:<rev>`; the working tree if absent).
- `from` (text) — Result column holding the target id. Defaults to the column itself.
- `line` (text) — For `file` / `diff-at`: result column holding a line number to open at.
- `base` (text) — For `diff-at`: column holding the older side's label.
- `head` (text) — For `diff-at` / `compare`: column holding the newer side's label.

## FormAgain

A form's second submit (Save and Another).

- `label` (text, required) — Its button.
- `keep` (list of text) — The fields whose values the next entry starts with; the rest start from the form's defaults.
