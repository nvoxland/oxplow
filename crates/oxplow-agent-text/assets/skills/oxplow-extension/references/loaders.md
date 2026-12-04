# Loaders (`loaders:`)

`loaders:` is a mapping of named loaders. Each gets rows; a node shows one by
`from: <name>`. Loaders run **in order** and a loader reads only the ones
**before** it. One that fails carries its error and the rest of the page
still shows. A loader no visible node shows still runs when a later loader,
an embed or the badge uses it; one only a hidden `switch` child shows does
not.

A page with `for:` (a resource page, `page-format.md` "Renderers") also has
one loader you never write: `content`, always first, the record its `uri`
names. Read it like any earlier loader (`SELECT … FROM content`, `{ from:
content.path }`); the name is reserved.

A loader has exactly one of `sql`, `command`, `page`, `rows`, `parse` or `grep`, plus
optional `columns` (keys, labels and formats its nodes default to) and
`empty` (text when it has no rows).

**Names** are lowercase letters, digits and `_`, starting with a letter.
Never `v_…`, `m_…`, `temp` or `main`: they must not look like a dataset.
Never a SQL keyword SQL can't name a table by (`order`, `group`, `from`,
`commit`, `add`; `row` and `key` are fine): check says which.

**Args** (`params:` of a sql or page loader, `args:` of a command loader)
are `{ param: <name> }` (a page param), `{ from: <loader>.<column> }` (an
earlier loader's **first row**) or a literal.

## `sql`

```yaml
loaders:
  base:  { sql: "SELECT id, state FROM v_oxplow_task" }
  open:  { sql: "SELECT * FROM base WHERE state = :state" }   # base is a table
  child:
    sql: "SELECT title FROM v_oxplow_task WHERE parent_uri = :p"
    params: { p: { from: open.id } }
```

- One read-only statement over the `v_*` datasets (`oxplow_query_sql`'s rules;
  read column names from `v_field`, never guess).
- `:name` binds a page param or a `params:` entry. An earlier loader reads
  as a **temp table of its name**; naming a later one is an error.
- It runs again when a dataset it read changes.
- To open another page from a cell, select its URI: `uri('oxplow/commit',
  'sha', sha)`; see `semantic-layer.md`.

## `command`

```yaml
loaders:
  defs:
    command: oxplow.page.describe
    args: { uri: "oxplow:oxplow/file?filesystem=oxplow:extensions&path=acme/pages/list.yaml" }
    reads: [v_page]
    items: nodes
```

- Only a **read** command runs (access `View` or `Read`), as the viewer;
  writes are actions.
- Say what makes it run again: `reads: [datasets]` or `refresh: manual` /
  `refresh: { every: 30s }`. Neither is an error.
- The result is `{ columns, rows }` as is, an array of objects (a row each),
  else one `value` row. `items: <field>` takes the list inside the result's
  `<field>` as the rows (a command that returns `{ title, nodes: […] }`).
- **One command, several lists: run it once.** An `items:` loader runs
  the command again for each loader that names it (the run memo keys on
  the loader, `items` included), so a page that shows three lists of one
  result would run it three times. Instead declare one command loader
  with no `items:`, whose single row holds each list as a JSON column,
  and read each list with a `sql` loader over it (an earlier loader is a
  table):

  ```yaml
  loaders:
    page: { command: oxplow.page.describe, args: { uri: … }, reads: [v_page] }
    params:
      sql: "SELECT j.value ->> '$.name' AS name FROM page, json_each(page.params) j"
    loaders:
      sql: "SELECT j.value ->> '$.name' AS name FROM page, json_each(page.loaders) j"
  ```

  Use `items:` for a command that returns its only list.
- A table whose query is only known at run time (which dataset, which
  columns, from params): build the SQL in a `sql` loader, then run it with
  the read command `oxplow.sql.query { sql }` — `args: { sql: { from:
  query.sql } }` — which returns `{ columns, rows }` over the same `v_*`
  datasets.

## `page`

```yaml
loaders:
  count: { page: acme/numbers, loader: count, params: { n: 1 } }
```

Runs that page, part or query and takes its loader `loader`. Pages nest at most 8 deep;
the same definition with the same inputs runs once per run, embeds included.

## `rows`

```yaml
loaders:
  colors: { rows: [{ state: failed, tone: danger }, { state: passed, tone: success }] }
```

Inline rows (columns are the first row's keys). Use for lookup tables, a
snapshot of numbers you computed, and the `choices` of a form. A list two pages share is a query.

## `parse`

```yaml
loaders:
  rows: { parse: csv, text: { from: content.text } }
  doc:  { parse: yaml, text: { param: spec } }
```

One text as rows: `parse` is `csv`, `tsv`, `json` or `yaml`; `text` is an
arg (a resource page's `content.text`, a param, or the text itself).

To read a project file by path, give `file: <path>` in place of `text`
(`doc: { parse: json, file: .oxlintrc.json }`): a path from the project root,
one file (no glob, no `..`). It reads the stream's latest snapshot as `grep`
does, runs again after a capture that changed the file, and has `grep`'s
rules (below): the extension needs `permissions: [files.read]`, an inline
page needs nothing, and another extension can't read its rows. No capture
yet is no rows; a capture without the file, a file over 2 MiB, or one that
isn't text is the loader's error.

- A CSV or TSV is a table: the first record names the columns (a blank
  header is `column_<n>`, a repeat `<name>_<k>`), every cell is text, a
  short record is padded with nulls. Show it with `viz: table`.
- A JSON or YAML document is a tree, one row per value: `id` (its JSON
  pointer, `/items/0`), `parent` (none at the top), `name` (the key or
  index), `kind` (`object`, `array`, `string`, `number`, `boolean`, `null`),
  `value` (a scalar's text) and `count` (a container's children). Show it
  with `viz: tree, tree: { id: id, parent: parent, label: name }` and the
  `value` and `kind` columns; or query it as a table like any earlier
  loader (`SELECT value FROM doc WHERE id = '/name'`).
- A text that isn't the format is the loader's error, shown where the rows
  would be; an empty text is no rows.

## `grep`

Facts that live in source text (routes, config keys, error codes, TODOs):
search the repo's files, live, instead of copying them into the page.

```yaml page
title: HTTP routes
description: Each route the API defines, with the file and line it is in.
loaders:
  routes:
    grep:
      files: "src/**/api/*.clj"
      match: '\(defendpoint\s+:(?<method>\w+)\s+"(?<route>[^"]+)"'
  by_method: { sql: "SELECT method, count(*) AS n FROM routes GROUP BY method" }
view:
  stack:
    - title: Routes
      viz: table
      from: routes
      columns:
        - { key: method }
        - { key: route }
        - { key: path, link: { kind: file, line: line } }
    - { title: By method, viz: bar, from: by_method, chart: { x: method, y: n } }
```

- `files`: a glob from the project root (`*` stays in a folder, `**`
  crosses them). `match`: a regular expression (Rust syntax), matched line
  by line. `max`: at most this many rows, 1 to 1000 (default 1000).
- `multiline: true`: the pattern sees each whole file, so a match may span
  lines (a route object, a union's members): a row per match. `^` and `$`
  match at each line's ends; `.` stops at a line break unless the pattern
  says `(?s)`, so cross lines with `\s*` or `[\s\S]*?`.
- Rows: `path`, `line` (where the match starts), `end_line` (where it ends:
  `line` unless `multiline`), `text` (the lines it spans, trimmed, each run
  of white space one space, cut at 300 characters), `symbol` and
  `symbol_name` (the narrowest `v_symbol` definition `line` is in: its uri
  and name, NULL outside any), then one column per **named group**
  (`(?<name>…)`), whole, never cut; NULL when the group took no part. In
  path then line order. Past `max` the result says
  `truncated`, and the files after that hit are not read. A file over 2 MiB
  is not searched; the page says which, in a note under the rows
  (`notes` in `oxplow_run_page`'s json).
- It reads the stream's latest snapshot, so it follows the code as the
  work changes it, and runs again after a capture that changed a file
  `files` keeps.
- **The extension needs `permissions: [files.read]`** (the person approves
  it at deploy); without it the extension doesn't load. An inline page
  (`oxplow_show_page { spec }`, an `oxplow-page` block) needs nothing.
- **Another extension can't read its rows**: a `{ page, loader }`,
  `options_from` or form `choices` naming it, or any loader whose rows came
  from it (on its page or through another of its extension's pages), is
  refused. Embedding the page is fine.
- Two greps are joined by line proximity in a later `sql` loader: each
  `perm` hit within three lines below a `route` hit in the same file.

  ```yaml
  loaders:
    routes: { grep: { files: "src/**/*.ts", match: 'route\("(?<route>[^"]+)"' } }
    perms:  { grep: { files: "src/**/*.ts", match: 'requires\("(?<perm>[^"]+)"' } }
    joined:
      sql: |
        SELECT r.path, r.route, p.perm
        FROM routes r JOIN perms p
          ON p.path = r.path AND p.line BETWEEN r.line AND r.line + 3
  ```

  `symbol` is the narrowest definition, and `v_symbol` holds TypeScript's
  functions and arrow bindings, class members, interfaces, types, enums,
  namespaces and top-level `const`/`let`, not object-literal properties or
  array elements: a hit inside one names the declaration around it.
- `anchors:` does not apply to grep rows: a grep row has no pinned revision.
  Use `anchors:` for notes pinned to a symbol or a file range.
- In a fixture, give the files with `given: [{ observe: { snapshot: {
  files: [{ path, body }] } } }]`:

  ```yaml
  given:
    - observe: { snapshot: { files: [{ path: src/api.clj, body: "(defendpoint :get \"/a\" [])" }] } }
  when: { page: acme/routes }
  expect: { loaders: { routes: { rows: [{ method: get, route: /a, line: 1 }] } } }
  ```

## Anchors (`anchors: <column>`)

A loader that says `anchors: <column>` has each row's anchor resolved by
core in the reader's stream: a symbol URI, or a file URI with `#lines=a-b`,
either pinned with `rev=git:<sha>` or `rev=snap:<id>`. Each row gains
`anchor_path`, `anchor_from`, `anchor_to` (the lines now; NULL when gone)
and `anchor_state`: `current` (its text is what it was at the pin),
`changed`, `missing` (not in this stream), `unpinned` (no `rev=`) or
`pin_gone` (that version is gone), or `invalid` for a row whose anchor
isn't a symbol or a file range with `#lines=`. A `walkthrough` reads them; any viz can
show `anchor_state` to say a note is out of date.

## Budgets

Do filtering, grouping and `LIMIT` in SQL. `oxplow_run_page` shows up to
200 rows per loader (json) with `truncated`, 50 in text. Keep a page to a
handful of loaders; one nothing shows is wasted work.

**Filter a large dataset by a constant, never a join from an earlier
loader.** An earlier loader is a temp table, and `FROM about a JOIN v_fact f
ON f.measure_key = a.key` makes SQLite scan every fact (on a real project it
times out at 5 s). Write the filter as a scalar subquery instead —
`FROM v_fact f WHERE f.measure_key = (SELECT key FROM about)` — which is
evaluated once and uses the index; for a two-step lookup, `f.capture_id IN
(SELECT c.id FROM v_capture c WHERE c.producer = (SELECT id FROM about))`.
Order newest-first by the row's `id`, not a timestamp from a joined table.
A fixture's throwaway data is too small to show this: check such a page with
`oxplow_run_page` on the project's own data.

**Read each CTE once.** SQLite pushes a `WHERE` into a CTE read once, but a
CTE read again (in a second `FROM`/`JOIN`, a `NOT EXISTS`, the other arm of
a `UNION`) is computed whole first, for every row the dataset has. Read it
once: fold "the thread's items, else the pool" into one pass with a flag and
a window (`max(mine) OVER ()`), or let each `UNION` arm spell its own join.
A CTE that already filters itself to a few rows (one thread's sessions, one
page's row) costs nothing read again: keep the plainer SQL there.
