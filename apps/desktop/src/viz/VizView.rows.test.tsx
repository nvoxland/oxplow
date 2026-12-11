import { afterAll, afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, fireEvent, render as rtlRender, waitFor } from "@testing-library/react";

import type { ReactElement, ReactNode } from "react";
import type { VizConfig, ColumnLink, VizRun, SqlCell } from "../tauri-bridge/generated/bindings.js";
import { VizActionRunnerContext, type VizActionRunner } from "./vizActionRunner.js";
import { VizPagesContext } from "./vizPages.js";
import { PageNavigationContext, type PageNavigation } from "../tabs/PageNavigationContext.js";

// A viz node's rows can be grouped under headings (with actions there),
// styled from their own columns, and dragged only where a drag action runs.

const realApi = { ...(await import("../api.js")) }; // a copy: `mock.module` patches a loaded module in place
const actionRuns: { action: string; row: unknown }[] = [];
// An extension's command about notebooks, in the Open In group.
const notebookCommand = {
  id: "acme.notebook.open",
  summary: "",
  input_schema: {},
  job: false,
  confirm: "never",
  undoable: false,
  lifecycle: "stable",
  atomicity: "tx",
  access: "write",
  needs: [],
  ui: { label: "Jupyter", group: "Open In", keywords: [], about: "oxplow/file", input: null, form: null, open_after: null, background: false, shortcut: null, while_typing: false, menu: null, when: null },
};
mock.module("../api.js", () => ({
  ...realApi,
  listPersonCommands: async () => [notebookCommand],
  refCommands: async (ref: string) => (ref.endsWith(".ipynb") ? ["acme.notebook.open"] : []),
  subscribeOxplowEvents: () => () => {},
  listExtensions: async () => [],
  querySql: async () => ({ columns: [], rows: [], truncated: false, reads: { datasets: [], tables: [], measures: [] }, freshness: {} }),
}));
const { VizView } = await import("./VizView.js");
const { setOpenInHost } = await import("../openIn.js");
const { setRefOfferHost } = await import("../components/refCommands.js");

// A viz presses through the page that draws it: a runner stands in for it.
const press: VizActionRunner = async (_id, action, _params, row) => {
  actionRuns.push({ action, row });
  return { result: null, command_run_id: 1, event_id: null, inverse: null };
};
const wrapper = ({ children }: { children: ReactNode }) => <VizActionRunnerContext.Provider value={press}>{children}</VizActionRunnerContext.Provider>;
const render = (ui: ReactElement) => rtlRender(ui, { wrapper });

afterEach(cleanup);

const link = (kind: ColumnLink["kind"], from: string | null = null): ColumnLink => ({ kind, from, line: null, base: null, head: null });

const base: VizConfig = {
  id: "x/work",
  extension: "x",
  slug: "work",
  title: "Work",
  description: "",
  query: "",
  viz: "list",
  params: [],
  columns: [],
  empty: null,
  chart: null,
  tree: null,
  tile: null,
  timeline: null,
  spans: null,
  hierarchy: null,
  walkthrough: null,
  graph: null,
  matrix: null,
  steps: null,
  hunks: null,
  form: null,
  custom: null,
  group: null,
  emphasis: null,
  depth: null,
  edge: null,
  parts: [],
  launcherCategory: null,
  hidden: false,
  actions: [],
  alert: null,
  needs: [],
  origin: { extension: "", source: null, running: "", deployment: null, bundled: false },
};
const columns = ["bucket", "bucket_ref", "id", "title", "status", "hue", "on", "d", "uri"];
const rows: SqlCell[][] = [
  ["In progress", "oxplow:oxplow/page?page=tasks", 1, "Epic", "in_progress", null, 0, 0, "oxplow:oxplow/task?id=tsk1&provider=oxtask"],
  ["In progress", "oxplow:oxplow/page?page=tasks", 2, "Child", "done", "warning", 1, 1, "oxplow:oxplow/task?id=tsk2&provider=oxtask"],
  ["Ready", null, 3, "Next", "todo", null, 0, 0, "oxplow:oxplow/task?id=tsk3&provider=oxtask"],
];
const runOf = (viz: Partial<VizConfig>): VizRun =>
  ({ config: { ...base, ...viz }, params: {}, result: { columns, rows, truncated: false } }) as unknown as VizRun;
const grouped: Partial<VizConfig> = {
  group: { by: "bucket", link: link("page", "bucket_ref") },
  emphasis: "on",
  depth: "d",
  columns: [{ key: "title", label: null, link: link("page", "uri"), unit: null, icon: "status", tone: "hue" }],
  actions: [{ id: "add", label: "+", command: "acme.issue.create", input: {}, row: false, group: "Ready" }],
};

test("a grouped list puts its rows under a heading per value, in order, and the heading has an arrow to its page", () => {
  const view = render(<VizView run={runOf(grouped)} compact onOpenPage={() => {}} />);
  const headings = view.getAllByTestId("viz-group-heading");
  expect(headings.map((h) => h.getAttribute("data-group"))).toEqual(["In progress", "Ready"]);
  // The heading text is plain; a group with a ref has the arrow after it.
  expect(headings[0]!.querySelector("[data-testid=open-page-link]")?.getAttribute("title")).toBe("Open In progress");
  expect(headings[0]!.querySelector("button[data-testid=open-page-link]")?.textContent).toBe("");
  expect(headings[0]!.textContent).toContain("In progress");
  // "Ready" has no ref: no arrow.
  expect(headings[1]!.querySelector("[data-testid=open-page-link]")).toBeNull();
  // The group column isn't a cell.
  expect(view.getByTestId("viz-row-0").textContent).not.toContain("In progress");
  expect(view.getByTestId("viz-row-2").textContent).toContain("Next");
});

test("a group's action is a button in its heading, even compact, and runs without a row", async () => {
  actionRuns.length = 0;
  const view = render(<VizView run={runOf(grouped)} compact onOpenPage={() => {}} />);
  expect(view.queryByTestId("viz-actions")).toBeNull();
  const button = view.getByTestId("viz-group-action-add");
  expect(button.closest("[data-group]")?.getAttribute("data-group")).toBe("Ready");
  fireEvent.click(button);
  await waitFor(() => expect(actionRuns).toEqual([{ action: "add", row: null }]));
});

// A group's heading says how many rows it holds and folds them away.
test("a group's heading shows its count and folds its rows", () => {
  const view = render(<VizView run={runOf(grouped)} onOpenPage={() => {}} />);
  const headings = view.getAllByTestId("viz-group-heading");
  expect(headings.map((h) => h.querySelector("[data-testid=viz-group-count]")?.textContent)).toEqual(["2", "1"]);
  const toggle = headings[0]!.querySelector("[aria-expanded]") as HTMLElement;
  expect(toggle.getAttribute("aria-expanded")).toBe("true");
  fireEvent.click(toggle);
  expect(view.queryByTestId("viz-row-0")).toBeNull();
  expect(view.queryByTestId("viz-row-1")).toBeNull();
  // The other group's rows stay, and a folded heading says so.
  expect(view.getByTestId("viz-row-2")).toBeTruthy();
  expect((view.getAllByTestId("viz-group-heading")[0]!.querySelector("[aria-expanded]") as HTMLElement).getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(view.getAllByTestId("viz-group-heading")[0]!.querySelector("[aria-expanded]") as HTMLElement);
  expect(view.getByTestId("viz-row-0")).toBeTruthy();
});

// A compact view (a rail panel, a strip, a tile) is folded as a whole by
// what holds it: its group headings say the group and count, and fold nothing.
test("a compact view's group headings fold nothing", () => {
  const view = render(<VizView run={runOf(grouped)} compact onOpenPage={() => {}} />);
  const headings = view.getAllByTestId("viz-group-heading");
  expect(headings.map((h) => h.querySelector("[data-testid=viz-group-count]")?.textContent)).toEqual(["2", "1"]);
  expect(headings.every((h) => h.querySelector("[aria-expanded]") === null)).toBe(true);
  expect(view.getByTestId("viz-row-0")).toBeTruthy();
});

// A compact list (a rail panel) is dense: each row one line, its other
// columns beside its headline, not under it.
test("a compact list draws each row as one dense line", () => {
  const view = render(<VizView run={runOf(grouped)} compact onOpenPage={() => {}} />);
  const row = view.getByTestId("viz-row-0");
  expect(row.getAttribute("data-dense")).toBe("true");
  const full = render(<VizView run={runOf(grouped)} onOpenPage={() => {}} />);
  expect(full.getAllByTestId("viz-row-0").at(-1)!.getAttribute("data-dense")).toBeNull();
});

// A dense row's cell of parts (an icon, its text, then badges) cuts its
// text with an ellipsis: the text never runs on over the badges beside it.
test("a dense row cuts a cell's text before the badges beside it", () => {
  const view = render(<VizView run={runOf(grouped)} compact onOpenPage={() => {}} />);
  const text = view.getByTestId("viz-row-0").querySelector<HTMLElement>(".ox-cell-text")!;
  expect(text.style.overflow).toBe("hidden");
  expect(text.style.textOverflow).toBe("ellipsis");
});

// A cell's format can draw a mark: a series as a small line with its
// latest value, a short value as a pill in the column's tone.
test("sparkline and badge formats draw a line and a pill", () => {
  const run = {
    config: {
      ...base,
      viz: "table",
      columns: [
        { key: "title", label: null, link: null, unit: null, icon: null, tone: null },
        { key: "trend", label: null, link: null, unit: null, icon: null, tone: null, format: "sparkline" },
        { key: "level", label: null, link: null, unit: null, icon: null, tone: "hue", format: "badge" },
      ],
    },
    params: {},
    result: { columns: ["title", "trend", "level", "hue"], rows: [["a", "[1,3,2,4]", "high", "danger"], ["b", "n/a", "low", null]], truncated: false },
  } as unknown as VizRun;
  const view = render(<VizView run={run} onOpenPage={() => {}} />);
  const first = view.getByTestId("viz-row-0");
  expect(first.querySelector("[data-testid=viz-sparkline] svg")).not.toBeNull();
  // The drawing alone: the last value is a column of its own, not raw text beside it.
  expect(first.querySelector("[data-testid=viz-sparkline]")!.textContent).toBe("");
  expect(first.querySelector("[data-testid=viz-badge]")!.textContent).toBe("high");
  // A cell that isn't a series stays plain text.
  const second = view.getByTestId("viz-row-1");
  expect(second.querySelector("[data-testid=viz-sparkline]")).toBeNull();
  expect(second.textContent).toContain("n/a");
  expect(second.querySelector("[data-testid=viz-badge]")!.textContent).toBe("low");
});

// A markdown cell draws its inline marks on one line: blocks unwrap, a
// link is a link; the agent still reads the text as written.
test("a markdown format draws its inline markdown on one line", () => {
  const run = {
    config: {
      ...base,
      viz: "table",
      columns: [{ key: "summary", label: null, link: null, unit: null, icon: null, tone: null, format: "markdown" }],
    },
    params: {},
    result: { columns: ["summary"], rows: [["- Fix **it** in `a.ts`, see [the spec](https://example.com/spec)."], [null]], truncated: false },
  } as unknown as VizRun;
  const view = render(<VizView run={run} onOpenPage={() => {}} />);
  const first = view.getByTestId("viz-row-0");
  const md = first.querySelector("[data-testid=viz-markdown]")!;
  expect(md.tagName).toBe("SPAN");
  expect(md.querySelector("strong")!.textContent).toBe("it");
  expect(md.querySelector("code")!.textContent).toBe("a.ts");
  expect(md.querySelector("a")!.textContent).toContain("the spec");
  // No block survives: no list, no paragraph.
  expect(md.querySelector("ul, li, p, div")).toBeNull();
  expect(view.getByTestId("viz-row-1").querySelector("[data-testid=viz-markdown]")).toBeNull();
});

// A line chart's targets column draws a target line on its series.
test("a line's targets column draws each series' target line", () => {
  const run = {
    config: { ...base, viz: "line", chart: { x: "at", y: "v", series: null, label: null, size: null, group: null, targets: "goal" } },
    params: {},
    result: { columns: ["at", "v", "goal"], rows: [[1, 1, 5], [2, 3, 5], [3, 2, 5]], truncated: false },
  } as unknown as VizRun;
  const view = render(<VizView run={run} onOpenPage={() => {}} />);
  expect(view.getByTestId("viz-line").querySelectorAll("[data-testid=trend-target]")).toHaveLength(1);
  cleanup();
  const none = render(<VizView run={{ ...run, config: { ...run.config, chart: { ...run.config.chart!, targets: null } } }} onOpenPage={() => {}} />);
  expect(none.getByTestId("viz-line").querySelector("[data-testid=trend-target]")).toBeNull();
});

test("a group action stays out of the whole-viz buttons", () => {
  const view = render(<VizView run={runOf(grouped)} partButtons onOpenPage={() => {}} />);
  expect(view.queryByTestId("viz-action-add")).toBeNull();
  expect(view.getAllByTestId("viz-group-action-add")).toHaveLength(1);
});

test("cells draw their icon and tone; rows their emphasis and depth", () => {
  const view = render(<VizView run={runOf(grouped)} compact onOpenPage={() => {}} />);
  const child = view.getByTestId("viz-row-1");
  expect(child.querySelector("[data-testid=viz-icon]")?.getAttribute("aria-label")).toBe("Done");
  expect(child.querySelector("[data-tone=warning]")).not.toBeNull();
  expect(child.getAttribute("data-emphasis")).toBe("true");
  expect(view.getByTestId("viz-row-0").getAttribute("data-emphasis")).toBeNull();
  expect(child.style.paddingLeft).not.toBe(view.getByTestId("viz-row-0").style.paddingLeft);
});

// `edge` names a column of tones: a row's coloured bar down its left side
// (Task List's urgent and high items), an invisible one where it has none,
// so every row lines up; no `edge`, no bar.
test("a list's or a table's `edge` draws each row's tone as a bar down its left side", () => {
  for (const viz of ["list", "table"] as const) {
    const view = render(<VizView run={runOf({ ...grouped, viz, group: null, edge: "hue" })} onOpenPage={() => {}} />);
    const edgeOf = (i: number) => {
      const row = view.getByTestId(`viz-row-${i}`);
      return (viz === "list" ? row : (row.querySelector("td") as HTMLElement)).style.borderLeft;
    };
    expect(edgeOf(1)).toContain("var(--status-waiting)");
    // No tone: an edge as wide, drawn in nothing, so rows line up unboxed.
    expect(edgeOf(0)).toContain("transparent");
    view.unmount();
  }
  const plain = render(<VizView run={runOf({ ...grouped, group: null })} onOpenPage={() => {}} />);
  expect(plain.getByTestId("viz-row-1").style.borderLeft).toBe("");
});

// A `depth` list draws a parent and its children as one panel (the kit's
// `ox-nest`, as the board's epics): the parent row its top line, its
// children inside, the panel's edge where they end. A compact list (a rail
// panel) and a table keep the indent.
test("a list nests a parent's children in its panel; compact and table rows only indent", () => {
  const view = render(<VizView run={runOf({ ...grouped, group: null })} onOpenPage={() => {}} />);
  const nest = view.getByTestId("viz-nest-0");
  expect(nest.className).toContain("ox-nest");
  expect(nest.contains(view.getByTestId("viz-row-0"))).toBe(true);
  expect(nest.contains(view.getByTestId("viz-row-1"))).toBe(true);
  expect(nest.contains(view.getByTestId("viz-row-2"))).toBe(false);
  // Its fold is a bare arrow, not a filled button.
  const fold = view.getByTestId("viz-row-fold-0");
  expect(fold.style.background).toBe("transparent");
  expect(fold.style.border).toContain("none");
  // In its panel, a child isn't indented as well.
  expect(view.getByTestId("viz-row-1").style.paddingLeft).toBe(view.getByTestId("viz-row-0").style.paddingLeft);
  view.unmount();
  for (const props of [{ compact: true }, {}] as const) {
    const other = render(<VizView run={runOf({ ...grouped, group: null, ...(Object.keys(props).length ? {} : { viz: "table" }) })} {...props} onOpenPage={() => {}} />);
    expect(other.queryByTestId("viz-nest-0")).toBeNull();
    other.unmount();
  }
});

// A compact row's head is one line: the fold arrow and the cell side by
// side, the cell shrinking so its own text is cut. As a nowrap block, the
// cell (an inline box as wide as the head) ran past the arrow and the
// browser cut the whole box, icon and title, to "…".
test("a compact row with a fold keeps its cell in a shrinking box beside the arrow", () => {
  const view = render(<VizView run={runOf({ ...grouped, group: null })} compact onOpenPage={() => {}} />);
  const fold = view.getByTestId("viz-row-fold-0");
  const head = fold.parentElement as HTMLElement;
  expect(head.style.display).toBe("flex");
  expect(fold.style.flexShrink).toBe("0");
  const cell = fold.nextElementSibling as HTMLElement;
  expect(cell.style.minWidth).toBe("0");
  expect(cell.style.flex).toContain("1");
  expect(cell.style.overflow).toBe("hidden");
  expect(cell.textContent).toContain(view.getByTestId("viz-row-0").textContent?.trim().slice(0, 4) ?? "");
});

test("a grouped table puts heading rows between its rows", () => {
  const view = render(<VizView run={runOf({ ...grouped, viz: "table" })} onOpenPage={() => {}} />);
  const table = view.getByTestId("viz-table");
  expect([...table.querySelectorAll("[data-testid=viz-group-heading]")].map((h) => h.getAttribute("data-group"))).toEqual([
    "In progress",
    "Ready",
  ]);
  expect([...table.querySelectorAll("th")].map((th) => th.textContent)).toContain("Title");
  expect([...table.querySelectorAll("thead th")].map((th) => th.textContent)).not.toContain("bucket");
});

// A row drags only where a drag action runs (`VizView.drag.test.tsx`): a
// link makes nothing draggable, since the agent's context is fed by the
// row's "Add to Context", never a drop.
test("a row that links somewhere isn't draggable, and offers Add to Context in its menu", async () => {
  const view = render(<VizView run={runOf(grouped)} compact onOpenPage={() => {}} />);
  const row = view.getByTestId("viz-row-2");
  expect(row.getAttribute("draggable")).toBeNull();
  fireEvent.contextMenu(row);
  const add = await waitFor(() => view.getByTestId("menu-item-add-row-to-context"));
  expect(add.textContent).toBe("Add to Context");
  // Every Add to Context entry wears the basket's @.
  expect(add.querySelector("[data-testid=menu-item-icon]")).not.toBeNull();
});

test("a row that names a file offers Open In ▸ for it", async () => {
  const opened: string[] = [];
  setOpenInHost({ worktree: "/w", openTerminalAt: (d) => opened.push(d) });
  try {
    const run = {
      config: { ...base, viz: "list", columns: [{ key: "path", label: null, link: link("file"), unit: null, icon: null, tone: null }] },
      params: {},
      result: { columns: ["path"], rows: [["src/lib/a.ts"]], truncated: false },
    } as unknown as VizRun;
    const view = render(<VizView run={run} compact onOpenPage={() => {}} />);
    fireEvent.contextMenu(view.getByTestId("viz-row-0"));
    fireEvent.click(await waitFor(() => view.getByTestId("menu-item-open-in")));
    fireEvent.click(view.getByTestId("menu-item-open-in.terminal"));
    expect(opened).toEqual(["/w/src/lib"]);
  } finally {
    setOpenInHost(null);
  }
});

// Open In ▸ Files is on a file row's menu on every page but the Files tree's
// own (the Directory page, which the Files page embeds).
test("a file row's Open In ▸ offers Files, except on the Files tree itself", async () => {
  const opened: string[] = [];
  setOpenInHost({ worktree: "/w", openInApp: () => {}, openTerminalAt: () => {}, openRef: (r) => opened.push(r) });
  try {
    const runOn = (id: string) =>
      ({
        config: { ...base, id, viz: "list", columns: [{ key: "path", label: null, link: link("file"), unit: null, icon: null, tone: null }] },
        params: {},
        result: { columns: ["path"], rows: [["src/lib/a.ts"]], truncated: false },
      }) as unknown as VizRun;
    const view = render(<VizView run={runOn("x/work#list")} compact onOpenPage={() => {}} />);
    fireEvent.contextMenu(view.getByTestId("viz-row-0"));
    fireEvent.click(await waitFor(() => view.getByTestId("menu-item-open-in")));
    fireEvent.click(await waitFor(() => view.getByTestId("menu-item-open-in-files")));
    expect(opened).toEqual(["oxplow:oxplow/page?page=files&reveal=src/lib/a.ts"]);
    cleanup();
    const files = render(<VizView run={runOn("oxplow/directory#tree")} compact onOpenPage={() => {}} />);
    fireEvent.contextMenu(files.getByTestId("viz-row-0"));
    fireEvent.click(await waitFor(() => files.getByTestId("menu-item-open-in")));
    await waitFor(() => files.getByTestId("menu-item-open-in.terminal"));
    expect(files.queryByTestId("menu-item-open-in-files")).toBeNull();
  } finally {
    setOpenInHost(null);
  }
});

test("a file row's Open In ▸ has an extension's Open In command for the file", async () => {
  const ran: string[] = [];
  setOpenInHost({ worktree: "/w", openTerminalAt: () => {} });
  setRefOfferHost({
    ctx: { streamId: "str1", threadId: "thr1" },
    deps: {
      openPage: () => {},
      openForm: () => {},
      run: async (_l, id, input) => {
        ran.push(`${id} ${JSON.stringify(input)}`);
        return null;
      },
      runInBackground: () => {},
      openAfter: async () => null,
    },
  });
  try {
    const run = {
      config: { ...base, viz: "list", columns: [{ key: "path", label: null, link: link("file"), unit: null, icon: null, tone: null }] },
      params: {},
      result: { columns: ["path"], rows: [["work/a.ipynb"]], truncated: false },
    } as unknown as VizRun;
    const view = render(<VizView run={run} compact onOpenPage={() => {}} />);
    // The listing loads, then the row's menu asks the daemon.
    await waitFor(async () => {
      fireEvent.contextMenu(view.getByTestId("viz-row-0"));
      fireEvent.click(await waitFor(() => view.getByTestId("menu-item-open-in")));
      expect(view.getByTestId("menu-item-ref-command-acme.notebook.open")).toBeTruthy();
    });
    fireEvent.click(view.getByTestId("menu-item-ref-command-acme.notebook.open"));
    expect(ran).toEqual(['acme.notebook.open {"uri":"oxplow:oxplow/file?path=work/a.ipynb"}']);
  } finally {
    setOpenInHost(null);
    setRefOfferHost(null);
  }
});

test("a tree's labels follow their column's link", () => {
  // `d` names the parent: Child (d = 1) nests under Epic (id 1).
  const run = runOf({
    viz: "tree",
    tree: { id: "id", parent: "d", label: "title" },
    emphasis: "on",
    columns: [{ key: "title", label: null, link: link("page", "uri"), unit: null, icon: "status", tone: null }],
  });
  const view = render(<VizView run={run} onOpenPage={() => {}} />);
  const nodes = view.getAllByTestId("viz-tree-row");
  // Its first button is the branch toggle; the label is the link.
  expect(nodes[0]!.querySelector("button:not([aria-expanded])")?.textContent).toContain("Epic");
  expect(nodes[0]!.querySelector("[data-testid=viz-icon]")).not.toBeNull();
  expect(nodes[0]!.getAttribute("draggable")).toBeNull();
  expect(nodes.some((n) => n.getAttribute("data-emphasis") === "true")).toBe(true);
});

// A tree's row picks like a table's: a click sets the param its column
// selects, the picked row is marked, and a link in it still opens.
test("a tree's row click sets the param its column selects and marks the picked row", () => {
  const picked: [string, SqlCell][] = [];
  const run = {
    ...runOf({
      viz: "tree",
      tree: { id: "id", parent: "d", label: "title" },
      params: [{ name: "pick", label: null, default: null, options: [], type: "text", role: "selection", presets: [] }],
      columns: [{ key: "title", label: null, link: null, unit: null, icon: null, tone: null, select: "pick" }] as never,
    }),
    params: { pick: "Child" },
  } as VizRun;
  const view = render(<VizView run={run} onOpenPage={() => {}} onSetParam={(n, v) => picked.push([n, v])} />);
  const nodes = view.getAllByTestId("viz-tree-row");
  fireEvent.click(nodes[0]!);
  expect(picked).toEqual([["pick", "Epic"]]);
  expect(nodes[1]!.getAttribute("aria-selected")).toBe("true");
  expect(nodes[1]!.className).toContain("ox-selected");
  expect(nodes[0]!.getAttribute("aria-selected")).toBe("false");
  expect(nodes[0]!.className).toContain("ox-clickable");
  fireEvent.click(view.getAllByRole("button", { name: "Collapse" })[0]!);
  expect(picked).toHaveLength(1);
});

// A cell or heading that links to a ref opens it where its kind's page
// says (`openRef`), whatever the kind: a task, a note, an extension's.
test("a link to a ref of any kind opens through the page's openRef", () => {
  const opened: Array<[string, boolean | undefined]> = [];
  const nav = {
    navigate: () => {},
    openRef: (ref: string, how?: { newTab?: boolean }) => opened.push([ref, how?.newTab]),
  } as unknown as PageNavigation;
  const view = render(
    <PageNavigationContext.Provider value={nav}>
      <VizView run={runOf(grouped)} compact />
    </PageNavigationContext.Provider>,
  );
  fireEvent.click(view.getByTestId("viz-row-2").querySelector("button")!);
  fireEvent.click(view.getAllByTestId("open-page-link")[0]!, { metaKey: true });
  expect(opened).toEqual([
    ["oxplow:oxplow/task?id=tsk3&provider=oxtask", false],
    ["oxplow:oxplow/page?page=tasks", true],
  ]);
});

const menuIds = () =>
  Array.from(document.querySelectorAll("[data-testid^='menu-item-']"))
    .map((e) => e.getAttribute("data-testid")!)
    .filter((id) => !id.endsWith("-icon"));

// A right-click on the link to what the row is about is one menu: the
// link's Open, Open in new tab and Copy link, then the row's whole menu
// (its actions too: a file's Rename on the Files page). The link opens
// nothing until a menu item says so.
test("a right-click on the link to what the row names opens the link's items and the row's menu", async () => {
  const opened: unknown[] = [];
  const nav = {
    navigate: () => {},
    openRef: (ref: string, how?: { newTab?: boolean }) => opened.push([ref, how?.newTab]),
  } as unknown as PageNavigation;
  const withAction = { ...grouped, actions: [{ id: "finish", label: "Finish", command: "acme.issue.transition", input: {}, row: true }] };
  const view = render(
    <PageNavigationContext.Provider value={nav}>
      <VizView run={runOf(withAction as Partial<VizConfig>)} compact />
    </PageNavigationContext.Provider>,
  );
  fireEvent.contextMenu(view.getByTestId("viz-row-2").querySelector("button")!);
  await waitFor(() => view.getByTestId("menu-item-viz-action-finish"));
  expect(menuIds().slice(0, 5)).toEqual([
    "menu-item-open",
    "menu-item-open-new",
    "menu-item-copy-link",
    "menu-item-add-row-to-context",
    "menu-item-viz-action-finish",
  ]);
  expect(opened).toEqual([]);
  fireEvent.click(view.getByTestId("menu-item-open-new"));
  expect(opened).toEqual([["oxplow:oxplow/task?id=tsk3&provider=oxtask", true]]);
});

// A row linking two different things is about neither: each link's
// right-click is that link's own menu, with none of the row's.
test("in a row linking two things, a right-click on a link is that link's menu alone", async () => {
  const two = {
    ...grouped,
    viz: "table",
    group: null,
    depth: null,
    columns: [
      { key: "title", label: null, link: link("page", "uri"), unit: null, icon: null, tone: null },
      { key: "bucket", label: null, link: link("page", "bucket_ref"), unit: null, icon: null, tone: null },
    ],
    actions: [{ id: "finish", label: "Finish", command: "acme.issue.transition", input: {}, row: true }],
  };
  const view = render(<VizView run={runOf(two as Partial<VizConfig>)} compact onOpenPage={() => {}} />);
  const epic = Array.from(view.getByTestId("viz-row-0").querySelectorAll("button")).find((b) => b.textContent === "Epic")!;
  fireEvent.contextMenu(epic);
  await waitFor(() => view.getByTestId("menu-item-open"));
  expect(view.queryByTestId("menu-item-add-row-to-context")).toBeNull();
  expect(view.queryByTestId("menu-item-viz-action-finish")).toBeNull();
});

test("a highlighted column marks its param's value in the cell, as elements", () => {
  const run = {
    ...runOf({ columns: [{ key: "title", label: null, link: null, unit: null, highlight: "filter" }], params: [{ name: "filter", label: null, default: null, options: [] }] }),
    params: { filter: "ild" },
  } as unknown as VizRun;
  const view = render(<VizView run={run} compact onOpenPage={() => {}} />);
  const marks = view.getByTestId("viz-row-1").querySelectorAll("mark.ox-mark");
  expect(Array.from(marks).map((m) => m.textContent)).toEqual(["ild"]);
  expect(view.getByTestId("viz-row-1").textContent).toContain("Child");
  // No value: plain text.
  cleanup();
  const plain = render(<VizView run={{ ...run, params: { filter: "" } } as unknown as VizRun} compact onOpenPage={() => {}} />);
  expect(plain.container.querySelector("mark")).toBeNull();
});

/** A column's `select` makes a row a pick: clicking it (or Enter) sets
 *  that param to the row's value; a link inside it still only navigates,
 *  and the row holding the current value is drawn selected. */
test("a row click sets the param its column selects; a link in it doesn't", () => {
  const picked: [string, SqlCell][] = [];
  const run = {
    ...runOf({
      viz: "table",
      params: [{ name: "pick", label: null, default: null, options: [], type: "text", role: "selection", presets: [] }],
      columns: [
        { key: "title", label: null, link: null, unit: null, icon: null, tone: null, select: "pick" },
        { key: "uri", label: null, link: link("page", "uri"), unit: null, icon: null, tone: null },
      ] as never,
    }),
    params: { pick: "Child" },
  } as VizRun;
  const view = render(<VizView run={run} onOpenPage={() => {}} onSetParam={(n, v) => picked.push([n, v])} />);
  fireEvent.click(view.getByTestId("viz-row-0"));
  fireEvent.keyDown(view.getByTestId("viz-row-2"), { key: "Enter" });
  const linkCell = view.getByTestId("viz-row-0").querySelectorAll("td")[1]!.firstElementChild as HTMLElement;
  fireEvent.click(linkCell);
  expect(picked).toEqual([
    ["pick", "Epic"],
    ["pick", "Next"],
  ]);
  expect(view.getByTestId("viz-row-1").getAttribute("aria-selected")).toBe("true");
  expect(view.getByTestId("viz-row-0").getAttribute("aria-selected")).toBe("false");
  cleanup();
  // With nowhere to set it, a row is no pick.
  const plain = render(<VizView run={run} onOpenPage={() => {}} />);
  expect(plain.getByTestId("viz-row-0").getAttribute("aria-selected")).toBeNull();
});

// The rail shows what was picked: the row as its columns label it.
test("a pick passes the row it came from, labelled as its columns are", () => {
  const rowsPicked: unknown[] = [];
  const run = {
    ...runOf({
      viz: "table",
      params: [{ name: "pick", label: null, default: null, options: [], type: "text", role: "selection", presets: [] }],
      columns: [
        { key: "title", label: null, link: null, unit: null, icon: null, tone: null, select: "pick" },
        { key: "status", label: "State", link: null, unit: null, icon: null, tone: null },
      ] as never,
    }),
  } as VizRun;
  const view = render(<VizView run={run} onOpenPage={() => {}} onSetParam={(_n, _v, row) => rowsPicked.push(row)} />);
  fireEvent.click(view.getByTestId("viz-row-1"));
  expect(rowsPicked).toEqual([
    {
      value: "Child",
      facts: [
        { label: "Title", text: "Child" },
        { label: "State", text: "done" },
      ],
    },
  ]);
});

// A column with no label reads as words, not as its key.
test("a column with no label is headed by its key in words", () => {
  const view = render(<VizView run={runOf({ ...grouped, viz: "table" })} onOpenPage={() => {}} />);
  expect([...view.getByTestId("viz-table").querySelectorAll("thead th")].map((th) => th.textContent)).toContain("Title");
});

// A table's links are one collection: the page a row opens has Up and Down
// through the rows' pages (`Origin`).
test("a link opens with its column's pages as the origin", () => {
  const opened: Array<[string, unknown]> = [];
  const nav = {
    navigate: () => {},
    openRef: (ref: string, how?: { origin?: unknown }) => opened.push([ref, how?.origin]),
  } as unknown as PageNavigation;
  const view = render(
    <PageNavigationContext.Provider value={nav}>
      <VizView
        run={runOf({ viz: "table", columns: [{ key: "title", label: null, link: link("page", "uri"), unit: null }] })}
      />
    </PageNavigationContext.Provider>,
  );
  fireEvent.click(view.getByText("Child"));
  const [ref, origin] = opened[0]!;
  expect(ref).toBe("oxplow:oxplow/task?id=tsk2&provider=oxtask");
  // The collection is the viz's link column, run again for its list.
  expect(origin).toMatchObject({ items: [], live: { node: "x/work", column: "title" } });
});

// A viz table is keyboard-driven as every list is (`useListNav`): ↑/↓ move
// the cursor, Enter opens the row's link, or runs its first row action when
// it has none.
test("↑/↓ and Enter open the row under the cursor", () => {
  const opened: Array<[string, unknown]> = [];
  const nav = {
    navigate: () => {},
    openRef: (ref: string, how?: { origin?: unknown }) => opened.push([ref, how?.origin ? "origin" : "none"]),
  } as unknown as PageNavigation;
  const view = render(
    <PageNavigationContext.Provider value={nav}>
      <VizView
        run={runOf({ viz: "table", columns: [{ key: "title", label: null, link: link("page", "uri"), unit: null }] })}
      />
    </PageNavigationContext.Provider>,
  );
  const table = view.getByTestId("viz-table");
  fireEvent.keyDown(table, { key: "ArrowDown" });
  fireEvent.keyDown(table, { key: "ArrowDown" });
  fireEvent.keyDown(table, { key: "ArrowUp" });
  fireEvent.keyDown(table, { key: "Enter" });
  expect(opened).toEqual([["oxplow:oxplow/task?id=tsk2&provider=oxtask", "origin"]]);
  expect(view.getByTestId("viz-row-1").getAttribute("data-cursor")).toBe("true");
});

test("Enter runs the first row action of a row with no link", async () => {
  actionRuns.length = 0;
  const view = render(
    <VizView
      run={runOf({
        viz: "table",
        columns: [{ key: "title", label: null, link: null, unit: null }],
        actions: [{ id: "open", label: "Open", command: "acme.issue.update", input: {}, row: true }],
      })}
      onOpenPage={() => {}}
    />,
  );
  const table = view.getByTestId("viz-table");
  fireEvent.keyDown(table, { key: "ArrowDown" });
  fireEvent.keyDown(table, { key: "Enter" });
  await waitFor(() => expect(actionRuns.map((r) => r.action)).toEqual(["open"]));
});

// A row action marked `primary` is what a click on the row runs (and Enter,
// before a link): the pointer's way to take a row.
test("a click on a row runs the primary action, but not from a link in it", async () => {
  actionRuns.length = 0;
  const view = render(
    <VizView
      run={runOf({
        viz: "table",
        columns: [{ key: "title", label: null, link: null, unit: null }],
        actions: [
          { id: "other", label: "Other", command: "acme.issue.update", input: {}, row: true },
          { id: "take", label: "Take", command: "acme.issue.update", input: {}, row: true, primary: true },
        ],
      })}
      onOpenPage={() => {}}
    />,
  );
  fireEvent.click(view.getByTestId("viz-row-1"));
  await waitFor(() => expect(actionRuns.map((r) => r.action)).toEqual(["take"]));
  actionRuns.length = 0;
  const table = view.getByTestId("viz-table");
  fireEvent.keyDown(table, { key: "Enter" });
  await waitFor(() => expect(actionRuns.map((r) => r.action)).toEqual(["take"]));
});

// A `fold` list starts closed under its row count.
test("a folded list shows its count in a closed disclosure", () => {
  const view = render(<VizView run={runOf({ fold: true, columns: [{ key: "title", label: null, link: null, unit: null, icon: null, tone: null }] })} />);
  const fold = view.getByTestId("viz-fold") as HTMLDetailsElement;
  expect(fold.open).toBe(false);
  expect(fold.querySelector("summary")?.textContent).toContain("3 rows");
});

// A cell with no value is left out of a list row, not drawn as a dash.
test("a list row leaves out its empty cells", () => {
  const run = {
    config: { ...base, columns: [{ key: "title" }, { key: "a" }, { key: "b" }] },
    params: {},
    result: { columns: ["title", "a", "b"], rows: [["One", null, null], ["Two", "x", null]], truncated: false },
  } as unknown as VizRun;
  const view = render(<VizView run={run} />);
  expect(view.getByTestId("viz-row-0").textContent).not.toContain("—");
  expect(view.getByTestId("viz-row-1").textContent).toContain("x");
  expect(view.getByTestId("viz-row-1").textContent).not.toContain("—");
});

// A list can cap its groups: `group.compact` in a rail panel,
// `group.grown` in a panel grown to the whole rail, by group value. A
// capped group ends in "+N more", which asks for the next size up (the
// view's `onMore`: the panel grows, a grown one opens its page). A group
// not named shows every row, and the panel's own row cap doesn't cut the
// list, so no group is cut off whole. A page shows every row.
const many: SqlCell[][] = [
  ["In progress", null, 1, "Active", "in_progress", null, 1, 0, "u1"],
  ["In progress", null, 2, "Also active", "in_progress", null, 0, 0, "u2"],
  ["In progress", null, 3, "And this", "in_progress", null, 0, 0, "u3"],
  ...[4, 5, 6, 7, 8, 9].map((n): SqlCell[] => ["Ready", null, n, `Next ${n}`, "todo", null, 0, 0, `u${n}`]),
  ...[10, 11, 12, 13].map((n): SqlCell[] => ["Finished", null, n, `Done ${n}`, "done", null, 0, 0, `u${n}`]),
];
const runOfMany = (viz: Partial<VizConfig>): VizRun =>
  ({ config: { ...base, ...viz }, params: {}, result: { columns, rows: many, truncated: false } }) as unknown as VizRun;
const capped: Partial<VizConfig> = {
  group: { by: "bucket", link: null, values: [], labels: {}, compact: { Ready: 2, Finished: 2 }, grown: { Ready: 3, Finished: 3 } },
  columns: [{ key: "title", label: null, link: null, unit: null, icon: null, tone: null }],
};
const shownOf = (view: ReturnType<typeof render>) => view.getAllByTestId(/^viz-row-\d+$/).map((r) => r.textContent ?? "");
const groupMore = (view: ReturnType<typeof render>, group: string) => view.queryByTestId(`viz-group-more-${group}`);

test("in a panel, a list caps each group `group.compact` names, and a group's +N more grows the panel", () => {
  let more = 0;
  const view = render(<VizView run={runOfMany(capped)} compact maxRows={8} onMore={() => more++} onOpenPage={() => {}} />);
  // In progress isn't named: all three. Ready and Finished: two each.
  expect(shownOf(view)).toEqual(["Active", "Also active", "And this", "Next 4", "Next 5", "Done 10", "Done 11"]);
  // The heading counts the group, not what shows.
  expect(view.getAllByTestId("viz-group-count").map((c) => c.textContent)).toEqual(["3", "6", "4"]);
  // No cut of the whole list.
  expect(view.queryByTestId("viz-more")).toBeNull();
  expect(groupMore(view, "In progress")).toBeNull();
  expect(groupMore(view, "Ready")!.textContent).toBe("+4 more");
  expect(groupMore(view, "Finished")!.textContent).toBe("+2 more");
  fireEvent.click(groupMore(view, "Finished")!.querySelector("button")!);
  expect(more).toBe(1);
});

test("grown, a list caps each group `group.grown` names, and +N more asks for the page", () => {
  let more = 0;
  const view = render(<VizView run={runOfMany(capped)} compact onMore={() => more++} onOpenPage={() => {}} />);
  expect(shownOf(view)).toEqual(["Active", "Also active", "And this", "Next 4", "Next 5", "Next 6", "Done 10", "Done 11", "Done 12"]);
  expect(groupMore(view, "Ready")!.textContent).toBe("+3 more");
  expect(groupMore(view, "Finished")!.textContent).toBe("+1 more");
  fireEvent.click(groupMore(view, "Ready")!.querySelector("button")!);
  expect(more).toBe(1);
});

test("a page shows every row of every group", () => {
  const view = render(<VizView run={runOfMany(capped)} onOpenPage={() => {}} />);
  expect(view.getAllByTestId(/^viz-row-\d+$/)).toHaveLength(13);
  expect(groupMore(view, "Ready")).toBeNull();
});

// `mock.module` outlives this file: put the real modules back for the files that run after it.
afterAll(() => {
  mock.module("../api.js", () => realApi);
});

// Focus is where the keys go: a row reached by Tab or a click is the cursor's,
// and the arrows take the focus along.
test("Space, a row action's key and Enter act on the focused row, and the arrows move it", async () => {
  const actions = [
    { id: "openit", label: "Open", command: "acme.open", input: {}, row: true, primary: true },
    { id: "del", label: "Delete", command: "acme.del", input: {}, row: true, key: "Delete" },
    { id: "done", label: "Done", command: "acme.done", input: {}, row: true, bulk: true },
  ] as never;
  for (const viz of ["list", "table"] as const) {
    actionRuns.length = 0;
    const view = render(<VizView run={runOf({ viz, columns: [{ key: "title", label: null, link: null, unit: null }] as never, actions })} onOpenPage={() => {}} />);
    const row = (i: number) => view.getByTestId(`viz-row-${i}`);
    const did = () => actionRuns.map((r) => `${r.action} ${(r.row as { title: string }).title}`);
    act(() => row(2).focus());
    fireEvent.keyDown(row(2), { key: "Delete" });
    await waitFor(() => expect(did()).toEqual(["del Next"]));
    fireEvent.keyDown(row(2), { key: " " });
    expect([...view.container.querySelectorAll("[data-marked]")].map((r) => r.getAttribute("data-testid"))).toEqual(["viz-row-2"]);
    fireEvent.keyDown(row(2), { key: "ArrowUp" });
    expect(document.activeElement).toBe(row(1));
    fireEvent.keyDown(row(1), { key: "Enter" });
    await waitFor(() => expect(did()).toEqual(["del Next", "openit Child"]));
    cleanup();
  }
});

// Rows come and go around a focused one, which stays the one its keys act on.
test("a tree's key acts on the focused row when rows came above it", async () => {
  actionRuns.length = 0;
  const actions = [{ id: "del", label: "Delete", command: "acme.del", input: {}, row: true, key: "Delete" }] as never;
  const files = (paths: string[]) =>
    ({ config: { ...base, viz: "tree", tree: { id: "path", parent: "up", label: "path" }, actions }, params: {}, result: { columns: ["path", "up"], rows: paths.map((p) => [p, null]), truncated: false } }) as unknown as VizRun;
  const view = render(<VizView run={files(["b.rs", "c.rs"])} onOpenPage={() => {}} />);
  const row = () => view.getByText("c.rs").closest<HTMLElement>("[data-testid='viz-tree-row']")!;
  act(() => row().focus());
  view.rerender(<VizView run={files(["a.rs", "b.rs", "c.rs"])} onOpenPage={() => {}} />);
  expect(document.activeElement).toBe(row());
  fireEvent.keyDown(row(), { key: "Delete" });
  await waitFor(() => expect(actionRuns.map((r) => (r.row as { path: string }).path)).toEqual(["c.rs"]));
});

// What an expanded row shows has rows and keys of its own.
test("the arrows pass an expanded row's own rows, and a key in them isn't the outer row's", async () => {
  const actions = [{ id: "del", label: "Delete", command: "acme.del", input: {}, row: true, key: "Delete" }] as never;
  const inner = { ...runOf({ viz: "list", columns: [{ key: "title", label: null, link: null, unit: null }] as never }) };
  const pages = { Expansion: () => <div data-testid="inner"><VizView run={inner} onOpenPage={() => {}} /></div> } as never;
  for (const viz of ["list", "table"] as const) {
    actionRuns.length = 0;
    const run = runOf({ viz, columns: [{ key: "title", label: null, link: null, unit: null, expand: "x/y" }] as never, actions });
    const view = render(<VizPagesContext.Provider value={pages}><VizView run={run} onOpenPage={() => {}} /></VizPagesContext.Provider>);
    const outer = (i: number) => view.getAllByTestId(`viz-row-${i}`).find((r) => !r.closest("[data-testid=inner]"))!;
    fireEvent.click(outer(0).querySelector("[aria-expanded]")!);
    const nested = view.getByTestId("inner").querySelector<HTMLElement>("[data-testid=viz-row-0]")!;
    act(() => outer(0).focus());
    fireEvent.keyDown(outer(0), { key: "ArrowDown" });
    expect(document.activeElement === outer(1)).toBe(true);
    act(() => nested.focus());
    fireEvent.keyDown(nested, { key: "Delete" });
    await new Promise((r) => setTimeout(r, 10));
    expect(actionRuns).toEqual([]);
    cleanup();
  }
});

// A list that scrolls under a still pointer isn't pointed at.
test("a row takes the cursor when the pointer moves, not when it comes under it", () => {
  const view = render(<VizView run={runOf({ viz: "list" })} onOpenPage={() => {}} />);
  const row = (i: number) => view.getByTestId(`viz-row-${i}`);
  const at = { screenX: 40, screenY: 50, bubbles: true };
  const cursor = () => view.container.querySelector("[data-cursor]")?.getAttribute("data-testid");
  fireEvent.mouseMove(row(1), at);
  expect(cursor()).toBe("viz-row-1");
  fireEvent.mouseEnter(row(2), at);
  fireEvent.mouseMove(row(2), at);
  expect(cursor()).toBe("viz-row-1");
  fireEvent.mouseMove(row(2), { ...at, screenY: 51 });
  expect(cursor()).toBe("viz-row-2");
});

test("a row action's key works in a tree, on the focused row and never from a made folder", async () => {
  actionRuns.length = 0;
  const actions = [{ id: "del", label: "Delete", command: "acme.del", input: {}, row: true, key: "Delete" }] as never;
  const files = { config: { ...base, viz: "tree", tree: { path: "path" }, actions }, params: {}, result: { columns: ["path"], rows: [["a.rs"], ["src/b.rs"]], truncated: false } } as unknown as VizRun;
  const view = render(<VizView run={files} onOpenPage={() => {}} />);
  const rows = view.getAllByTestId("viz-tree-row");
  expect(rows).toHaveLength(3);
  const bRow = view.getByText("b.rs").closest<HTMLElement>("[data-testid='viz-tree-row']")!;
  act(() => bRow.focus());
  fireEvent.keyDown(bRow, { key: "Delete" });
  await waitFor(() => expect(actionRuns.map((r) => (r.row as { path: string }).path)).toEqual(["src/b.rs"]));
  fireEvent.keyDown(view.getByLabelText("Collapse"), { key: "Delete" });
  await new Promise((r) => setTimeout(r, 10));
  expect(actionRuns).toHaveLength(1);
});
