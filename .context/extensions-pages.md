# Extensions: The page format

The page YAML: metadata, params, loaders, view nodes, actions, checks, custom component nodes, agents; plus change links and page layout. Part of the extensions docs; the terms and the index of docs are in [extensions.md](./extensions.md).

## What works today: Change links and page layout

- **Change links.** `diff-at` (`from` path, optional `line`, `base` and
  `head` columns holding the change's labels; join `v_change`) opens that
  file's diff between the two sides (commit shas / `HEAD` → git refs,
  `working tree` → disk, `snapshot N` → that snapshot, so a request's
  change links too). `compare` takes
  a `path:start-end|peer:start-end` value (build it in SQL) plus an
  optional `head` version column and opens the side-by-side
  `duplicate-block` page, which is the general compare page (two `code`
  rows with `sync: true`).
  Both URIs carry their whole spec, so the window's `handleOpenPage` (`window/useWindowOpeners.ts`) and
  in-tab navigation register them directly.

- **A page keeps one shape whatever its data holds.** In a `stack`, every
  titled section stays, with or without rows: an empty viz draws its own
  `empty:` line under its heading ("No notices.", `viz-empty`), an
  embedded or mounted page the same under its title. Nothing folds into
  a closing "Nothing found" line and no section is left out for being
  empty, so the person finds each thing where it always is. Every titled
  section therefore carries an `empty:` worth reading (`empty: ''` is
  for a stand-in only: a hidden-title replaceable target). A whole-viz
  button that needs no rows (an Add, a New…) is drawn either way; one
  over every row it shows (`all: true`: a Clear, a Retry all) is offered
  only while there are rows (`offeredWholePage`). Those buttons close the
  section, under its rows, never over them (`PartButtons`).

## Pages

A **page** is a user- or agent-built way of looking at your work: named
SQL queries over the semantic layer, plus a tree of nodes that shows them.
(Not "view", which is taken by the SQL `v_*` views.) A page is one file in
an extension; its id is `<namespace>/<slug>`. The extension manifest lists
no pages: the folders are the list. A source with the old `lenses/` folder
does not load.

**Three kinds, by folder** (`PageKind`, `pages/schema.rs`; one `Page`
struct with a `kind`, so the runner, the text rendering, open runs,
embeds and fixtures serve all three):

| Kind | Folder | What it is | Takes |
|---|---|---|---|
| **page** | `pages/` | a page with a tab and a URL; in the launcher when it has a `category` | everything below |
| **part** | `parts/` | drawn only inside a host — an `embed` node, a slot mount or replacement, a panel's body / collapsed / count / badge, a row's `expand`; no tab | `title`, `description`, `params`, `loaders`, `view`, `actions`, `alert`, `badge`, `needs` |
| **query** | `queries/` | rows other pages read — a param's `options_from`, a form's `choices` / field `from`, a `{ page, loader }` loader; no view | `title`, `description`, `params`, `loaders`, `tool`, `needs` |

A key a kind doesn't take is a load error naming what the file is and who
takes the key (`kind_problem`, the `KIND_KEYS` table: one row per key). A
query's loaded `view` is a `table` over its **last** loader, synthesized,
so a reference to it with no `#<loader>` means that loader
(`Page::default_loader`; a page's is its first). `Page::file()` is
`<folder>/<slug>.yaml`. A slug may live in one folder only: one in two is
neither (`page.slug_in_two_folders`, both dropped).

The reader's guide is `docs/guide/pages.md`; the agent's is the shipped
`oxplow-extension` skill (`references/page-format.md`, `loaders.md`,
`view-nodes.md`, and every key in `page-keys.md`, which is made from the
parser's structs and their doc comments: `pages/page_keys_tests.rs` fails on a
key with no doc or a file out of date, and `OXPLOW_UPDATE_PAGE_KEYS=1` writes
it). `.context/pages-and-tabs.md` "Page files" covers how the
desktop draws one. This section is the contract: what a page file takes,
and what loads, runs and checks it.

**Three parts** (`pages/schema.rs`, `parse_page`; `deny_unknown_fields`, so
a typo is an error at the line):

- **Metadata**: `title` (required), `description`, `label`, `icon`,
  `category`, `keywords`, `params`, `for` / `accepts` / `default` /
  `pinned` (a renderer), `refresh`, `width`, `needs`,
  `actions`, `alert`, `tool`, `answers`, `badge`, `see_also` (a part and a
  query take a subset: "Three kinds, by folder" above).
  A page's `description` says what the page is (what it shows, for
  what, over which scope and order), not what you can do on it. A page
  whose purpose is an action (a form to file an item) may name that action; never list UI mechanics ("drag
  to reorder", "☰ for the rest") or the actions on offer.
- **`width: full | reading`** (a page only, optional): how wide the body
  is drawn. Absent, the page's views decide (`Page::wide_by`, one rule in
  Rust, `Viz::wide`): a `grid`, or a `matrix`, `graph`, `walkthrough`,
  `spans`, `treemap`, `flame`, `code` or `board` viz (or a viz that fills
  the page: a diff, editor, terminal, embed, media) in its view makes it
  full width; anything else is a reading column. The key overrides that
  either way; set it only to override. `Page.layout` is the result, sent
  to the window (`PageRun.page`), and `oxplow_run_page`'s text says it when
  full (`Layout: full width (matrix)`; a wide view inside an embed says
  `(matrix, in embed <id>)`). A page that is one `component`, or has a custom viz
  whose component sizes `fill`, is full width too, and `width: reading` wins
  over every wide view (the check warns). `expand` and `node` are reserved view
  keys like `section`: a param may not take the name. A full-width page's rail is a
  drawer behind a Details button and its Contents a nav-bar menu
  ("A page's controls are in its rail" in usability.md). The check
  `page.layout` warns when `width: reading` is set on a page whose view
  is wide: the wide view gets a narrow column.
- **`loaders:`**: named loaders ("Loaders" below).
- **`view:`**, and an optional `rail:`: a tree of nodes ("View nodes").

Where it lives, and what is loaded:

- **Origin** (`Page.origin`, `PageProvenance`): its `extension`, the
  `running` file (a deployment's copy in the store, or the source when
  loaded from it), the `deployment` hash, `bundled`, and `source` — the
  project-relative file to edit, none when no source is here (filled per
  extension by `locate`). An agent edits `source`, never `running`: the
  next deploy replaces the copy. `oxplow_get_open_page` adds `outOfDate`
  (`PageProvenance::out_of_date`, read from the files now: the source
  changed after the deployment was made). `v_page` has `source`, not the
  running path, and `running_uri` (V123; `PageProvenance.running_uri`, filled in `locate` by
  `filesystems::extensions::page_running_uri`, the one builder): the file URI of the running copy,
  `oxplow:oxplow/file?path=<extension>/pages/<file>&rev=<hash>&filesystem=oxplow:extensions`
  (built with `file_uri_at` from `origin.deployment`, so it pins the copy a
  redeploy replaces); NULL when the extension runs no deployment (read from
  its source, undeployed, not here). The same files are served by the
  `oxplow:extensions` filesystem (filesystems.md); `locate` and that
  filesystem both take the running hash from `Deployment::hash`. A deployed extension's errors and warnings name its source
  files, so they say what to edit.
- **Definition in About this page** opens the page's running file (`v_page.running_uri`)
  drawn as foundation's `definition` page, a display mode of a page's YAML
  file (`for: oxplow/file`, `accepts.content` over `oxplow.page.describe`):
  the page part by part (where it comes from, params, loaders, nodes,
  actions, answers), with its Source a link to the
  same running copy in the Text view (the raw YAML). A page with no running copy has no Definition row
  (pages-and-tabs.md).
- **An inline page** (`parse_inline_page`: a markdown ` ```oxplow-page `
  block) only reads: no `command` loaders, no actions, forms, terminals,
  editors, components or slots. An agent's `oxplow_show_page { spec }` is a
  **temp page** (`parse_temp_page`): the same rules, `for:` refused, kept as
  the page file `<id>.yaml` on `oxplow:temp` and run as `temp/<id>`.

### Metadata

- `label` is the tab's name: `{{param.x}}` and `{{row.col}}` (the first
  authored loader's first row, else `content`'s), filters `|short`, `|basename`, `|url`. Any other
  `{{…}}` is refused (`label_refs`).
  A label that shortens a path with `{{param.x|basename}}` (Editor, Directory, Diff) is
  also the tab's hover: the whole path (`tabHint`, `WindowTab.hint`).
  A label whose every `{{…}}` is empty is the page's title, not its other
  words alone: Git History's `'{{param.path|basename}} history'` is
  "Git History" with no path (`tabLabel`).
  Check warns (`page.label_column`) when a `{{row.col}}` names a column the
  first loader's dry run doesn't return: a loader reads only the ones declared
  before it, so that loader can't move; it returns the column instead.
- `category` is the launcher section (`LauncherCategory`); none means the
  page opens only from elsewhere (a link, a form, an agent) — there is no
  `hidden` key: a page nothing should open on its own is a part or a
  query. `v_page.kind` says which; `search_page` indexes pages with a
  category.
  A page with `for:` is a resource page, a display mode of its resource:
  it takes none of `category`, `keywords`, `badge` (load
  errors) and must declare a `uri` param. It is handed a `content`
  loader first, configured by `content: { text, max_bytes }`
  ([pages-and-tabs.md](./pages-and-tabs.md) "Resource pages and standalone pages").
- `needs: [capability]`: a page whose needs are not met runs nothing.
  Its `PageRun.inactive` (`PageInactive { needs, message }`) says what it
  needs, and the page shows that instead of an error.
- `tool: <name>`: the page is also an MCP tool `<namespace>_<tool>`, its
  input the params, its call `oxplow.page.run`. Kept for the few questions
  agents ask every session (foundation's `thread_tasks`, `next_task`,
  `catalog`); everything else is `oxplow_find_page`,
  then `oxplow_run_page`.
- `answers: [{ question, about?, params, skill? }]` (`PageAnswer`): the
  questions the page answers. `oxplow_find_page` scores shared words:
  an answer's question x3 (the best one), the title x2, keywords and
  description x1; ties go by title; `limit` defaults to 10 (1 to 50).
  The tests are `find_*` in `agent_reads/page_tools.rs`. The
  pages of `about`'s resource offer them to the person; `oxplow extension
  test` opens the page with each answer's `params` and fails the page when
  it does not open or a loader fails. `skill` (oxplow's own extensions)
  names a shipped skill whose text must name what the page reads.
- `badge: { loader, column? }`: a count on the page's nav entry (that
  loader's first row, else its row count). `alert`: `{ min_rows }` or
  `{ column, below | above }`, with a `label`, and the page marks itself
  while it fires; it watches the badge's loader, else the first.
- `see_also: [...]`: related pages, drawn as "See also" in the page's Details
  rail after Filters and Selection (and ending `oxplow_run_page`'s text as `## See also`).
  An entry is `{ page: <page id>, params? }` (a link to that page, titled with
  its title; `params` bind as an embed's do: `{ param: x }`, `{ from:
  loader.col }` or a literal; a param the target page keeps in the `#` — a
  `filter`, `selection` or `view` one — goes there) or `{ from: <loader> }` (a
  link per row: `title` and `uri` columns, `description` as the hover). A
  `from:` loader the page doesn't have, a `page:` of its own extension that
  isn't in `pages/`, or a `from:` loader whose dry run returns no `title` or
  `uri` column is an error; another extension's page that isn't loaded is a
  warning. At run time a failed loader or an unknown page gives no link, never
  an error; links come in order, a uri once. A fixture's `expect.see_also`
  compares them. Use it for related pages and the list a thing belongs to
  (`.context/usability.md`). Do not declare the page's other views of the
  same item (`View as Data`, a link to the same `:uri` with
  `#oxplow.renderer=`): the rail's See also lists every other renderer of the
  tab's URI by itself, below the declared links. A link to a different
  resource stays declared.
- `for` / `accepts` / `default` / `pinned`: a renderer, see
  [pages-and-tabs.md](./pages-and-tabs.md) (`renderer_problem` checks
  them at load). `refresh: true`: a Refresh button.

### Params

A param (`PageParam`) takes `name`, `label`, `default`, `options`,
`options_from`, `type`, `presets` and `role`.

- **Types** (`ParamType`, `PageParam::take`): `text` (bound as-is; the
  default with no `options`), `choice` (one of `options`, or any text when
  `options_from` names a page that lists them; the default with either),
  `bool` (`true`/`false`/`1`/`0`, bound 1 or 0), `search` and `branch`
  (text, trimmed, NULL when empty; `branch` NULL means every branch),
  `date_range` and `page`. A loaded page always says its type, so the
  desktop never infers it.
- **A `date_range`'s value** is one text: a preset (`1d 2d 3d 7d 30d 90d
  all`; `presets:` picks the quick picks, default `1d 7d 30d all`) or
  `<from>..<to>` of dates or RFC 3339 times, an end empty for open. Tab
  ids, `run.params` and agents see that one value. The runner binds
  `:<name>_from` / `:<name>_to` (RFC 3339, NULL for an open end; a date's
  `to` is the next day, so the day counts) just before a query runs, never
  as params.
- **A `page`** is a page number of a long result, 1 first (a number
  below 1 is 1; text that isn't a number is refused). `size:` is its rows
  a page (`DEFAULT_PAGE_SIZE`, 20). The runner binds `:<name>_limit` (the
  size) and `:<name>_offset` (the rows before the page), so a loader reads
  `LIMIT :page_limit OFFSET :page_offset`; either counts as reading it. It
  is always `role: view` (`typed` fills it in, and its default 1): a
  `pager` viz sets it, never the rail. In the window a change of it is an
  entry of its own (Back returns to the page before), and a change of a
  resource or filter param drops it, so a new filter or resource starts at
  page 1; a pick or a view param keeps it (`pageViewChange`). A page past
  the last (the result shrank) shows no rows, and the pager's Back goes to
  the last page. A loader reading `_limit`/`_offset` (or a date_range's
  `_from`/`_to`) reads the param too (`part_of` in `pages/schema.rs`), so a
  run keys and re-runs it by the param.
- **Load checks** (`param_problem`): `options` or `options_from` off a
  choice; both on one; a choice with neither; a choice with fixed options
  and no `default`; `presets` off a date_range; `size` off a page, or 0; a
  page with a role other than `view`; an unknown preset; a
  default its type does not take; `role: selection` written; a param named
  like a view key (`RESERVED_VIEW_KEYS`: `section`). A run that supplies
  an unknown param, or a value its param does not take, is refused
  (`resolve_param_values`). Every param draws in the page's rail.
- **`role`** (`ParamRole`) says where its value rides in the page's URI.
  `resource` (the default) names what the page shows, so it is in the `?`
  and a change opens another resource. `filter` narrows or re-views what
  is shown, so it is in the `#` and a change replaces the entry; a
  `switch`'s param is a filter by default. `selection` is derived, never
  written: a column `select`s the param, the rail shows the picked row
  instead of an input (not on a page that fills: its viz draws the picks), it is in the `#`, and a pick pushes an entry. `view`
  rides the `#` like a filter but is state the page or the system sets:
  the rail never draws it (not in Filters, not counted for Reset) and a
  person never edits it; a `for:` page may take one, and a custom page whose
  component draws its own controls declares them so (the Work board) (`ParamRole::rides_view`
  is the one test for "rides the `#`"). A `filter`, `selection` or `view`
  param found in a `?` is refused.
  **A param a link sets to name what the page shows is a `resource`**, never
  a filter: a file's history (Git History's `path`), a knowledge page's
  freshness (`store`, `id`), an extension's problems (`extension`). A tab
  is reused for a URI with the same `?` (`identityOf`, pages-and-tabs.md
  "page ids"), so a filter set by a link turns the person's open tab into
  other content. A filter is what the person narrows in the rail. A
  renderer (`for:`) is the exception: it runs with its resource's URI
  params, so its own settings ride the `#` (Changes' `start`/`end`).
- **`options_from`** makes a choice whose options rows list: `value`,
  `label`, optional `group`. It names a **query** (`<slug>` of the
  extension or `<namespace>/<slug>`, its last loader; `…#<loader>` for
  another), or **a loader of the page itself**, `'#<loader>'` (a list only
  this page uses; qualified at load to `<page id>#<loader>`). Typed and
  checked at load (`pages/refs.rs`: a part or a page is refused; a loader
  the page lacks is named) and shaped by the dry run (`page.ref_shape`:
  the rows must have `value` and `label`, the error at the param's line).
  The daemon resolves it (`pages/options.rs::param_options`, IPC
  `page_options { page, param, params, stream_id }`): only that loader's
  chain runs, with the params the source declares, so an `end` picker's
  query can leave out what `start` is; the desktop's `OptionsSource.list`
  asks for the page and param and sends the page's values whole. A form's
  `choices` and field `from` resolve the same way (`source_rows`), in the
  view of the run the form opened from (its stream, thread, device). A page's
  own options loader does not run in the page's run (below, "Running
  one"): only the rail's `page_options` and a form's open run it, and a
  fixture tests it as `when: { query: <page>#<loader> }`, `expect: { rows }`. No `default` is needed and none is
  checked; a run takes any text, and the query says what an unknown value
  means. An agent's page tool (`agent_tools::params_schema`) emits no
  `enum` for it, only words saying which query or loader lists them. A param named
  `uri`, `thread_id` or `stream_id` draws as a picker over
  the matching dataset, by title (`viz/vizParams.ts`); any other is typed.
- **Implicit params.** A param named `stream_id` or `thread_id` is bound
  to the viewer's context (`ViewContext`, numeric ids) unless the caller
  supplies it. `device_id` is the viewing device's id (`dev-…`, text; NULL
  for a viewer with no device) and binds the same way: a page that shows
  what a device did (Go To's visits) keeps that device's rows. Precedence: supplied, then context, then `default`.
  `view_context(svc, stream?, thread?)` resolves it: the given stream
  (else the thread's, else the primary) and the given thread (else the
  stream's selected-or-first one). IPC `open_page` and `run_page_action`
  resolve it from their `stream_id`; MCP `oxplow_run_page` takes an
  optional `stream_id` and `thread_id`. With no `thread_id`, an agent's run
  (and `oxplow_show_page`, which takes neither) uses the agent's own thread
  when it is in the run's stream, never the person's selected one; on
  another stream it uses that stream's selected-or-first thread
  (`page_tools.rs`, `own_thread_in`). A person's run keeps the
  selected-or-first thread. `oxplow_get_open_page` uses the viewer's
  thread.
  A dry run (a check, `validate`) uses no context.
- **`head_sha`.** A param so named is, unless supplied, the viewed
  stream's HEAD commit (`v_stream.head_sha`, `PageRunner::params_of`).
  The run reads `v_stream` for it (`context_reads`), so a commit or a
  branch switch re-runs the loaders that bind it.

### Loaders (`loaders:`)

Named loaders, run in order; a loader reads only the ones before it
(naming a later one is an error). A loader has exactly one of `sql`,
`command`, `page`, `rows`, `parse` or `grep`, plus optional `columns` (keys, labels and
formats its nodes default to), `empty` and `live: <column>` (the column holds
URIs, and a row stays only while what its URI names still exists: a deleted
file or folder in the stream's worktree, a page no enabled extension has, a
record whose resource's `resolve` view has no row for it. A URI nothing
resolves, and a web URL, stay. `pages/live.rs`; foundation's `thread-go-to`
uses it, so Go To and the Go menu never offer a place that is gone). Its name is lowercase letters,
digits and `_`, never a dataset's (`v_*`, `m_*`).

A loader's `anchors: <column>` (`pages/anchors.rs`, run after `live:`)
resolves each row's anchor in the run's stream (`symbol_resolve::anchor`)
and adds `anchor_path`, `anchor_from`, `anchor_to` and `anchor_state`
(`ANCHOR_COLUMNS`), `invalid` for a row whose anchor isn't one; a loader
that already returns one of those is refused. Its result reads
`v_snapshot_file` as a keyed read at the paths its anchors name, so an open
page runs again when a capture changes one of those files, not any other
(a row whose anchor names no path makes the read whole); the dry run adds the four columns, and the loader's cache key
includes its `live:` and `anchors:`.

- `sql`: one read-only statement over the `v_*` datasets and the extension's
  own. `:param` binds a page param or a loader `params:` entry (`{ param
  }`, `{ from: <loader>.<column> }` (an earlier loader's first row) or a
  literal). An earlier loader it reads in table position reads as a temp
  table of that name (`SqlQuery.temp`): after `FROM` or `JOIN`, after a
  comma of a `FROM` list (a join condition or a subquery in the list does
  not end it), after `IN`, or inside `FROM (…)`. A column, an alias, a
  call's arguments, a column-alias list and `IS [NOT] DISTINCT FROM` are no
  read, and a CTE's own name is no loader (`sql_tokens::table_reads`, the
  one scanner `cte_reads` and the `content` check use too). `config('/key')` reads the page's own extension's
  settings (`PageRunner::with_config`).
- `command`: a read-only command, run as the viewer
  (`Access::reads_only`). It says `reads` (datasets) or `refresh` (`manual`,
  `{ every }`). Its result is a `{ columns, rows }` table as is, an array
  of objects (a row each), else one `value` row; `items: <field>` takes a
  list inside the result as the rows.
- `page`: another page's loader (`{ page, loader, params }`). Pages nest 8
  deep (`MAX_DEPTH`). It may name another extension's page or query
  (`<ext>/<slug>`): a rule several pages share lives once, as a query, and
  each reads it — foundation's `thread-bookmarks` (the bookmarks a thread
  sees) is read by its Go To page and by its Go To panel's two parts. Not a
  loader that read repo files (below).
- `rows`: inline rows, the first row's keys the columns.
- `parse`: one text as rows (`pages/parse.rs`): `{ parse: csv | tsv | json
  | yaml, text: <arg> }`, the text an arg (`{ from: content.text }` for the
  file a resource page shows, a param, a literal). A CSV or TSV is a table
  whose header names the columns (a blank header `column_<n>`, a repeat
  `<name>_<k>`; every cell text, a short record padded with nulls, a long
  one cut). A JSON or YAML document is a tree, a row per value in document
  order: `id` (its JSON pointer), `parent` (none at the top), `name` (key or
  index), `kind` (`object`, `array`, `string`, `number`, `boolean`,
  `null`), `value` (a scalar's text), `count` (a container's children); a
  scalar document is one row at `/`. A text that isn't the format is the
  loader's error. `{ parse: json, file: <path> }` takes the text from a file
  instead (`text` or `file`, not both): a path from the project root, one
  file (no glob, no `..`), read from the stream's latest snapshot as a
  `grep` reads it (`parse_file`; no rows before the first capture, an error
  when the capture lacks the file, is over 2 MiB or isn't text). Its result
  reads `v_snapshot_file` keyed by the path, so a capture that changed the
  file runs an open page again. It is a loader that reads repo files, with
  a grep's rules below: `files.read`, no reading by another extension. A
  `parse` of `text` reads nothing but its text, so an `accepts.content`
  chain may run it. Foundation's file pages over a CSV, a JSON or a YAML
  file are its users.
- `grep`: the lines of repo files a pattern matches (`pages/grep.rs`):
  `{ grep: { files: <glob>, match: <regex>, max?, multiline? } }`. `files` is a glob
  from the project root (no `/` start, no `..`); `match` a Rust regex whose
  named groups are columns; `max` 1 to 1000 (`GREP_MAX`, the default). It
  reads the stream's latest snapshot, only the files the glob keeps, one at
  a time in path order (`Trees::walk_text`), and matches line by line
  (`oxplow_script::grep::Searcher`, which `grep_lines` and so `grep_tree`
  run too), or with `multiline: true` over each whole file
  (`Searcher::multiline`; the regex is built with `multi_line`, so `^`/`$`
  match at line ends). The tree listing is narrowed to the glob's literal prefix (`src/` of `src/**/*.rs`): a snapshot reads only the rows under it. No file after the one holding the first hit past `max` is read,
  and a file over 2 MiB (`MAX_FILE_BYTES`) is not searched: the result's `notes` name it (up to five files, then a count), the viz draws them above the rows, the page text puts them under the rows in parentheses, and `oxplow_run_page` returns them as `notes`. Rows: `GREP_COLUMNS` — `path`, `line`, `end_line`
  (the match's first and last line), `text` (the spanned lines, trimmed,
  white space collapsed, cut at 300 characters), `symbol`, `symbol_name`
  (the narrowest `v_symbol` definition holding `line`, in the reader's
  stream, one query over the hit paths) — then each capture whole, NULL
  when its group took no part; path then line order; past `max` the result
  is `truncated`. A capture named like a fixed column is refused. No snapshot yet is no rows. Its
  result reads `v_snapshot_file` and `v_symbol`, each keyed by the glob
  (`KeyedRead.globs`): an open page runs again only after a capture or
  parse that changed a path the glob keeps (a new one too); a capture that changed others, or changed too
  many paths to name, leaves it alone or runs it, respectively.

  **Who may read the files** (decided 2026-12-03). An extension's page greps
  under its extension's `files.read`: a page with a `grep` loader (or a `parse` loader with `file`) is a
  contribution `needed_permissions` lists, so an extension without it doesn't
  load (`manifest.missing_permission`), and the run checks the grant again
  (`PageRunner::file_grant`; a draft's is its source's `permissions:`). An
  inline or temp page (`Page::reads_as_viewer`) greps as its viewer, with no
  grant: it only shows, and the viewer can read the repo. A loader that read
  files (a `grep`, a `parse` of a `file`, a `page` loader taking such a loader, or one reading
  either on its page) can't be read by another extension: a `{ page, loader
  }` loader, an `options_from`, a form's `choices` or a field's `from`
  naming one is refused at load (`check_cross_refs` follows the chain across
  pages to a fixed point, `page.invalid_ref`) and as it runs
  (`LoaderRun.reads_files`, checked in the `page` loader and in
  `run_loader_chain` against its `reader`, the reading page's
  `Page::reader`; `Page::file_rows_refusal`). A `page` loader's memo key
  holds its reader, so two extensions reading one loader in a run don't
  share the answer. Embedding the whole page stays allowed: the viewer sees
  the owner's page, and the other extension's code never gets the rows. An
  inline page may read one.
- `content` (never declared): a resource page's first loader, the record its
  `uri` names; read as `FROM content` / `{ from: content.<col> }`. The name
  is reserved: no loader or param is called `content`, and a standalone page
  can't read it.

**Running one** (`pages/runner.rs`, `PageRunner::run`): params resolve as
above. Loaders run in order. A loader that fails carries its `error` and
the rest of the page still shows. Within one run, embeds included, a
loader with the same definition and inputs (its `key`) runs once. A loader
only a `switch`'s hidden children show does not run; one no node shows
does (it feeds an embed, the badge or a later loader), except a list
only the page's own `options_from: '#x'`, a form's `choices` or a field's
`from` names (`on_demand_loaders`): no node shows it, no loader reads it, it
isn't the badge's, a `see_also` rows loader's, the alert's watched loader
or a column an embed takes. Such a loader runs when the list is asked for
(`page_options`, a form's open: `run_loader_chain`), so a slow list never
re-runs with the page. A page whose
`needs` are unmet runs no loader (`inactive`). A command loader runs as
the viewer, `Actor::Page { page_id, on_behalf_of }` (the page's URI is the
source of what it records). One run keeps at most 5 MiB of results
(`result_budget.rs`): later rows are cut whole, never half a row, and the
loader says so. Do filtering and `LIMIT` in SQL.
A `sql` loader gives 500 rows; one that another loader queries is read
whole for it (up to 10,000), and past that the reader's `notes` say over how
many rows it counted.

**Open runs** (`pages/open_runs.rs`): a window's open page keeps its run
and the request that made it. A change to a dataset one of its loaders read
(a command loader's `reads`), or to a param it binds (`head_sha` reads
`v_stream`), re-runs the loaders that depend on it (`dirty_loaders`);
the rest keep their rows (`unreached`). A `page:` loader reads what its
loader's chain on the other page read, not only the temp tables that
loader selects from (`runner::chain_reads`): the Branch part borrows
`branch-status`'s `facts`, which reads `v_branch_divergence` only through
`status` and `marks`, and kept its old marks after a Merge out until
this was so. It also runs only that chain, never the other page's other
loaders or its view (`RunData::only`): the Git panel's parts each borrow
one loader of `worktree-files`, and ran its every loader once per part on
each change. `OxplowEvent::PageRunChanged` names the loaders whose rows differ (an
embedded page's as `<embed id>/<loader>`), and the window fetches only
those. A catalog change (a deploy) re-runs every open run
(`page_runs.notify_everything()`). A change that lands while a page opens or
reads for new params is checked against what that run read before it is shown
(`OpenWatch`), and takes it again.

### View nodes

`view:` is one node, usually a `stack`. Every node has an `id` (default:
its loader, embedded page, slot or component; else `stack`, `stack-2`, …),
unique in the page. `#node=<id>` in a link lands on it; `#expand=<id>` opens a titled
section filling the tab (every titled section of a reading-width page with more than one has an Expand
button; authors write nothing for it). `title`,
`replaceable` and `size` are on any node, and `when`: `when: { empty: [q,
author] }` shows the node only while every listed param is empty (absent,
null or blank text), `when: { not_empty: [..] }` only while one is set
(`NodeWhen`, `pages/schema.rs`). A hidden node is not in the run, so its
loaders don't run (`hidden_loaders`). What the shown nodes read runs: the
loaders they show, the columns a shown embed or action point takes, a shown
action's `options_from`; a shown slot, or a shown embed taking a param by
name from the host's rows, needs every loader. So does what the page reads
whatever is shown (`pinned_loaders`: the alert's, the badge's, a see-also's
rows or link columns, the first's row a whole-page action binds, a
whole-page action's options). A loader another page borrows runs its chain
whatever that page's tabs show. The one node shown of a stack
counts as the whole page (`railHas.ts` `wholeNode`). Each name is one of the
page's params, or the page doesn't load. Git History is the case: the graph
while nothing filters, the table of matches while something does. An embedded page's nodes are
`<embed-id>/<node-id>`; `oxplow_run_page` text prints each node under
`[node <id>]` (`pages/text.rs`).

- `stack: [nodes]`; `grid: [nodes]` (a child's `size`: `small`, `wide`,
  `tall`, `full`).
- `switch: { param, children }` shows the one child whose id is the
  param's value (else the first). Its picker is never a filter: the
  page's own view (`view: switch`) lists its children in the rail as links
  (`PageRail` `switchSections`, Settings and Management); a switch inside
  the body draws as tabs over the child in view (`kit/Tabs.tsx`, each tab
  its child's `title`, Left/Right move between them, the strip labelled by
  the switch's `title`, else the param's `label`). Either way the choice is
  the param, so it rides the tab's `#` and Back steps through it. The
  rail's Filters leave out every switch's param (`switchParams`). An
  agent's text names the children under the switch: `Tabs, picked by
  `area`: One (`one`), **Two** (`two`, shown)` (`pages/text.rs`
  `switch_line`).
- `embed: { page, params }` shows another page inline. Its params flow by
  name: the embed's `params`, else the host's param of that name, else
  that column of the host loaders' first rows, in order. Its page actions
  run on the embedded run (`pages/actions.rs`, `locate`).
- `action_point: <id>` (+ `context: { key: { param: x } | { from:
  loader.col } | literal }`) places a named action point: the shell draws
  nothing, a button or a menu of the commands that joined it
  (extensions-slots.md "Action points and the store filter").
- `slot` and `component`: below. `markdown: "text"`: static text.
- `viz` (+ `from: <loader>`, a role block, `columns`, row `actions`,
  `empty`): a `VizConfig` with no query of its own. A viz that reads no
  rows (`form`, `approvals`) has no `from`. The YAML only binds; logic is
  SQL or a read command. `hide_header: true` leaves a table's header row
  out, for columns that explain themselves (`DataTable`'s `header`).
  `columns:` lists every column to show; the rest of the loader's are
  hidden (they still exist for actions and links). A table's text, so
  `oxplow_run_page`, ends with `(not shown: a, b)` naming them.
  There is no way to leave a section out for
  being empty (`hide_empty` is gone): it stays, over its `empty:` line,
  as a `form` over a loader with no rows does too ("A page keeps one
  shape"); a failed loader shows its error.
  `fold: true`: the rows start closed under a row count (a `<details>` the
  desktop draws around the viz); a click opens them. For a long list that is
  rarely read. A list row leaves out a cell with no value, not a dash.
  `lead: <column>`: the first row's text of that column is drawn under the
  node's heading and above its viz (what a thing is, above its facts); null
  or blank draws nothing. It reads as Markdown through the one `Markdown`
  component (a commit message's paragraphs and lists, a description's
  `code`); `lead: { column, format: text }` (`VizConfig.lead_format`,
  `TextFormat`) draws it as written with its line breaks (`pre-line`), for
  text whose `*`, `_` or `#` are literal. One paragraph is the muted
  `ox-section-desc`; more than one block (a blank line or a list) reads in
  the body's colour (`ox-section-lead`). Only the lead takes a format: a
  heading is one line, and the ⓘ `description` is a hover. It is a column
  of the loader, checked in a dry run like a role block's; the desktop
  draws it in `VizNode` (`leadOf`, `Lead`) and `text.rs` writes the raw
  text under the heading either way. The commit page heads its section
  with the subject (`title_from`) and leads with the body.

**Vizes** (`Viz`): `table`, `list` (in a compact view, a rail panel, each
row one dense line: the headline, then the other columns small beside it,
no divider; its group headings fold nothing — what holds it folds it),
`icons` (each row as its first `columns` entry's `icon` alone, side by
side, the value the hover and name, the `link` what a click opens: a list
made small, a panel's collapsed view; checked: that column must name an
`icon`; an agent reads it as the list), `number`, `markdown` (the first row's
`markdown: { text: <column> }`, else its first column, drawn by the one
Markdown component, `.context/markdown.md`; `base: <column>` names the URI
the text came from, a file whose folder its relative links and images
resolve against; with an `edit` action it is
that component's editor, saving through the action), `bar`, `line`,
`treemap` and `flame` (over a `hierarchy`, below), `tree`, `timeline`, `detail`, `sections` (a subsection per
row: **`settings`** is the native registry editor, fed full `v_config_value` rows
(`from: settings`) including schema/UI metadata, default, effective origin,
ordinary overrides and redacted per-level statuses. Settings' index links to
`settings-category`; its `category`, `q` and `setting` params narrow inventory.
The desktop uses structured recursive fields (local JSON Schema references,
nullable/typed unions, objects/maps and ordered arrays) and explicit per-setting
Save/Discard through `oxplow.config.set` / `unset`. A reset previews the lower
level/default inheritance before Save. The native visualization grants no
command exception; ordinary drafts use `useDraft` by setting/level, secrets stay
in memory, and a refreshed changed baseline warns without replacing the draft.

**`sections`**, below), `steps`, `hunks`, `board` (the
groups as columns of cards, each a list row; needs `group`, whose
`values: [..]` fix the columns' order and keep empty ones as drop
targets), `terminal` (a terminal per row, `terminal: { of, title?,
stopped?, conversation? }`; `.context/terminal.md` "The terminal viz and
its host"), `editor` (the working tree's file, edited: `editor: { path,
lines? }`; saved through `oxplow.file.save`; `useTabEditing`;
`.context/editor-and-monaco.md` "The editor viz"), `code` and `diff` (read-only:
a file at a revision, or one file's diff) and `media` (each row's file as
an image or a PDF, from its bytes: `media: { path, filesystem?, revision?
}`; `.context/editor-and-monaco.md` "Read-only code, diff and media
vizes"), `approvals` (core's consent component:
it reads `v_command_proposal` itself and decides through the approve and
decline commands; params `thread` and `setting` narrow the list), `form`
and `custom` (below), plus `settings` (the registry editor below). `terminal`, `editor`, `embed`, `form`, `approvals`
and `custom` are refused in an inline page. A viz that fills its page
(`code`, `diff`, `editor`, `terminal`, `embed`, `media`) draws no in-body title.

**`sections`** (`viz: sections`; `VizSections`, `SectionsViz.tsx`,
`sectionRows` in `vizModel.ts`) — a thing gets a section, not a row
(`.context/usability.md` "Pages are informational"). One subsection per
row, in row order: `sections: { title, id?, link?, body? }` (`title`
required; `link` a column holding a URI the heading's arrow opens; `body` a
column of markdown, drawn by the one Markdown component) and the viz's
`columns` as a short `Facts` list (the role columns are never facts; with
no `columns`, every other column is). `empty` and `when:` per row work as
for any viz. A subsection is a real section of the page, drawn by the viz
rather than made a `RunNode` per row: `kit/Section.tsx` chrome whose
heading level is one below the enclosing section (`SectionLevelContext`:
`h2` at the top, `h3` inside a section), kept when it has only a heading
(`keepEmpty`), and a `data-node` of `<viz node>/<row key>`. The key is the
`sections.id` column, else a column named `id`, else the title (a repeat
gets `-2`, `-3`) — so give a `sections` loader a stable `id`. Row `actions`
are in each subsection's right-click menu (and a `primary` one on click),
as for a `list` row. Contents lists subsections under their parent up to
`CONTENTS_SUBSECTIONS_MAX` (10; `viz/Contents.tsx`, the one constant): the
viz's root carries `data-sections=<rows>`; past ten, one "… N more" entry
scrolls to the parent (`contentsHas` counts every row, with `CONTENTS_FROM`; Contents is the nav bar's menu, not a rail group).
The heading is never a link: a row's `link` is the `OpenPageLink` arrow
after it. `sections.group` / `group_link` group rows under a group section
one level above (each group container carries its own `data-sections`; Contents
caps per container, and skips what is under a group it left out). It adds no width:
subsections stay in the reading column. Agent text: a `###` heading (the
link in parentheses), the facts as `**label**: value` lines, then the body.
The Definition page's View outline reads it as "Sections of `loader`".

**A tree over paths** (`tree: { path, status? }`, in place of `id` /
`parent` / `label`, never beside them — `shape_problem`): each row is a
file, its folders are made from its path (folders first, then files, each
by name), and a made folder holding one made folder and nothing else is
joined with it into one row (`.agents/skills`). A made folder is no row of
the result: no link, no menu, no actions; a click folds it. `status` is
core's change vocabulary (`FileStatus`: added, modified, deleted, renamed,
untracked, conflicted), drawn as one coloured letter at the row's end (A M
D R U C); a made folder shows the marks of what is under it. The row's
label is its name (a joined chain's names), drawn by the column whose key
is the path (so its `link` still reads the whole row), the full path on
hover, cut with "…" when long. A lazy path tree (`lazy`, `branch`) is one
folder's level: id, parent and label come from the path alone, and a row's
mark is its own status. The rule lives twice, once per reader, from the
same cases: `pages/path_tree.rs` (what an agent reads: `- src/ AM`) and
`viz/vizModel.ts` `treeNodes`. Foundation's `worktree-files` query is what
the Git panel, the Uncommitted page and Directory read; Commit and the diff view
give their own `path, status` rows.

**Compact** (a rail panel's part, `.ox-compact` in the kit's sheet): its
sections sit close, a detail's facts are short lines with no rules, a
fact's buttons wrap under its value, small and whole. A panel's body keeps
its buttons (its section buttons and a detail's fact buttons: `RailHud`
passes `partButtons`), its collapsed line has none (one line of stats). A viz shows its first 8 rows
(`COMPACT_ROWS`), then a "+N more" row (`viz-more`). In a rail panel it is
a button that grows the panel to the whole rail (`PageTree` `onMore`), where
the body shows every row (`uncapped`) and scrolls; with no `onMore` it is
text. A tree counts the rows
it shows, not the rows it has: folding a branch frees room. Its "+N more"
counts the result's rows it doesn't show (a folded branch shows all under
it), not the folder rows made from paths, so a panel of files says how many
files are left.

Each component names the columns it draws from in its own block:
`hierarchy` (`treemap` and `flame`: `size`, and `path` or `id` with an
optional `parent` — never both — plus `label` and `color`; `VizHierarchy`.
`viz/hierarchy.ts` `hierarchyTree` builds the tree (every folder of a path a
node; a parent missing or in a cycle leaves a root; a node the larger of its
own size and its children's sum; a folder's numeric colour its leaves'
size-weighted mean) and `hierarchyColors` colours it (numbers on
`--chart-seq-1..5` in quantile steps: each step holds about the same
number of values, edges from the sorted values, equal edges collapse, the
legend names each step's real range; text a series colour each; none, a series colour per top-level
node); `viz/HierarchyViz.tsx` draws a treemap a level and its children at a
time, or an icicle, drilling into a node with children, a leaf acting as
`leafAct` in `VizView.tsx` says; `viz_text.rs` `hierarchy` writes the same
tree largest first with sizes and shares), `chart`
(`x`, `y`, `series`, and a `line`'s `targets`: a
target line from that column's last non-null value, and its `select_range`:
a `date_range` param a drag across the chart sets to `<from>..<to>`, the span
drawn shaded while the param holds one; `shape_problem` refuses it on another
viz or naming a param that isn't a declared `date_range`). A chart mark is a
row: a column's `select` makes a bar, a line's point or a treemap tile pick
its row as a table row does (`rowPicks`, `chartMarks` in `VizView.tsx`;
the marks keep their `row` from `barRows`, `lineSeries`, `hierarchyTree`),
before a tile's link. The marks are a listbox of options, one tab stop with
arrow keys between them (`components/charts/chartMarks.ts`); a drag that ends
on a point picks no point; the range is read and written with the rail's own
helpers (`kit/rangePresets.ts` `resolveRange`, `rangeValue`), so a preset
shades its window too, `tree` (`id`,
`parent`, `label`, or `path` in their place, and `status`; lazy: `lazy`,
`branch`), `timeline` (`at`, `label`,
`uri`), `graph` (`source`, `target`; optional `label`, `weight`,
`certainty`, `source_group`, `target_group`, and `select`, a param a node
pick sets, counted as read: `VizGraph`; `viz/graph.ts` `graphLayout` lays
the edges out with dagre in layers (`rankdir: TB`, groups as compound
clusters), adds up a repeated edge's weight, keeps the `MAX_NODES` = 50
most connected; `viz/GraphViz.tsx` draws it, a node pick focusing its
neighbours; the text form lists each node's edges out, approximate ones
marked), `matrix` (`row`, `column`, `value`; optional `label` and
`square`, which makes both axes the union of the keys in first-seen order,
the diagonal drawn apart, the limit counted on the union: `VizMatrix`; `viz/matrix.ts` `matrixModel` adds up a repeated cell, orders
by first seen on one sequence for both axes (a name that is a row and a
column keeps its relative order, not the same index on both; a NULL never
replaces a value, a cell with only NULLs is not drawn; numbers are finite
decimals, text trimmed, shown as `formatMetricValue` shows them; the arrow
keys walk the grid), keeps the `MATRIX_LIMIT` = 40
rows and 40 columns with the largest totals (`viz_text.rs` `matrix` does the
same, and both say what they left out); `viz/colorScale.ts` is the colour
scale it shares with the hierarchy; `viz/MatrixViz.tsx` draws it, a cell
picking its row like a leaf does; cells are as wide as the widest value
text, labels stay in view while the cells scroll sideways), `pager`
(`param`, a `type: page` param of the page, and `total`, the column of the
first row holding how many rows there are in all: `VizPager`;
`viz/PagerViz.tsx` draws Back, the page numbers — every one up to 9, else
the first, the last and two either side, `…` between — and Next, nothing for
one page; each sets the param; an agent reads `Page 2 of 9 (172 rows)`.
The node's loader is usually a `count(*)` beside the loader the page slices:
`session-transcript` is the example), `walkthrough` (`title`; optional `body` and `step`, a param the
check counts as read: `VizWalkthrough`; `viz/WalkthroughViz.tsx` draws the
step list, the step's text and its code through `CodeViz` at the loader's
`anchor_*` columns — the working tree of the reader's stream — with a note
when `anchor_state` is `changed`, `missing` or `pin_gone`; the text form
lists every step with its anchor; another node follows the walk through
its own column: `columns: [{ key: step, select: step }]` over a column of the
step's 0-based index, so its marks of the shown step are selected and a mark
click sets `step`. A param declared `role: view` is never turned into a
`selection` by a column that selects it), `spans` (`start`, `label`; optional `end`, `lane`, `id`, `parent`
(needs `id`), `tone`, `uri`, and `select_range` as a line's: `VizSpans`;
the layout is `viz/spans.ts` `spanLayout` — lanes in first-start order,
each root then its subtree placed on the first track of its lane below its
parent's where it overlaps nothing, at most `MAX_SPANS` = 1000 kept
shallowest first, a zoom window laid out again with its own cap; SQLite's
zoneless `YYYY-MM-DD HH:MM:SS` is UTC and an end before the start is a
moment, in both forms — drawn by `viz/SpansViz.tsx`: a drag on the axis
zooms, Show all undoes it, Escape lets go of a drag, the spans a list of
options when they pick or open a `uri`; the text form is `viz_text.rs`
`spans`, each lane's spans nested with their lengths, each lane a share of
the line budget, rows with no start counted), `steps` (`label`, `status`), `sections` (`title`; optional `id`,
`link`, `body`), `hunks` (`path`, `from`, `to` — two
revisions, `working` / `snap:<id>` / `git:<rev>`), `code` (`path`,
`revision`; optional `lines`, a column holding `12-40` or `12`, marked and
revealed, and `sync: true`), `diff` (`path`, `from`, `to`, optional
`lines` and `base`; the first row only). `role_columns` lists every
result column a block names; `extension check` and `validate` fail a page
whose loader does not return one (`viz_column_problems`). An agent reads
`code` as each file's lines in a fence and `diff` as its unified diff
(`viz_text`).

- **A lazy tree: `tree.lazy: <param>`, `tree.branch: <column>`.** A tree
  whose loader returns one level (a folder of `v_file`, `WHERE
  parent = :folder`): `lazy` names the page's own param the level is read
  with (it needs a `default`, the top level, and cannot be one the context
  supplies), `branch` the column that is truthy on rows that open. A
  branch opens by running the page again with the param set to the row's
  `id`, its rows spliced under it (`useLazyBranches`). A column whose
  `select` names the lazy param is refused (`lazy_tree_problem`).
- **A `form` node** is one command's input: `form: { command, defaults?,
  fixed?, fields?, mode?, choices?, then?, again? }`. `defaults` takes
  `{{param.x}}`; a `query`-less form prefills from its loader's first row.
  `fixed` fields show their `defaults` value, imposed again on submit.
  `fields` lists which to show, the rest keep their starting values; an
  entry is a name or `{ name, visible_if?, secret?, from? }`:
  `visible_if: { kind: [http, https] }` shows the field only while each
  named field holds one of the values (hidden, it is neither required nor
  submitted); `secret: true` masks it, keeps it out of any draft, and
  leaves it out of the input when blank. A command input field whose
  schema says `writeOnly: true` is masked without the flag
  ([commands.md](./commands.md) "Secrets"). The command must keep a secret
  out of its record (`unrecorded`), or the form refuses to open
  (`form_start`). A form is at most 36rem wide (`FORM_WIDTH`), one column however wide the page; a
  checkbox's starting value is ticked from `true` or `1` (a loader's row:
  SQL has no booleans). `mode: edit` edits what is saved: it starts from the
  saved values, Save is enabled only when the form is changed, Discard (or
  Escape) puts them back, and it lists its `fields`. `create`, the
  default, gathers something new. `choices` maps a field to a page of the
  extension, run with the form's params, whose rows (`value`, `label`,
  optional `group`) are the field's choices (`ChoiceSource`): a name, or
  `{ from, params, open }`. `params` are bound like the form's input and run
  the page with them besides the form's own (`{{row.x}}` on a row form: one
  provider's models; refused at load on an action with no row). `open: true`
  makes them suggestions (`FormStart.open_choices`): a text field with a
  datalist that takes any value, shown even when it has none to suggest; the
  server never checks a choice field's value against its choices. A field `{ name: native,
  from: <page> }` is an object whose children that page names, one row per
  child — `name`, `title`, `kind` (`enum`, `text`, `number`), `values`,
  `read_only` — and its value is the object of those children; the form
  reads again when what the page read changes (`viz_actions::subfields_from`).
  `submit: <label>` names a create form's button when the node's title
  is the wrong words for it (a tab named "New Branch" whose button is
  "Create Stream"); without it the button is the title.
  `again: { label, keep: [...] }` adds a second submit ("Save and
  Another"). `form_fields_problem` and `page_ref_problem` are the load
  checks.
- **`custom` and `component`.** `viz: custom` (`custom: { component,
  props? }`) and the `component: { id, props }` node draw one of the
  extension's `custom_components` in a sandboxed frame, fed the page's
  loaders. extensions-components.md "Custom components" below. A name the extension does not
  declare is a load error (`component_problem`).
- **A `slot` node** is a place other extensions mount pages at. See
  extensions-slots.md "Slots".
- **A section's `callout`, `collapsible` and `link`** (`Node`; `PageTree`,
  `kit/Section`). `callout: true` draws a panel, its title (with `icon:`, which only a
  callout takes) on the first line and its facts under it, a button that says
  `fact: <column>` on that fact's line (any `detail`'s)
  (`.ox-section[data-callout]`); one fact's label is left to the title, and
  with `hide_title` it is one line. `title_from: <column>` names it from its first row (`title` stands with
  no row; agents' text reads `title`). `collapsible: true` folds at the heading (`collapsed: true` starts
  it folded: an Advanced section), remembered in the tab's history state (`PageTree` is the outermost
  `CollapsibleSections`). `link: <page id>` is the arrow beside the heading
  (`RefSite::SectionLink`: it must name a page). It opens that page with
  this page's params of the names it declares (the run resolves it:
  `RunNode.link`, `section_link`), so a Review section's arrow opens the
  Tests page of the same `change_id`. A loader's column is never one, as
  it is for an embed: the rows under a heading are not what its page is
  about.
- **A `rail:` tree** draws first in the page's rail, under its root's
  `title` as a group (bare without one): what the page is about, such as
  the branch a history is of. A row it picks sets the page's view param.
  A tree that is a form (a quick add) draws last instead, under the
  filters and the links.

**Columns** (`PageColumn`): `key`, `label`, `link`, `unit`, `icon`,
`tone`, `badges`, `width`, `format`, `parents`, `highlight`, `select`, `expand`, `when`.

- `badges: <column>` draws that column's labels as pills at the right end of
  the cell (a commit's branches and tags), so every row's text starts in the
  same place; each is outlined and tinted in its `tone` (the accent when it
  names none), at most 12em wide with the full label on hover. The value is a JSON array, as
  `marks` reads it: each element a string or `{ "text", "tone"?, "hint"? }`.
  The column must be in the result (`viz_column_problems`). An agent's page
  text reads it as a column of its own, after this one, joined by spaces
  (`viz_text.rs` `shown`/`value`).

- `when: <column>` on a `detail`'s column draws the fact only while that
  column of the row is truthy (the same rule as an action's `when`): a
  merge's second parent on a merge alone. A null value with no `when`
  reads "(none)".

- `format: lanes` (`{ key: <id column>, format: lanes, parents: <column> }`,
  `viz: table` only): draws, for each row, its part of the lanes of the
  graph the rows form. The `parents` column of a row is a JSON array of
  ids, first parent first. The rows are drawn each child before its
  parents, otherwise in the loader's order, as `git log --date-order`
  does (`childrenFirst`, `inLaneOrder` in `lanes.ts`): a loader ordering
  by time can put a parent first, and its lane would never close. It is
  refused with `group` or `depth`. `lanes` needs `parents`, and `parents`
  needs `lanes`; `parents` must be a result column (`lanes_problem` in
  `extensions.rs`; `lanes.ts`, `LaneCell.tsx`). An agent's page text
  leaves the lanes column out.
- `link: { kind, from, line?, base?, head? }` makes a cell a link
  (kinds: `task`, `file`, `knowledge`, `commit`, `metric`, `request`,
  `page`, `diff-at`, `compare`). `page` opens any oxplow URI. `request`
  takes a request's id (`v_request.id`, or `req<id>`) and opens its
  Changes page, so a column of ids (`v_request_metric_delta.request_id`)
  links without building the URI in SQL (`viz/vizModel.ts` `cellLinkRef`). The pages
  a column's links open are the page's **origin**
  (`viz/linkOrigin.ts`, `.context/pages-and-tabs.md` "Origins"): Up and
  Down step through the rows that have one.
- `select: <param>`: a click sets that param to the column's value, so
  whatever reads it re-runs (master and detail). It names a declared
  param (`highlight_problem`).
- `highlight: <param>` marks every case-insensitive occurrence of the
  param's value in the cell's text. `expand: <page>` puts a ▸ in the cell
  that opens that page under the row, with the row's same-named columns
  as its params (`page_ref_problem`).
- `unit` names another column of the row holding the unit, so a number
  shows as a metric value (`16.4 s`, `42.5%`).
- `icon` and `tone` each name another column of the row. `icon`'s value
  is an icon drawn before the cell from a fixed vocabulary
  (`viz/vizIcons.tsx`): the work glyphs, one per bucket (`backlog`,
  `todo`, `in_progress`, `blocked`, `done`, `canceled`: pass
  `v_oxplow_task.state`, never a list's own stage), a file's
  status (`added`, `modified`, `deleted`, `renamed`, `untracked`,
  `conflicted`), the kinds (`epic`, `task`, `knowledge`, `file`, `folder`,
  `commit`, `diff`, `metric`, `dashboard`, `comment`; `oxplow`, the app's
  logo, for something oxplow ran), the resource icon
  names (`extension_resources::ICONS`), and any page kind's icon. `tone`'s
  value is `accent`, `success`, `warning`, `danger` or `muted`. Values
  come from the query, so the loader cannot check them: an unknown name
  draws nothing — except in a column that links to a page (`link: { kind:
  page }`), where it draws the missing-page icon (`cellIcon`), so a list
  of pages lines up even when one names a page no extension declares any
  more — and an unknown tone is plain.
- `width` is pixels (a table lays out fixed; cells are cut to one line).
  `format` (`ColumnFormat`): `date`, `datetime`, `relative`, `bytes`,
  `duration` (ms), `integer`, `percent` (a 0–1 fraction), `sparkline` (a
  JSON array of numbers), `badge` (a pill in the column's `tone`),
  `markdown` (inline markdown on its line: `Markdown inline`, the viewer
  keeping only `INLINE_ELEMENTS` — emphasis, code, links, a wikilink by
  its title — and unwrapping blocks; `first_sentence(body)` is its usual
  value), `items` (a JSON array of
  strings or `{text, hint?, uri?}`, drawn inline separated by " · ", the
  hint on hover, the uri a link; an agent reads `text (hint) · text`),
  `snippet` (a search hit's `snippet`: its text with each match between «
  and » drawn marked, `snippetParts`, a markdown heading's `#`s dropped; an
  agent reads it without the « »),
  `lanes` (a table only: the row's part of the lanes of the graph the rows
  form, like `git log --graph`; see below), `source` (who caused the row, a JSON object `{kind, label, uri?}` with
  `kind` one of `agent`, `you`, `extension`, `page`: the `SourceChip`
  every Alerts row uses, its kind's icon and label, a link with a `uri`;
  an agent reads `agent in <label>`, `extension <label>`, `You`). It
  changes only what a person sees; an agent reads the raw value (but for
  `items`, `marks` and `source`). `marks` (a JSON array of strings or
  `{text, tone?, hint?, gap?}`): short marks drawn tight, each in its tone, the
  hint on hover (`MarksCell`), a `gap: true` mark starting a new group
  after a muted dot; an agent reads them joined by spaces (a group after
  ` · `), a hint in parentheses. The Git panel's changes line is one: `4A
  5M · +179 −175 · 2U`, coloured: the tracked files, the lines, the
  untracked files.
- A timestamp cell shows in local time, its full time on hover.
- A `table` sizes its columns and stripes its rows with no page settings.
  The renderer picks each column's wrap from its `format` and the texts
  it shows (`columnWrap` in `vizModel.ts`): `ox-nowrap` for a date,
  number, `unit` or short (<= 20 chars, no space) values; `ox-words`
  (break only between words) when the longest word is <= 24 chars;
  `ox-breakable` (break anywhere) for long tokens such as URIs and paths,
  the column that gives way. Every other row of a table or group is
  `ox-stripe` (`--surface-row-stripe`); hover, selected, cursor and
  emphasis backgrounds win over it.

**Row styling** (`row_style_problem`), each naming a result column:
`group: { by, link?, values?, labels? }` (`list` / `table` / `board`) puts rows
under a heading per distinct `by` value, in the order each first appears,
folding (▾ / ▸) and counting its rows; `labels: { value: heading }` names a
heading in plain words while the value stays what a drop binds
(`in_progress: In Progress`); `compact: { value: n }` and `grown: { value:
n }` (`list` only) cap a group's rows in a rail panel and in one grown to the
whole rail: the heading still counts them all, and the group ends in "+N
more", which grows the panel, or, grown, opens the page its header opens. A
group not named shows every row, and a list that caps its groups isn't cut
at the panel's row cap. A page and an agent's read show every row
(`capGroups`, `VizView.rows.test.tsx`); `emphasis` (`list` / `table` /
`tree`) highlights rows with a truthy value; `reveal: <column>` (`list` /
`table` / `tree`) marks the row whose column is truthy as `emphasis` does and
scrolls it into view (nearest) when first drawn (`rowRevealed`). In a
`tree` the column is truthy on the row to show and on each branch above
it: those branches open (a lazy one is added to the open set once, so a
person can close it again; another run of the page with other params, the
tab reused for another Open in Files, opens them anew), and only the deepest revealed row is marked
(`ox-selected`, `data-reveal`) and scrolled to the middle
(`revealedTreeNodes`; the Directory page's `reveal` param, which Open in
Files sets);
`single_line: true` (`table` only) keeps each row on one line: every cell
is cut to its column with "…", its whole text on hover, and a cell's
`badges` stay whole at its right end (`ox-cell-text` in
`oxplow-kit.css`; a cut column lays the table out fixed);
`chartable: true` (`table` only) says the rows are data a chart can draw
(counts, values over time, a dataset's or a file's rows), so the page
offers **Show as** and its **Save as Page** on that table
(`TablePresentation`); a table of records (a log, problems, runs) leaves
it off, the default, since none of the other presentations helps there; `depth` (`list` / `table`) is
a whole number 0–8 that nests: in a full-width `list` a row followed by
deeper rows is their parent, and the two are one raised panel (the kit's
`ox-nest`, as the Work board's epics: the parent row its top line, with
its link, menu and fold; its bottom edge where the children end; panels
nest; `nestRows` in `vizModel.ts`), while a compact list (a rail panel) and
a `table` indent instead; `edge` (`list` / `table`) is a tone
(`danger`, `warning`, … as a column's `tone`) drawn as a bar down the row's
left side, an invisible one of the same width where it has none, so rows
line up without being boxed in (`rowEdge`; Task
List's urgent and high items). They are never shown as cells.

Every `list`, `table` or `tree` row's menu has Add
to Context (the first page it links to, else the row as text); a row drags
only where a drag action runs. A table or list is keyboard-driven (`useListNav`: ↑/↓,
Enter opens the cursor row's first link or runs its first row action;
usability.md "Keyboard").

### Actions

`actions:` on a page or a viz node: `{ id, label, command | open, input, row?,
group?, all?, form?, fixed?, fields?, about?, choices?, then?, when?, enabled?, fact?, primary?,
prominent?, submenu?, icon?, drag?, bulk?, key?, edit?, confirm?, options_from?, current?, also? }` (`PageAction`).
`input` binds `{{param.x}}` and, on a row action, `{{row.x}}`
(`{{row.x|json}}`: the JSON a text cell holds, typed; the one filter,
checked at load). A page action with `when` or `{{row.*}}` and no `row`
reads the page's first loader's one row. A drag action also binds
`{{before.x}}`, `{{after.x}}`, `{{onto.x}}`, `{{group.value}}`, and
`{{order.x}}` (a list of column `x` in the new order). A drag action runs only on a drop: it is never a menu item, a click, a key or a bulk button, and the loader refuses `drag` with `primary`, `form`, `group`, `key` or `bulk`.

An action that fails needs nothing from the page: core records it once
(Failed operations on the Alerts page) and shows it beside the button
that ran it, with Details; one pressed from a row's menu, whose control
is gone, is the toast's (usability.md "A person's command that fails").

- **`all: true` is a whole-viz action over every row the viz shows** (a
  Clear, an Enable All, a Retry all): the app offers its button only while
  the viz has rows (above). It is
  not a row, group, drag or edit action (`parse_actions` refuses the
  mix); the server runs it as any whole-viz action, rows or none, so the
  command must take an empty list.
- **`open: <column>` is an action that is not a command**: exactly one of
  `command` or `open` (`parse_actions` refuses both and neither). The column
  of the row the action is offered on (a whole-page action's first-loader
  row, a holds-one-row viz's, a row action's) holds the URI to open. Nothing
  runs: no bus run, no command run record, no `command.executed`. The press still goes
  to the server (`viz_actions::prepare_resolved` → `Prepared::Open`), which
  checks the row and `when` as for a command, and answers `{ "opened": <uri> }`;
  the desktop then opens it (`performVizAction`, as `open_after` does) and
  an agent's `oxplow_run_page_action` reads it. An `open` action takes no
  `input`, `form`, `fixed`, `choices`, `drag`, `bulk`, `edit` or `group`.
  The extension check names a column the loader lacks (`when` and `open`
  alike, for page and viz actions). `PageAction.command` is nullable in the
  bindings. The Text view's "Open current version" is one:
  `open: current_uri` over its loader's column.
- A **`point:`** action (instead of `command:`) runs whichever command
  answers an action point, for the context `context:` binds (bound as
  `input:` is: `{{row.x}}`, `{{param.x}}`, `{{order.x}}`, the drop's
  places). `PageAction.point` / `context` (stored in `input`);
  `prepare_resolved` → `Prepared::Point` → `run_page_point`
  (`viz_actions.rs`): the offer is asked as the viewer
  (`action_point_offer`, so `ui.accepts` / `about.accepts` apply), then the
  single command runs as `Actor::Page` with the offer's bound input. A
  `command:` beside `point:` names which, when several answer; several
  with none named is `Invalid`. A row nothing answers is **skipped**, not
  failed: no run, the outcome is `{ "skipped": <why> }` (the desktop toasts
  "<label>: skipped — <why>"), so `bulk` over rows of several stores works
  for the ones that have an answer. A `point` action takes no `form`,
  `edit`, `open`, `fixed`, `fields`, `choices` or `input`; `drag`, `bulk`,
  `row`, `options_from`, `when` work as for a command. A fixture presses it
  like any action (`press: { action, node, row }`, `expect: { ok, result }`).
  A `point:` no enabled extension declares is a **warning**
  (`action.unknown_point`, at `check` and at load: its owner may be off):
  "enable the extension that declares it, or check the name".
- An action runs as the page for whoever pressed it
  (`Actor::Page { page_id, on_behalf_of }`; `pages/actions.rs`,
  `viz_actions::prepare_resolved`), so it grants no power. A press names
  the open run (`run_id`), the node and the action; a row action names a
  row, and the server checks it is one of the node's rows. An agent
  presses one with `oxplow_run_page_action`; a command it may not run, or
  that needs a person's confirmation, is refused.
- `form: true` opens the command's form instead of running (the tab's
  modal, `TabModal`, or, when the form less its `fixed` fields is one text
  field, a prompt strip above the rows). What the person fills in runs,
  its `fixed` fields put back to the bound values. A refusal naming a
  field (`INVALID` with `field`) shows under that field; any other failure
  is recorded and shows beside the submit (usability.md "A person's
  command that fails"). A run that came back undoable toasts with Undo.
  The form is for a person:
  - the heading and the submit are the action's `label` less a trailing
    `…`; Cancel and Escape close it; the submit is the primary button,
    off only while a required field is empty (its hover says which);
  - `fixed` fields are never drawn (no raw ids). What the form is about
    is its subtitle: a row action's `about: <column>` (the row's words),
    else, for a page action with `fixed` fields, the page's title;
    `about` is for a row action's form and the column must be in the
    result (checked at load);
  - `fields: [name | { name, label?, help? }]` (the same `FormField` as a
    `form` node's `fields`, minus `secret` and `from`) lists the only
    fields shown, in order; the others keep `input`'s value. Lookup order
    for a field's text: `label` here, else the schema `title`, else the
    humanized name; `help` here, else nothing — the command's schema
    `description` is for agents and is never shown. Every name must be an
    input of the command (`check_action_fields`, at load, when the
    registry can be asked);
  - non-`fixed` `input` values are the fields' starting values; a
    `choices` field shows each row's `label`, sends its `value`, and
    starts on the one `input` names.
- `also: [<id>, …]` (a form action) puts other actions of the same viz in
  its form: quiet buttons at the left of its buttons (`SchemaForm`'s
  `leading`), each offered as on the form's row (`when`), pressed on that
  row as from its menu once the form closes (a command that asks asks
  then). Each must run at once (not a form, drag, edit, open or options
  action), be a row action when the form is one (a page action when not),
  and be in one form only; load derives its `in_form`, and the app leaves
  it off the row's menu, its click and keys, and the page's buttons
  (`rowMenuAction`, `offeredWholePage`). A form with `also` is always the
  modal, never the one-field prompt strip. AI Settings' provider
  Edit… holds its Remove.
- `help: <text>` (any action) is its hover, written for a person: what
  pressing it does when the label doesn't say (`actionHelp`). Nothing else
  is: a command's `summary` is written for agents (input names, ids,
  backticks) and is never a hover, as a field's help is never its schema
  `description`. No `help`, no hover; an icon-only button's hover is its
  label.
- `submit: <label>` (a form action) labels the form's button when the
  action's label is the wrong verb for it: an Edit… over something that
  exists submits with Save (`usability.md` "An action form is for a
  person"). Without it the button is the label without its `…`. Load
  refuses it on an action that isn't a form, and blank.
- `primary: true` (a row action) is what a click on the row, or Enter,
  runs: the first one the row is offered (`when`). It is also in the
  row's menu (no button of its own): a right-click on any row, or a
  table row's ☰ (`usability.md` "Per-row actions"). `prominent: true`
  keeps a page action a button in the nav bar; the rest go in the ☰ menu
  (`submenu` groups them). `bulk` runs once per marked row; `key` runs on
  the cursor row; `group: <value>` puts the button in that group's
  heading (it needs `group` on the viz and binds only `{{param.x}}`).
- An action's command may declare where a person goes after it
  (`ui.open_after`, [commands.md](./commands.md) "Offering a command to a
  person"): the page opens it once the action ran, bound from the run's
  result. What becomes of the acting page is `then`: `open` (default; Back
  returns), `replace` (it leaves history), `stay` (nothing opens) or
  `close`. Outside a page (a panel) a page opens in a new tab.
- **`options_from: <loader>` is one action with a choice in it** (a Mark
  ▸ of a list's stages, an Assign to ▸ of the open threads): the rows of
  that loader of the same page (`value`, `label`, an optional `group`)
  are its options. A row's menu draws it as a submenu, one entry per
  option (`viz-action-<id>-<value>`); `current: <column>` names the row's
  column holding the option it is in now, drawn checked and not offered.
  With `bulk`, the marks bar draws a select. The press sends the option's
  `value` (`PageActionCall.option`, `oxplow_run_page_action`'s `option`);
  the server finds that row in the run's loader (`pressed_option`,
  pages/actions.rs) and binds `{{option.value}}` / `{{option.label}}`, so
  only what the page offered runs. It is a row action only (no `drag`,
  `form`, `edit`, `group` or `key`), its `input` must use `{{option.*}}`,
  and `{{option.*}}` without `options_from` is refused (spec.rs); the
  loader must exist (schema.rs `options_loader_missing`) and `current`
  be a column of the viz's loader. The desktop reads the options from
  the run's loaders (`actionOptionsOf`, vizModel.ts).
- `edit: true` makes an action the Save of a `markdown` viz's editor. Its
  one input field bound to `{{row.<text column>}}` and not `fixed` takes
  the text (`markdown_problem`).

### Checks

- **Load** (`parse_page`, then the extension's load): a page file's own
  errors at `file:line`; **every reference to another page file is typed**
  (`pages/refs.rs`: `RefSite` is the one table of places — a param's
  `options_from`, a form's `choices` and field `from`, a column's
  `expand`, an `embed`, a `{ page, loader }` loader, `see_also`, a panel's
  body / collapsed / count / badge, a slot mount, a replacement — each with
  the kind it takes: a query for options and fields, a part or a page for
  what is drawn inside a host, a page for a link, any for a borrowed
  loader; `for_each_ref` is the one traversal, so a new place is one
  variant). At load the target of each must exist in this extension and be
  the right kind (`page_ref_problem`, `parse_panels`, the mount and
  replacement checks all call `refs::kind_problem`; only a form's `choices`
  / `from` may name the page itself); once every extension is loaded, a
  target in another extension is checked the same way (`check_cross_refs`:
  the wrong kind is an error and the page is dropped; one no enabled
  extension has is a warning, `page.ref_not_loaded`, and shows nowhere). A
  `component` node or `viz: custom` names a declared `custom_components`
  entry (`component_problem`); a `replaceable:` node names a target in the
  table, placed once per page (`check_page`); a renderer's `for`,
  `accepts`, `default`, `pinned` and `label` fit its resources
  (`renderer_problem`). A page that fails is dropped, with its error on the
  extension.
- **Layout warnings** (`pages::checks::layout_warnings`): load, validate,
  `v_extension.warnings` and a deploy's result carry them, each naming
  its page file and the fix after the dash. A warning never stops a page
  loading.

  | Rule | Limit |
  |---|---|
  | `filter` params on a page (a `switch`'s do not count) | 6 — fold related ones into one `choice`, or split the page |
  | options of a `choice` | 12 — use a `search`, or a page that lists them |
  | a param no loader of the page reads (`:x` whole token, a date_range also `:x_from` / `:x_to`, an action's `{{param.x}}`, a column that `select`s or `highlight`s it, a form's defaults, the `label`); not checked on a page with an `embed`, `slot`, `component`, `replaceable` node or `viz: custom`, which pass the params on | none — remove it, or read it |
  | description of a listed page (one with a `category`) | 200 characters |
  | declared `columns` of a `table` / `list` (not on a page with `tool:`, whose rows are for an agent) | 8 — put the rest in a node a row `select`s |

- **`extension check` dry-runs pages** (`pages::checks::dry_run`): each
  `sql` loader runs once with the params' defaults (an earlier loader
  reads as a table), so a query that fails, and a viz node naming a column
  its loader does not return, are found before deploy. `command` and
  `page` loaders do not run (a check acts as no one), so a node they feed
  is not column-checked. `pages::checks::text` renders the dry run as
  text; the impact review compares it between two versions ("Reviewing by
  impact").
- A slot mount whose host page is not loaded, or has no slot by that
  name, warns (`"… shows nowhere"`).

### Custom components

A page's `component` node and `viz: custom` run a web bundle from the
extension's `custom_components`, sandboxed, fed the page's loaders. The
reference is extensions-components.md "Custom components" below and `docs/guide/pages.md`. A page
whose view is one `component` node fills the page under oxplow's bar
(a custom page; Bundled's Work board is an example).

### Agents

`oxplow_find_page { question }` (answers, then titles and descriptions),
`oxplow_run_page` (the page's text and rows; up to 200 rows a loader as
JSON, 50 as text, with `truncated`), `oxplow_run_page_action`,
`oxplow_show_page` (an inline `spec`, or an existing page with params,
beside the conversation), `oxplow_get_open_page` (the page's tree, the
viewer's filters and picks and the focused node). `oxplow_validate_extension`
checks a page before deploy, and `$OXPLOW_BIN extension test <name>` runs
its fixtures.
`v_page`, `v_page_answer` and `v_page_param` list the loaded pages
for SQL.

## Registry settings forms

`viz: settings` draws the standard registry editor from `v_config_value` rows
(the page's query chooses them; the viz shows every row). `settings: { level }`
(`VizSettings`) saves every change at that level and drops the level choice:
how an extension page edits its own settings (oxtask's task workflow part), with
label, control and validation from the registry and no command of its own.
The foundation Settings index links to `settings-category` with `category`, `q`
and optional `setting` parameters. The visualization edits through the public
config commands and uses per-level inventory statuses; it never reads secret
plaintext. Inline read-only page specs reject this acting visualization, as they
reject forms. The `management` page holds operational tools formerly in Settings.
