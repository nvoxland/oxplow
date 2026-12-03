# Visualization: views and explainers filled from data

Pages can show more than tables: timelines, flame graphs, treemaps, graphs
and guided walkthroughs of code. The rule they share is the reason they
exist: **the page says what to show; core fills the content from data,
live, in the reader's stream**. An agent writing an explainer chooses the
question, the order and the prose; the code, the runs, the edges and the
sizes come from datasets and from code anchors. So the content can't be
invented, it stays current as the code changes, and it is right in each
worktree.

The page format itself is `extensions-pages.md`; this is the map of the
visual pieces, why they are shaped this way, and where each lives.

## The rules every view follows

- **Its input is rows** of one loader. Nothing is drawn from text an agent
  wrote, except the prose it says outright.
- **A mark is a row.** A column's `select: <param>` makes a click on a bar,
  a line's point, a treemap or flame leaf, a span pick its row, as a table
  row does (`rowPicks`, `components/charts/chartMarks.ts`). The marks are
  one listbox and one tab stop, the arrow keys between them. A graph's node
  is not a row: `graph.select` sets a param to the node's id. A matrix
  cell is a row (the last of those that make it): a click picks it. A
  matrix with `square: true` has the same keys on both axes (the union, first
  seen), so the diagonal is a key with itself; the 40 limit counts the union.
- **One colour scale for numbers** (`viz/colorScale.ts`, shared by `matrix`
  and the hierarchy vizes): up to five quantile steps, each holding about the
  same number of values, so a skewed sample (a few huge counts) still shows its
  small differences; a tied value fills one step and what remains is split
  again, so distinct values get distinct steps; the legend gives each step's
  real range, with enough decimals that no two read the same. A treemap or
  flame folder is coloured by its leaves' weighted mean, which can fall between
  two steps' ranges; it takes the step it falls in.
- **The agent's text carries the same facts** (`viz_text.rs`): a person and
  an agent asking about the same page read the same answer.
- **It says what it left out.** Each view has a cap (spans 1000, graph 50
  nodes, matrix 40 rows and 40 columns, the text form's line budget) and counts what is past it, the
  deepest or least connected first.
- **Theme tokens only**: `--chart-1..8` for categories, `--chart-seq-1..5`
  for a number (`theming.md`).

## The views

| View | Answers | Code |
|---|---|---|
| `bar`, `line` (+ `select_range`) | how a number moved; drag a range to filter | `DailyBarChart`, `TrendChart` |
| `spans` | what happened when, in lanes, nested | `viz/spans.ts`, `SpansViz.tsx` |
| `treemap`, `flame` over `hierarchy` | where the size or the time went | `viz/hierarchy.ts`, `HierarchyViz.tsx` |
| `graph` | what depends on what | `viz/graph.ts` (dagre), `GraphViz.tsx` |
| `matrix` | what touches what, at scale (rows by columns, a colour per cell) | `viz/matrix.ts`, `MatrixViz.tsx`, `viz/colorScale.ts` (shared with `hierarchy`) |
| `walkthrough` | how a flow runs, step by step, beside its code | `WalkthroughViz.tsx` |

Matrix sizing (`matrixCellWidth`, `MatrixViz.tsx`): a cell is as wide as its
widest text (at most 160px), then shrunk so the label column, the cells and the
header's slanted overhang fit the scroller's measured width (ResizeObserver; an
unmeasured 0 keeps the text width), never below 18px. A cell narrower than its
text draws no number: its colour, title, aria label and the legend carry the
value. Only below the minimum does it scroll sideways (`overflow-x: auto`, the
row labels sticky left); it has no height cap of its own, the page scrolls down.
A height-capped box with a sticky header was tried and dropped: fitting the
width makes it rare, and the inner scroll fought the page's.

Bar labels: a date axis shows the first and last label (it is a date axis when
the raw x values are times, `barRows` `time`; a formatted timestamp label is
still one); category bars each carry a clipped label (ellipsis, full text in the
title), thinned to every k-th past 12 bars; a shown label spans the k bars it
stands for, and a prefix every label shares (`oxplow-`) is left off the drawn text
(the title keeps the whole name) so the part that differs is what shows. Every
bar's tooltip is `label: value`.

A walkthrough drives other nodes by data, not by a second param: rows of
another node carry the step they belong to (its 0-based index) in a column
that `select`s the walkthrough's own `step` param (`role: view`, which the
column does not turn into a `selection`). The node's marks of the shown
step are selected; a mark click sets `step`. Reordering steps means
renumbering that column.

Each is described where its block is (`extensions-pages.md` "View
nodes"), with a parsed example in the skill's `view-nodes.md`.

## Data the views read

- **Recorded work**: requests, turns, tool calls, subagents, runs, test
  runs (`data-model.md`, `work-tracking.md`) — the request summary's
  Timeline (`spans`) and Where its time went (`flame`).
- **Code relations**: `v_code_relation`, what each stream's files import,
  stored once per file version with the symbol index and resolved against
  the reading stream's tree when read (`language-support.md` "Relations").
  The Crate map is a `graph` of it. oxplow fills only symbols and imports
  itself; calls, implementations and references come from the language
  servers on request (`language-support.md` "What oxplow reads from code
  itself"), so a view never draws a call or implements edge guessed by
  name.
- **Anchors**: a loader's `anchors: <column>` resolves symbol and file-range
  URIs in the reader's worktree and says whether the code changed since its
  pin (`language-support.md` "Resolving a ref", `pages/anchors.rs`).

## Where an explainer lives

An agent answering now opens a temporary page (`oxplow_show_page { spec }`);
the person saves what is worth keeping. A page the team should have goes in
the project's own extension — in this repository
`.oxplow/extensions/oxplow-custom/` (Agent work, Hotspots, How a command
runs, Crate map, Crate matrix, How a file snapshot becomes symbols, How
oxplow decides a file is build output). The skill's `explainers.md` is what agents are taught.

A project extension is held whole when one of its declarations fails to
load (`extensions-activation.md`): a broken page there also stops that
extension's collectors until it is fixed. Validate (`oxplow_validate_extension`)
and run its fixtures before deploying; a page that uses a view the running
core doesn't know yet fails to load, so deploy it only after the core that
has the view runs.

## Not yet built

- Calls, implementations and references as read models the language
  servers fill on request, and a call-graph view on them. oxplow does not
  extract these by name (`language-support.md` "What oxplow reads from
  code itself").
- Read-only pages that send the reader's choice back to the agent.
