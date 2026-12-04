# Cheat sheet: the syntax on one page

The forms you look up most, each with the reference that has the rest.

## Make one and run the loop

```sh
$OXPLOW_BIN extension new page <name> --origin <your request ref>   # from the project root
$OXPLOW_BIN extension add page <slug>            # one more in an extension that exists
$OXPLOW_BIN extension test <name> [--only <fixture>]
```

`oxplow_validate_extension` after every edit; `oxplow_run_page { page,
draft: true }` to look over real data; `oxplow.extension.deploy { name }` to
make it live (`development-cycle.md`).

## A page (`pages/<slug>.yaml`)

```yaml page
title: Where the commands are
description: Each command handler in the code, by file, with its line.
params:
  - { name: stream_id }
  - { name: q, type: search, role: filter }
answers:
  - { question: "Where are the command handlers?" }
loaders:
  handlers:
    sql: |
      SELECT name, kind, path, start_line FROM v_symbol
      WHERE stream_id = :stream_id AND name LIKE '%handle%'
        AND (:q IS NULL OR name LIKE '%' || :q || '%')
      ORDER BY path, start_line LIMIT 200
    empty: No handlers match.
view:
  stack:
    - { title: About, hide_title: true, markdown: "Every handler, where it is defined." }
    - id: handlers
      title: Handlers
      viz: table
      from: handlers
      columns:
        - { key: name, highlight: q }
        - { key: kind }
        - { key: path, link: { kind: file, line: start_line } }
        - { key: start_line, label: Line }
```

- **Every section of a `stack`, `grid` or `switch` needs a `title`**, a
  markdown note too: add `hide_title: true` to keep the heading off the
  page. Contents and agents still read it (`view-nodes.md`).
- **`columns:` lists every column you want to see.** A loader column it
  doesn't name is hidden (it still feeds links and actions). To change one
  column, list the others too.
- Params: `stream_id`, `thread_id`, `request_id` and `uri` fill themselves
  but must be declared. A `search` box takes `role: filter`; a param that
  says what the page is about stays `resource` (`page-format.md`).

## Loaders (`loaders.md`)

One of `sql`, `command`, `page`, `rows`, `parse`, `grep`, in order; a loader reads
only the ones before it, as a table of its name.

| Kind | Form |
|---|---|
| sql | `{ sql: "SELECT … FROM v_x WHERE a = :param", params?: { p: { from: earlier.col } } }` |
| command | `{ command: <read command>, args, reads: [v_x] }` (or `refresh:`) |
| page | `{ page: ns/slug, loader: name, params? }` |
| rows | `{ rows: [{ a: 1 }, { a: 2 }] }` |
| parse | `{ parse: csv \| tsv \| json \| yaml, text: { from: content.text } }`, or `file: <path>` for a project file (latest snapshot; needs `permissions: [files.read]` like grep) |
| grep | `{ grep: { files: "src/**/*.rs", match: 'fn (?<name>\w+)', max?, multiline? } }`: rows `path`, `line`, `end_line`, `text` (the lines matched, trimmed, cut at 300 characters), `symbol`, `symbol_name` (the definition it is in) + each named group (whole, never cut); `multiline: true` matches across lines; needs `permissions: [files.read]`. Test it with `given: [{ observe: { snapshot: { files: [{ path, body }] } } }]` (`loaders.md`) |

Code facts are live datasets: `v_symbol` (definitions with `path`,
`start_line`), `v_code_relation` (imports), `v_snapshot_file`. Read the
columns before writing SQL: a bad column's error lists the real ones.

**Notes that know when they go stale:** `anchors: <uri column>` on a loader
adds `anchor_state` (`current`, `changed`, `missing`, …) to each row; a
`walkthrough` reads it, any table can show it. Pin with `&rev=git:<sha>`.
`oxplow_ref_drift` checks a link by hand (`explainers.md`). `anchors:` is for
pinned notes; a `grep` row has no pin, so it does not apply to one.

## Viz nodes (`view-nodes.md`)

| `viz` | Its block |
|---|---|
| `table`, `list` | `columns:`; `group: { by }`, `depth`, `fold`, `single_line` |
| `number` | the first cell |
| `markdown` | `markdown: { text: <column> }` |
| `bar`, `line` | `chart: { x, y, series? }` |
| `treemap`, `flame` | `hierarchy: { size, path \| id + parent, label?, color? }` |
| `graph` | `graph: { source, target, label?, weight? }` (a row per edge) |
| `tree` | `tree: { id, parent, label }` |
| `spans` | `spans: { start, label, end?, lane?, parent? }` |
| `walkthrough` | anchored rows (`explainers.md`) |
| `detail`, `sections` | one row's facts; a subsection per row |

Static text is `{ title, markdown: "…" }`; a part or another page is `{ embed: { page: ns/slug, params? } }`.

**Column keys:** `key`, `label`, `width`, `format` (`date`, `relative`,
`bytes`, `duration`, `integer`, `percent`, `badge`, `markdown`, `items`,
`marks`, …), `link`, `select: <param>` (a click picks the row), `highlight:
<param>`, `icon`, `tone`, `expand`, `when`.

**Links:** `link: { kind: file, line: <column> }` opens the file at that
line (the cell holds the path); `kind: page` any URI; also `knowledge`,
`commit`, `metric`, `request`; `from: <column>` when the id is in another
column.

## Fixtures (`fixtures/<example>.yaml`, `testing.md`)

```yaml
given:
  - { command: oxtask.task.create, input: { title: A }, bind: a }
when: { page: my-page, params: { stream_id: 1 } }
expect:
  loaders:
    handlers: { rows: 2 }
  text: { contains: ["Handlers"] }
```

How `expect` compares, everywhere:

| You want | Write |
|---|---|
| exactly n rows | `rows: 2` |
| the loader ran, any rows (even none) | `rows: $any` (not `{ $any: true }`) |
| these rows, in order, only the keys named | `rows: [{ name: A }, { name: B }]` |
| these rows among others, any order | `rows: { contains: [{ name: A }] }` |
| the whole value, every key | `{ $exact: … }` |
| a refusal | `refused: <part of the reason>` |

An object matches on the keys it names. A failed `expect` reports
`{ pointer, expected, actual }`: read the pointer first.
