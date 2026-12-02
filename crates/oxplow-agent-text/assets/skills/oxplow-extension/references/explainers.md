# Explainers: pages that help a person understand code and work

An explainer answers one question about this codebase or its work — how
does X run, where does the time go, what depends on what, what changed —
with a page whose content comes from data. You choose what to show and in
what order; oxplow fills in the code, the runs and the numbers, live, in
the reader's own stream. Nothing on the page is text you copied from the
code, so it can't be wrong when it is written, and it says so when the code
changes after.

## The rules

1. **One question, in the title.** "How a command runs", "Where request
   req42's time went", "Which crates import which". A page that answers
   three questions answers none.
2. **The answer is visible with no click.** The first view says it; clicks
   (a pick, a zoom, a step) add detail. Most readers don't click.
3. **Every element comes from data.** Code from anchors (`anchors:`),
   edges from `v_code_relation` (imports) or recorded runs, sizes from
   datasets. Write prose only for what data can't say: why, and in what
   order to read. Calls and implementations are not in a dataset: ask the
   `oxplow_code_call_hierarchy`, `oxplow_code_references` and
   `oxplow_code_definition` tools while you write, and anchor what they
   find.
4. **Small enough to read.** Aggregate and filter in SQL first: folders,
   not files; the 50 most connected nodes; one request, not all of them.
   A view says what it left out; plan for it not to.
5. **Pin what you explain.** An anchor names the version you read it at
   (`&rev=git:<HEAD sha>` for committed code, `&rev=snap:<id>` for a
   snapshot), so the step says when its code changed since you wrote it.

## Which view answers which question

| Question | View | Data |
|---|---|---|
| How does this flow run, step by step? | `walkthrough` over anchored rows | `anchors:` on symbol or file-range URIs |
| What happened, when, in what order? | `spans` (lanes, nested) | `v_agent_turn`, `v_tool_call`, `v_contribution_run`, `v_test_run` |
| Where did the time (or the size) go? | `flame` / `treemap` over a `hierarchy` | durations, `v_symbol` extents, churn |
| What depends on what? | `graph` | `v_code_relation`, `v_event.cause`, `parent_run_id` |
| What touches what, at scale (many by many)? | `matrix` | folder by folder imports, file by week churn, test by run |
| How did a number move? | `line` with `select_range` | `metric_grid`, datasets over time |
| Which item is it? | `table` / `list` with a `select` column | any |

Charts pick rows like tables do: a column's `select: <param>` on a bar, a
point, a tile, a span, a leaf. Put a detail node under the chart that reads
the param.

## Where it lives

- **Answering now:** `oxplow_show_page { spec }` with the page YAML: a
  temporary page, opened for the person, read-only. Start here.
- **Worth keeping:** the person saves it from the page (Save as page, or as
  a knowledge page), or write it as a page in the project's own extension
  (`.oxplow/extensions/oxplow-custom/pages/`, with a fixture, below) when
  the team should have it. The page id is `oxplow_custom/<slug>`.

## Anchors

A symbol's URI is its `v_symbol.uri`, exactly as stored (copy it; don't
build it); add `&rev=` to pin it. The query parameters (`path`, `symbol`,
`rev`) may come in any order: URIs are compared in one sorted form. Some are percent-encoded, a trait
implementation's method for one:
`oxplow:oxplow/symbol?path=src/a.rs&symbol=%3CFoo%20as%20Bar%3E::run`. The commit
you are on: `git rev-parse HEAD`.

`v_symbol` and `v_code_relation` hold one row per stream, so a repeat of a
row is another stream's copy, not history: filter `stream_id = :stream_id`
(declare that param) every time.

```sql
SELECT name, kind, start_line, end_line, uri FROM v_symbol
WHERE stream_id = :stream_id AND path = 'src/commands/bus.rs'
  AND container = 'CommandBus' ORDER BY start_line
```

A loader that says `anchors: <column>` gains `anchor_path`, `anchor_from`,
`anchor_to` and `anchor_state` per row (`loaders.md` "Anchors"). A
`walkthrough` draws them; a table can show `anchor_state` to say a note is
out of date.

A walkthrough can drive another node. Give that node's rows a `step`
column (the step's 0-based position in the walkthrough) and
`columns: [{ key: step, select: step }]`: the marks of the shown step are
highlighted and a click on a mark moves the walk. Renumber the column if
you reorder the steps. See the example in `view-nodes.md`.

## Example: how a request is recorded, beside its own runs

```yaml page
title: How a request is recorded
params:
- { name: step, role: view, default: '0' }
- name: request
  default: req1
loaders:
  steps:
    anchors: anchor
    rows:
    - title: A prompt opens a turn
      body: The harness's prompt hook reaches oxplow; the turn it opens starts a request unless it continues one.
      anchor: "oxplow:oxplow/symbol?path=src/hooks/ingest.rs&rev=git:0123456789abcdef0123456789abcdef01234567&symbol=ingest"
    - title: Each tool call is a span
      body: A call is recorded when it starts and closed when it ends; one the harness reports only at its end is a moment.
      anchor: "oxplow:oxplow/file?path=src/hooks/ingest.rs&rev=git:0123456789abcdef0123456789abcdef01234567#lines=40-60"
  calls:
    sql: |
      SELECT c.id, c.tool, c.started_at, c.ended_at, c.kind
      FROM v_tool_call c
      WHERE c.turn_id IN (SELECT id FROM v_agent_turn
                          WHERE request_id = CAST(substr(:request, 4) AS INTEGER))
view:
  stack:
  - id: walk
    title: How a request is recorded
    viz: walkthrough
    from: steps
    walkthrough: { title: title, body: body, step: step }
  - id: calls
    title: This request's calls
    viz: spans
    from: calls
    spans: { start: started_at, end: ended_at, label: tool, tone: kind }
```

## Example: what depends on what, and where the code is

```yaml page
title: Folders by size and their imports
params:
- { name: stream_id }
- { name: folder, role: view }
loaders:
  sizes:
    sql: |
      SELECT path, max(end_line) AS lines FROM v_symbol
      WHERE stream_id = :stream_id GROUP BY path
  edges:
    sql: |
      SELECT rtrim(path, replace(path, '/', '')) AS source,
             rtrim(target_path, replace(target_path, '/', '')) AS target,
             count(*) AS n
      FROM v_code_relation
      WHERE stream_id = :stream_id AND kind = 'import' AND target_path IS NOT NULL
      GROUP BY 1, 2 HAVING source <> target
      ORDER BY n DESC LIMIT 200
view:
  stack:
  - id: map
    title: Code by size
    viz: treemap
    from: sizes
    hierarchy: { path: path, size: lines }
  - id: deps
    title: Folder imports
    viz: graph
    from: edges
    graph: { source: source, target: target, weight: n, select: folder }
```

## Example: a fixture for an explainer

`fixtures/<slug>-walks-and-draws-the-imports.yaml` makes the data the page
reads (`observe` a snapshot of files), runs the page and checks what it
shows. The walk's code is in the reader's stream, not the throwaway one,
so its steps say `missing`; check the count, the nodes and the edges.

```yaml
requires: [oxplow-rust]          # the pack that finds the imports
given:
  - observe: { snapshot: { files: [{ path: src/b.rs, body: "pub fn take() {}\n" }] } }
  - observe: { snapshot: { files: [{ path: src/a.rs, body: "use crate::b::take;\n" }] } }
when: { page: how-it-runs }
expect:
  loaders:
    steps: { rows: 2 }
    edges: { rows: [{ source: src/a.rs, target: src/b.rs }] }
  nodes:
    - { id: walk, viz: walkthrough }
    - { id: imports, viz: graph }
```

## Before you show it

- `oxplow_validate_extension` (a file) or open it with `oxplow_show_page`
  (a spec) and read `oxplow_run_page`'s text: it is what the person's
  picture says, in words. Every step should have its code; no anchor should
  be `missing` or `invalid` in the stream you wrote it in.
- To see each anchor's state, run `oxplow_run_page { format: json }` and read
  the `anchor_state` field of the steps loader's rows (`current`, `changed`,
  `missing`, `unpinned`, `pin_gone`, `invalid`).
- Say in one line what the page answers and how to read it.
