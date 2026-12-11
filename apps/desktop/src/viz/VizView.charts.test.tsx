import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render } from "@testing-library/react";
import { PageNavigationContext, type PageNavigation } from "../tabs/PageNavigationContext.js";
import type { VizConfig, VizRun } from "../tauri-bridge/generated/bindings.js";

const { VizView } = await import("./VizView.js");

afterEach(cleanup);

const base: VizConfig = {
  id: "x/l",
  extension: "x",
  slug: "l",
  title: "L",
  description: "",
  query: "",
  viz: "table",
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
  parts: [],
  launcherCategory: null,
  hidden: false,
  actions: [],
  alert: null,
  origin: { extension: "", source: null, running: "", deployment: null, bundled: false },
};
const chart = { x: null, y: null, series: null };
const run = (viz: Partial<VizConfig>, columns: string[], rows: (string | number)[][]): VizRun => ({
  config: { ...base, ...viz },
  params: {},
  result: { columns, rows, truncated: false },
});
test("bar viz nodes draw one bar per row", () => {
  const { container } = render(
    <VizView
      run={run({ viz: "bar", chart: { ...chart, x: "day", y: "n" } }, ["day", "n"], [["mon", 3], ["tue", 5]])}
      onOpenPage={() => {}}
    />,
  );
  expect(container.querySelector('[data-testid="viz-bar"]')).not.toBeNull();
  expect(container.querySelector('[title="mon: 3"]')).not.toBeNull();
  expect(container.querySelector('[title="tue: 5"]')).not.toBeNull();
});

test("line viz nodes draw one chart per series", () => {
  const rows = [
    [1_000, 1, "a"],
    [2_000, 2, "a"],
    [1_000, 3, "b"],
    [2_000, 4, "b"],
  ];
  const { container } = render(
    <VizView
      run={run({ viz: "line", chart: { ...chart, x: "t", y: "v", series: "s" } }, ["t", "v", "s"], rows)}
      onOpenPage={() => {}}
    />,
  );
  expect(container.querySelectorAll('[data-testid="viz-line-series"]').length).toBe(2);
  expect(container.textContent).toContain("a");
});

test("treemap viz nodes draw a tile per positive item and link through the viz's column link", () => {
  const opened: string[] = [];
  const { container } = render(
    <VizView
      run={run(
        {
          viz: "treemap",
          hierarchy: { path: "path", size: "churn", color: "area" },
          columns: [{ key: "path", label: null, link: { kind: "file", from: null, line: null } }],
        },
        ["path", "churn", "area"],
        [
          ["a.rs", 5, "core"],
          ["b.rs", 2, "ui"],
          ["c.rs", 0, "ui"],
        ],
      )}
      onOpenPage={(ref) => opened.push(ref.id)}
    />,
  );
  const tiles = container.querySelectorAll('[data-testid="viz-treemap-tile"]');
  expect(tiles.length).toBe(2);
  // Theme tokens, never inline hex.
  for (const tile of tiles) {
    for (const el of tile.querySelectorAll("rect, text")) {
      for (const attr of ["fill", "stroke"]) {
        const v = el.getAttribute(attr);
        if (v !== null) expect(v).toMatch(/^var\(--[a-z0-9-]+\)$/);
      }
    }
  }
  (tiles[0] as SVGElement).dispatchEvent(new MouseEvent("click", { bubbles: true }));
  expect(opened).toEqual(["oxplow:oxplow/file?path=a.rs"]);
});

test("a tree row shows its `value` and `count` beside its label: one line, the whole value on hover", () => {
  const { getAllByTestId } = render(
    <VizView
      run={run(
        { viz: "tree", tree: { id: "i", parent: "p", label: "n", value: "v", count: "c" } },
        ["i", "p", "n", "v", "c"],
        [
          ["a", "", "params", null, 2],
          ["b", "a", "title", "Hello", null],
          ["d", "a", "sql", "SELECT 1\nFROM t", null],
        ],
      )}
      onOpenPage={() => {}}
    />,
  );
  const rows = getAllByTestId("viz-tree-row");
  expect(rows.map((r) => r.textContent)).toEqual(["params(2)", "title: Hello", "sql: SELECT 1 …"]);
  const values = getAllByTestId("viz-tree-value");
  expect(values[1]!.getAttribute("title")).toBe("SELECT 1\nFROM t");
  cleanup();
});

test("a table with `hide_header` draws its rows and no header row", () => {
  const shown = render(<VizView run={run({ viz: "table" }, ["id"], [[1]])} onOpenPage={() => {}} />);
  // Its one column (its rows' menu is only Add to Context: no ☰ column).
  expect(shown.queryAllByRole("columnheader")).toHaveLength(1);
  cleanup();
  const hidden = render(<VizView run={run({ viz: "table", hideHeader: true }, ["id"], [[1]])} onOpenPage={() => {}} />);
  expect(hidden.queryAllByRole("columnheader")).toHaveLength(0);
  expect(hidden.getByTestId("viz-table").textContent).toContain("1");
  cleanup();
});

test("declared whole-viz actions are buttons, row actions aren't", () => {
  const finish = { id: "finish", label: "Finish", command: "acme.issue.transition", input: {}, row: false };
  const perRow = { id: "row", label: "Per Row", command: "acme.issue.transition", input: {}, row: true };
  const { getByTestId, queryByTestId } = render(
    <VizView
      run={run({ viz: "table", actions: [finish, perRow] }, ["id"], [[1]])}
      partButtons
      onOpenPage={() => {}}
    />,
  );
  expect(getByTestId("viz-action-finish").textContent).toBe("Finish");
  expect(queryByTestId("viz-action-row")).toBeNull();
  // The buttons close the section: they sit under the rows, not over them.
  const buttons = getByTestId("viz-part-actions");
  const table = getByTestId("viz-table");
  expect(table.compareDocumentPosition(buttons) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  // The page host owns Copy and Add to Context: a viz has neither.
  expect(queryByTestId("viz-copy")).toBeNull();
  expect(queryByTestId("viz-add-to-context")).toBeNull();
  cleanup();
  // Only a page's node asks for them: without `partButtons` there are none.
  const plain = render(<VizView run={run({ viz: "table", actions: [finish] }, ["id"], [[1]])} onOpenPage={() => {}} />);
  expect(plain.queryByTestId("viz-action-finish")).toBeNull();
});

test("tree viz nodes nest rows and collapse a branch", () => {
  const { container, getByLabelText } = render(
    <VizView
      run={run(
        { viz: "tree", tree: { id: "id", parent: "p", label: "n" } },
        ["id", "p", "n"],
        [
          ["a", "", "root"],
          ["b", "a", "child"],
        ],
      )}
      onOpenPage={() => {}}
    />,
  );
  expect(container.querySelectorAll('[data-testid="viz-tree-node"]').length).toBe(2);
  fireEvent.click(getByLabelText("Collapse"));
  expect(container.querySelectorAll('[data-testid="viz-tree-node"]').length).toBe(1);
});

test("timeline viz nodes list entries oldest first", () => {
  const { container } = render(
    <VizView
      run={run(
        { viz: "timeline", timeline: { at: "at", label: "w", uri: null } },
        ["at", "w"],
        [
          ["2026-09-30", "shipped"],
          ["2026-09-29", "started"],
        ],
      )}
      onOpenPage={() => {}}
    />,
  );
  expect(container.querySelector('[data-testid="viz-timeline-entry-0"]')?.textContent).toContain("started");
});

test("an empty detail fact reads (none) and never links", () => {
  const link = { kind: "page", from: "target", line: null, base: null, head: null } as const;
  const { container } = render(
    <VizView
      run={{
        ...run({ viz: "detail" }, ["problems", "target"], [[null as unknown as string, "oxplow:oxplow/page?page=problems"]]),
        config: { ...base, viz: "detail", columns: [{ key: "problems", label: "Problems", link }] } as VizConfig,
      }}
      onOpenPage={() => {}}
    />,
  );
  const fact = container.querySelector('[data-testid="viz-detail"] dd');
  expect(fact?.textContent).toBe("(none)");
  expect(fact?.querySelector("a")).toBeNull();
});

test("a detail fact with a when is left out while that column is falsy, and drawn when it is truthy", () => {
  const columns = [{ key: "parent", label: "Parent" }, { key: "merged", label: "Merged", when: "merged" }];
  const plain = render(
    <VizView
      run={{ ...run({ viz: "detail" }, ["parent", "merged"], [["abc", null as unknown as string]]), config: { ...base, viz: "detail", columns } as VizConfig }}
      onOpenPage={() => {}}
    />,
  );
  expect([...plain.container.querySelectorAll('[data-testid="viz-detail"] dt')].map((d) => d.textContent)).toEqual(["Parent"]);
  const merge = render(
    <VizView
      run={{ ...run({ viz: "detail" }, ["parent", "merged"], [["abc", "def"]]), config: { ...base, viz: "detail", columns } as VizConfig }}
      onOpenPage={() => {}}
    />,
  );
  expect([...merge.container.querySelectorAll('[data-testid="viz-detail"] dt')].map((d) => d.textContent)).toEqual(["Parent", "Merged"]);
});

test("detail and steps viz nodes", () => {
  const detail = render(
    <VizView run={run({ viz: "detail" }, ["title", "state"], [["Fix it", "done"]])} onOpenPage={() => {}} />,
  );
  expect(detail.container.querySelector('[data-testid="viz-detail"]')?.textContent).toContain("Fix it");
  cleanup();
  const steps = render(
    <VizView
      run={run({ viz: "steps", steps: { label: "s", status: "st" } }, ["s", "st"], [["plan", "done"], ["ship", "x"]])}
      onOpenPage={() => {}}
    />,
  );
  expect(steps.container.querySelector('[data-testid="viz-step-0"]')?.getAttribute("data-status")).toBe("done");
  expect(steps.container.querySelector('[data-testid="viz-step-1"]')?.getAttribute("data-status")).toBe("pending");
});

// Which branches are closed is the step's history state: Back and a restart
// show the tree as it was left.
test("a tree's closed branches are the step's history state", () => {
  const states: Record<string, unknown>[] = [];
  const nav = { viewParams: {}, patchViewParams() {}, historyState: { "viz-tree.closed": ["a"] }, setHistoryState: (p: Record<string, unknown>) => states.push(p) } as unknown as PageNavigation;
  const tree = run(
    { viz: "tree", tree: { id: "id", parent: "p", label: "n" } },
    ["id", "p", "n"],
    [
      ["a", "", "root"],
      ["b", "a", "child"],
    ],
  );
  const { container, getByLabelText } = render(
    <PageNavigationContext.Provider value={nav}>
      <VizView run={tree} onOpenPage={() => {}} />
    </PageNavigationContext.Provider>,
  );
  expect(container.querySelectorAll('[data-testid="viz-tree-node"]').length).toBe(1);
  fireEvent.click(getByLabelText("Expand"));
  expect(states).toEqual([{ "viz-tree.closed": [] }]);
});

test("a folded folder stays the one folded when rows come before it", () => {
  const files = (paths: string[]) => run({ viz: "tree", tree: { path: "path" } as never }, ["path"], paths.map((p) => [p]));
  const labels = (view: ReturnType<typeof render>) => view.getAllByTestId("viz-tree-label").map((l) => l.textContent);
  const view = render(<VizView run={files(["docs/x.md", "src/a.rs"])} onOpenPage={() => {}} />);
  expect(labels(view)).toEqual(["docs", "x.md", "src", "a.rs"]);
  fireEvent.click(view.getByText("src"));
  expect(labels(view)).toEqual(["docs", "x.md", "src"]);
  view.rerender(<VizView run={files(["apps/n.ts", "docs/x.md", "src/a.rs"])} onOpenPage={() => {}} />);
  expect(labels(view)).toEqual(["apps", "n.ts", "docs", "x.md", "src"]);
});

// A chart mark is a row: a column's `select` makes a click on a mark pick
// its row, as a click on a table row does, and the picked mark is drawn
// selected.
const picking = { key: "day", select: "day_pick" } as never;

test("a bar picks its row when a column selects, and the picked bar is drawn selected", () => {
  const picked: [string, unknown][] = [];
  const r = run({ viz: "bar", chart: { ...chart, x: "day", y: "n" }, columns: [picking] }, ["day", "n"], [["mon", 3], ["tue", 5]]);
  const { container } = render(
    <VizView run={{ ...r, params: { day_pick: "tue" } }} onOpenPage={() => {}} onSetParam={(n, v) => picked.push([n, v])} />,
  );
  const bars = container.querySelectorAll('[data-testid="viz-bar-mark"]');
  expect(bars.length).toBe(2);
  expect(bars[0]!.getAttribute("aria-selected")).toBe("false");
  expect(bars[1]!.getAttribute("aria-selected")).toBe("true");
  fireEvent.click(bars[0]!);
  expect(picked).toEqual([["day_pick", "mon"]]);
});

// A chart mark has its row's menu, as a table row does: on a right-click,
// and on Shift+F10 where the menu holds more than Add to Context (the rule
// a table row's ☰ follows), which then makes the mark a control.
const marksOf: [string, Partial<VizConfig>, string][] = [
  ["bar", { viz: "bar", chart: { ...chart, x: "name", y: "n" } }, "viz-bar-mark"],
  ["line", { viz: "line", chart: { ...chart, x: "n", y: "n" } }, "trend-point"],
  ["treemap", { viz: "treemap", hierarchy: { id: "name", size: "n" } as never }, "viz-treemap-tile"],
  ["flame", { viz: "flame", hierarchy: { id: "name", size: "n" } as never }, "viz-flame-bar"],
  ["matrix", { viz: "matrix", matrix: { row: "name", column: "name", value: "n", label: null } as never }, "viz-matrix-cell"],
  ["spans", { viz: "spans", spans: { start: "n", label: "name" } as never }, "viz-spans-mark"],
];
const rowAction = {
  id: "go",
  label: "Go There",
  command: "x.go",
  row: true,
  input: { name: "{{row.name}}" },
} as never;

for (const [name, viz, testid] of marksOf) {
  test(`a ${name} mark opens its row's menu on a right-click and from the keyboard`, () => {
    const r = run({ ...viz, actions: [rowAction] }, ["name", "n"], [["mon", 3], ["tue", 5]]);
    const { container, queryByText, getByText } = render(<VizView run={r} onOpenPage={() => {}} />);
    const marks = container.querySelectorAll(`[data-testid="${testid}"]`);
    expect(marks.length).toBe(2);
    fireEvent.contextMenu(marks[0]!);
    expect(getByText("Go There")).not.toBeNull();
    expect(getByText("Add to Context")).not.toBeNull();
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(queryByText("Go There")).toBeNull();
    expect(marks[1]!.getAttribute("role")).toBe("option");
    fireEvent.keyDown(marks[1]!, { key: "F10", shiftKey: true });
    expect(getByText("Go There")).not.toBeNull();
  });

  test(`a ${name} mark whose menu is only Add to Context has it on a right-click and is no control`, () => {
    const { container, getByText } = render(<VizView run={run(viz, ["name", "n"], [["mon", 3], ["tue", 5]])} onOpenPage={() => {}} />);
    const mark = container.querySelector(`[data-testid="${testid}"]`)!;
    expect(mark.getAttribute("role")).toBeNull();
    expect(mark.getAttribute("tabindex")).toBeNull();
    fireEvent.contextMenu(mark);
    expect(getByText("Add to Context")).not.toBeNull();
  });
}

test("a bar with nothing to pick is not a control", () => {
  const { container } = render(
    <VizView run={run({ viz: "bar", chart: { ...chart, x: "day", y: "n" } }, ["day", "n"], [["mon", 3]])} onOpenPage={() => {}} />,
  );
  expect(container.querySelector('[data-testid="viz-bar-mark"]')!.getAttribute("role")).toBeNull();
});

test("a treemap tile picks its row when a column selects, before its link", () => {
  const picked: [string, unknown][] = [];
  const opened: string[] = [];
  const r = run(
    {
      viz: "treemap",
      hierarchy: { id: "path", size: "churn" },
      columns: [{ key: "path", label: null, link: { kind: "file", from: null, line: null }, select: "file" }] as never,
    },
    ["path", "churn"],
    [
      ["a.rs", 5],
      ["b.rs", 2],
    ],
  );
  const { container } = render(
    <VizView run={{ ...r, params: { file: "b.rs" } }} onOpenPage={(ref) => opened.push(ref.id)} onSetParam={(n, v) => picked.push([n, v])} />,
  );
  const tiles = container.querySelectorAll('[data-testid="viz-treemap-tile"]');
  expect(tiles[0]!.getAttribute("aria-selected")).toBe("false");
  expect(tiles[1]!.getAttribute("aria-selected")).toBe("true");
  fireEvent.click(tiles[0]!);
  expect(picked).toEqual([["file", "a.rs"]]);
  expect(opened).toEqual([]);
});

test("a matrix draws a coloured cell per filled (row, column), picks its row on a click, and keeps its legend", () => {
  const picked: [string, unknown][] = [];
  const r = run(
    {
      viz: "matrix",
      matrix: { row: "r", column: "c", value: "n", label: null },
      columns: [{ key: "r", label: null, select: "pick" }] as never,
    },
    ["r", "c", "n"],
    [
      ["app", "db", 0],
      ["app", "ui", 100],
      ["db", "ui", 50],
    ],
  );
  const { container } = render(<VizView run={{ ...r, params: { pick: "db" } }} onOpenPage={() => {}} onSetParam={(n, v) => picked.push([n, v])} />);
  const cells = [...container.querySelectorAll('[data-testid="viz-matrix-cell"]')];
  expect(cells.map((c) => [c.getAttribute("data-row"), c.getAttribute("data-col")])).toEqual([["app", "db"], ["app", "ui"], ["db", "ui"]]);
  expect(cells.map((c) => c.querySelector("rect")!.getAttribute("fill"))).toEqual(["var(--chart-seq-1)", "var(--chart-seq-5)", "var(--chart-seq-3)"]);
  expect(cells.map((c) => c.getAttribute("aria-selected"))).toEqual(["false", "false", "true"]);
  expect(container.querySelectorAll('[data-testid="viz-legend"] span').length).toBeGreaterThan(0);
  fireEvent.click(cells[1]!);
  expect(picked).toEqual([["pick", "app"]]);
});

test("in a matrix the arrow keys move over the grid: left and right along a row, up and down along a column, skipping empty places", () => {
  const r = run(
    { viz: "matrix", matrix: { row: "r", column: "c", value: "n", label: null }, columns: [{ key: "r", label: null, select: "pick" }] as never },
    ["r", "c", "n"],
    [
      ["a", "x", 1],
      ["a", "z", 2],
      ["b", "y", 3],
      ["c", "x", 4],
      ["c", "z", 5],
    ],
  );
  const { container } = render(<VizView run={r} onOpenPage={() => {}} onSetParam={() => {}} />);
  const cell = (row: string, col: string) => container.querySelector<SVGElement>(`[data-testid="viz-matrix-cell"][data-row="${row}"][data-col="${col}"]`)!;
  const press = (from: SVGElement, key: string) => {
    from.focus();
    fireEvent.keyDown(from, { key });
    return document.activeElement;
  };
  expect(press(cell("a", "x"), "ArrowDown")).toBe(cell("c", "x"));
  expect(press(cell("c", "x"), "ArrowUp")).toBe(cell("a", "x"));
  expect(press(cell("a", "z"), "ArrowDown")).toBe(cell("c", "z"));
  expect(press(cell("a", "x"), "ArrowRight")).toBe(cell("a", "z"));
  expect(press(cell("a", "z"), "ArrowLeft")).toBe(cell("a", "x"));
  // Past an end of the row or column it stays.
  expect(press(cell("a", "z"), "ArrowRight")).toBe(cell("a", "z"));
  expect(press(cell("a", "x"), "ArrowUp")).toBe(cell("a", "x"));
  // Home and End go to the first and last cell.
  expect(press(cell("b", "y"), "Home")).toBe(cell("a", "x"));
  expect(press(cell("b", "y"), "End")).toBe(cell("c", "z"));
});

test("in a matrix where only some cells are controls the arrow keys go to the nearest control", () => {
  const when = { ...(rowAction as object), when: "ok", input: { name: "{{row.c}}" } } as never;
  const r = run(
    { viz: "matrix", matrix: { row: "r", column: "c", value: "n", label: null }, actions: [when] },
    ["r", "c", "n", "ok"],
    [
      ["a", "w", 1, 0],
      ["a", "x", 2, 1],
      ["a", "y", 3, 0],
      ["a", "z", 4, 1],
    ],
  );
  const { container } = render(<VizView run={r} onOpenPage={() => {}} />);
  const cell = (col: string) => container.querySelector<SVGElement>(`[data-testid="viz-matrix-cell"][data-col="${col}"]`)!;
  expect(["w", "x", "y", "z"].map((c) => cell(c).getAttribute("role"))).toEqual([null, "option", null, "option"]);
  cell("x").focus();
  fireEvent.keyDown(cell("x"), { key: "ArrowRight" });
  expect(document.activeElement).toBe(cell("z"));
  fireEvent.keyDown(cell("z"), { key: "ArrowLeft" });
  expect(document.activeElement).toBe(cell("x"));
});

test("a matrix with nothing to pick or open is not a control, and says what it left out", () => {
  const rows = Array.from({ length: 41 }, (_, i) => [`r${i + 1}`, "c", i + 1]);
  const { container } = render(
    <VizView run={run({ viz: "matrix", matrix: { row: "r", column: "c", value: "n", label: null } }, ["r", "c", "n"], rows)} onOpenPage={() => {}} />,
  );
  expect(container.querySelector('[data-testid="viz-matrix-cell"]')!.getAttribute("role")).toBeNull();
  expect(container.querySelector('[data-testid="viz-matrix-note"]')!.textContent).toContain("Aggregate in SQL");
});

test("a matrix fits: no inner height cap, cells as wide as their text, labels apart from the scrolling cells", () => {
  const rows = Array.from({ length: 27 }, (_, i) => [`crate${i}`, `crate${(i + 1) % 27}`, 1582]);
  const { container } = render(
    <VizView run={run({ viz: "matrix", matrix: { row: "r", column: "c", value: "n", label: null } }, ["r", "c", "n"], rows)} onOpenPage={() => {}} />,
  );
  const scroll = container.querySelector<HTMLElement>('[data-testid="viz-matrix-scroll"]')!;
  // The page scrolls down; the matrix only sideways, when even its
  // narrowest cells do not fit.
  expect(scroll.style.maxHeight).toBe("");
  expect(scroll.style.overflowX).toBe("auto");
  const rect = container.querySelector('[data-testid="viz-matrix-cell"] rect')!;
  // "1,582" does not fit in 28px at 11px text: the cell grows to its text.
  expect(Number(rect.getAttribute("width"))).toBeGreaterThan(28);
  // The row labels are their own sticky svg, so the cells scroll under them.
  const labels = [...container.querySelectorAll<HTMLElement>("svg")].find((s) => s.style.left === "0px");
  expect(labels).toBeDefined();
  expect(labels!.textContent).toContain("crate26");
  expect(container.querySelectorAll('[data-testid="viz-matrix-cell"]').length).toBe(27);
});

test("a matrix wider than its page shrinks its cells to fit and draws no number in a cell narrower than its text", () => {
  const desc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientWidth");
  Object.defineProperty(HTMLElement.prototype, "clientWidth", { configurable: true, get: () => 700 });
  try {
    const rows = Array.from({ length: 27 }, (_, i) => [`crate${i}`, `crate${(i + 1) % 27}`, 1582]);
    const { container } = render(
      <VizView run={run({ viz: "matrix", matrix: { row: "r", column: "c", value: "n", label: null } }, ["r", "c", "n"], rows)} onOpenPage={() => {}} />,
    );
    const rect = container.querySelector('[data-testid="viz-matrix-cell"] rect')!;
    expect(Number(rect.getAttribute("width"))).toBeLessThan(30);
    expect(container.querySelector('[data-testid="viz-matrix-cell"] text')).toBeNull();
    expect(container.querySelector('[data-testid="viz-matrix-cell"] title')!.textContent).toContain("1,582");
  } finally {
    if (desc) Object.defineProperty(HTMLElement.prototype, "clientWidth", desc);
    else delete (HTMLElement.prototype as unknown as Record<string, unknown>).clientWidth;
  }
});

test("a square matrix draws its diagonal apart, empty or filled", () => {
  const { container } = render(
    <VizView
      run={run({ viz: "matrix", matrix: { row: "r", column: "c", value: "n", label: null, square: true } }, ["r", "c", "n"], [
        ["app", "db", 3],
        ["db", "db", 1],
      ])}
      onOpenPage={() => {}}
    />,
  );
  // Rows and columns are app, db: the diagonal is (app, app) empty and (db, db) filled.
  expect(container.querySelectorAll('[data-testid="viz-matrix-diagonal"]').length).toBe(1);
  const filled = [...container.querySelectorAll('[data-testid="viz-matrix-cell"]')].filter((c) => c.getAttribute("data-diagonal") === "true");
  expect(filled.map((c) => [c.getAttribute("data-row"), c.getAttribute("data-col")])).toEqual([["db", "db"]]);
});

const lineRows = [
  ["2026-11-01T00:00:00Z", 1, "a"],
  ["2026-11-02T00:00:00Z", 4, "b"],
  ["2026-11-03T00:00:00Z", 2, "c"],
];

test("a line point picks its row when a column selects, and the picked point is drawn", () => {
  const picked: [string, unknown][] = [];
  const r = run(
    { viz: "line", chart: { ...chart, x: "t", y: "v" }, columns: [{ key: "id", select: "point" }] as never },
    ["t", "v", "id"],
    lineRows,
  );
  const { container } = render(
    <VizView run={{ ...r, params: { point: "b" } }} onOpenPage={() => {}} onSetParam={(n, v) => picked.push([n, v])} />,
  );
  const points = container.querySelectorAll('[data-testid="trend-point"]');
  expect(points.length).toBe(3);
  expect(points[1]!.getAttribute("aria-selected")).toBe("true");
  fireEvent.click(points[2]!);
  expect(picked).toEqual([["point", "c"]]);
});

/** The chart's svg as if drawn 760 px wide at the page's left edge. */
function sized(svg: Element) {
  (svg as SVGElement).getBoundingClientRect = () => ({ left: 0, top: 0, width: 760, height: 220, right: 760, bottom: 220, x: 0, y: 0, toJSON() {} }) as DOMRect;
}

test("dragging across a line chart with `select_range` sets its date_range param to the span", () => {
  const picked: [string, unknown][] = [];
  const r = run(
    {
      viz: "line",
      chart: { ...chart, x: "t", y: "v", select_range: "span" },
      params: [{ name: "span", type: "date_range", role: "filter" }] as never,
    },
    ["t", "v", "id"],
    lineRows,
  );
  const { container } = render(<VizView run={r} onOpenPage={() => {}} onSetParam={(n, v) => picked.push([n, v])} />);
  const svg = container.querySelector('[data-testid="viz-line"] svg')!;
  sized(svg);
  fireEvent.pointerDown(svg, { clientX: 100, pointerId: 1 });
  fireEvent.pointerMove(svg, { clientX: 400, pointerId: 1 });
  fireEvent.pointerUp(svg, { clientX: 400, pointerId: 1 });
  expect(picked.length).toBe(1);
  const [name, value] = picked[0]!;
  expect(name).toBe("span");
  const [from, to] = String(value).split("..");
  expect(Date.parse(from!)).toBeGreaterThan(Date.parse("2026-11-01T00:00:00Z"));
  expect(Date.parse(to!)).toBeLessThan(Date.parse("2026-11-03T00:00:00Z"));
  expect(Date.parse(from!)).toBeLessThan(Date.parse(to!));
});

test("a line chart shades the span its `select_range` param holds", () => {
  const r = run(
    {
      viz: "line",
      chart: { ...chart, x: "t", y: "v", select_range: "span" },
      params: [{ name: "span", type: "date_range", role: "filter" }] as never,
    },
    ["t", "v", "id"],
    lineRows,
  );
  const shaded = render(
    <VizView run={{ ...r, params: { span: "2026-11-01T12:00:00Z..2026-11-02T12:00:00Z" } }} onOpenPage={() => {}} onSetParam={() => {}} />,
  );
  expect(shaded.container.querySelector('[data-testid="trend-range"]')).not.toBeNull();
});

test("a chart's marks are one tab stop: the picked mark (else the first) takes focus, the arrows move it", () => {
  const r = run({ viz: "bar", chart: { ...chart, x: "day", y: "n" }, columns: [picking] }, ["day", "n"], [["mon", 3], ["tue", 5], ["wed", 1]]);
  const { container } = render(<VizView run={{ ...r, params: { day_pick: "tue" } }} onOpenPage={() => {}} onSetParam={() => {}} />);
  expect(container.querySelector('[data-testid="viz-bar"] [role="listbox"]')).not.toBeNull();
  const bars = [...container.querySelectorAll<HTMLElement>('[data-testid="viz-bar-mark"]')];
  expect(bars.map((b) => b.getAttribute("role"))).toEqual(["option", "option", "option"]);
  expect(bars.map((b) => b.tabIndex)).toEqual([-1, 0, -1]);
  bars[1]!.focus();
  fireEvent.keyDown(bars[1]!, { key: "ArrowRight" });
  expect(document.activeElement).toBe(bars[2]!);
  fireEvent.keyDown(bars[2]!, { key: "ArrowLeft" });
  expect(document.activeElement).toBe(bars[1]!);
});

test("a drag that starts on a line's point sets the range and picks nothing", () => {
  const picked: [string, unknown][] = [];
  const r = run(
    {
      viz: "line",
      chart: { ...chart, x: "t", y: "v", select_range: "span" },
      params: [{ name: "span", type: "date_range", role: "filter" }] as never,
      columns: [{ key: "id", select: "point" }] as never,
    },
    ["t", "v", "id"],
    lineRows,
  );
  const { container } = render(<VizView run={r} onOpenPage={() => {}} onSetParam={(n, v) => picked.push([n, v])} />);
  const svg = container.querySelector('[data-testid="viz-line"] svg')!;
  sized(svg);
  const point = container.querySelectorAll('[data-testid="trend-point"]')[0]!;
  fireEvent.pointerDown(point, { clientX: 100, pointerId: 1 });
  fireEvent.pointerMove(svg, { clientX: 400, pointerId: 1 });
  fireEvent.pointerUp(svg, { clientX: 400, pointerId: 1 });
  fireEvent.click(point);
  expect(picked.map(([n]) => n)).toEqual(["span"]);
});

test("a line chart shades the window a preset names, as the rail's range does", () => {
  const now = Date.now();
  const rows = [
    [new Date(now - 20 * 86_400_000).toISOString(), 1, "a"],
    [new Date(now - 1 * 86_400_000).toISOString(), 2, "b"],
  ];
  const r = run(
    { viz: "line", chart: { ...chart, x: "t", y: "v", select_range: "span" }, params: [{ name: "span", type: "date_range", role: "filter" }] as never },
    ["t", "v", "id"],
    rows,
  );
  const { container } = render(<VizView run={{ ...r, params: { span: "7d" } }} onOpenPage={() => {}} onSetParam={() => {}} />);
  expect(container.querySelector('[data-testid="trend-range"]')).not.toBeNull();
});

const spanBlock = { start: "s", end: "e", label: "l", lane: "lane", id: null, parent: null, tone: null, uri: null, select_range: null };
const spanRows = [
  ["agent", "2026-11-01T10:00:00Z", "2026-11-01T10:05:00Z", "turn 1", "t1"],
  ["tests", "2026-11-01T10:02:00Z", null, "cargo test", "x1"],
];

test("a spans viz draws a lane per subject, a bar per span and a marker for a moment", () => {
  const { container } = render(
    <VizView run={run({ viz: "spans", spans: spanBlock } as never, ["lane", "s", "e", "l", "id"], spanRows)} onOpenPage={() => {}} />,
  );
  expect([...container.querySelectorAll('[data-testid="viz-spans-lane"]')].map((l) => l.textContent)).toEqual(["agent", "tests"]);
  const marks = container.querySelectorAll('[data-testid="viz-spans-mark"]');
  expect(marks.length).toBe(2);
  expect(marks[0]!.querySelector("rect")).not.toBeNull();
  expect(marks[1]!.getAttribute("data-moment")).toBe("true");
  expect(marks[0]!.querySelector("title")!.textContent).toContain("turn 1");
  expect(marks[0]!.querySelector("title")!.textContent).toContain("5m");
  for (const el of container.querySelectorAll('[data-testid="viz-spans"] rect, [data-testid="viz-spans"] path, [data-testid="viz-spans"] text')) {
    for (const attr of ["fill", "stroke"]) {
      const v = el.getAttribute(attr);
      if (v !== null && v !== "none" && v !== "transparent") expect(v).toMatch(/^var\(--[a-z0-9-]+\)$/);
    }
  }
});

test("a span picks its row when a column selects", () => {
  const picked: [string, unknown][] = [];
  const r = run({ viz: "spans", spans: spanBlock, columns: [{ key: "id", select: "span_id" }] } as never, ["lane", "s", "e", "l", "id"], spanRows);
  const { container } = render(<VizView run={{ ...r, params: { span_id: "x1" } }} onOpenPage={() => {}} onSetParam={(n, v) => picked.push([n, v])} />);
  const marks = container.querySelectorAll('[data-testid="viz-spans-mark"]');
  expect(marks[1]!.getAttribute("aria-selected")).toBe("true");
  fireEvent.click(marks[0]!);
  expect(picked).toEqual([["span_id", "t1"]]);
});

test("a span opens its `uri` when nothing selects", () => {
  const opened: string[] = [];
  const nav = { openRef: (ref: string) => opened.push(ref) } as unknown as PageNavigation;
  const { container } = render(
    <PageNavigationContext.Provider value={nav}>
      <VizView
        run={run({ viz: "spans", spans: { ...spanBlock, uri: "u" } } as never, ["lane", "s", "e", "l", "u"], [["a", "2026-11-01T10:00:00Z", "2026-11-01T10:01:00Z", "x", "oxplow:oxplow/turn?id=trn1"]])}
        onOpenPage={() => {}}
      />
    </PageNavigationContext.Provider>,
  );
  fireEvent.click(container.querySelector('[data-testid="viz-spans-mark"]')!);
  expect(opened).toEqual(["oxplow:oxplow/turn?id=trn1"]);
});

test("a spans viz says how many rows it couldn't place", () => {
  const { container } = render(
    <VizView run={run({ viz: "spans", spans: spanBlock } as never, ["lane", "s", "e", "l", "id"], [...spanRows, ["agent", null, null, "lost", "z"]])} onOpenPage={() => {}} />,
  );
  expect(container.querySelector('[data-testid="viz-spans-note"]')!.textContent).toContain("1 row has no start");
});

test("dragging across the time axis zooms in, and Reset shows the whole span again", () => {
  const { container, getByText } = render(
    <VizView run={run({ viz: "spans", spans: spanBlock } as never, ["lane", "s", "e", "l", "id"], spanRows)} onOpenPage={() => {}} />,
  );
  const axis = container.querySelector('[data-testid="viz-spans-axis"]')!;
  const svg = container.querySelector('[data-testid="viz-spans"] svg')!;
  sized(svg);
  const before = container.querySelector('[data-testid="viz-spans-axis"] text')!.textContent;
  fireEvent.pointerDown(axis, { clientX: 300, pointerId: 1 });
  fireEvent.pointerMove(axis, { clientX: 500, pointerId: 1 });
  fireEvent.pointerUp(axis, { clientX: 500, pointerId: 1 });
  expect(container.querySelector('[data-testid="viz-spans-axis"] text')!.textContent).not.toBe(before);
  fireEvent.click(getByText("Show all"));
  expect(container.querySelector('[data-testid="viz-spans-axis"] text')!.textContent).toBe(before);
});

test("zoomed past the first span, a span that is drawn takes the tab stop", () => {
  const r = run({ viz: "spans", spans: spanBlock, columns: [{ key: "id", select: "span_id" }] } as never, ["lane", "s", "e", "l", "id"], spanRows);
  const { container } = render(<VizView run={r} onOpenPage={() => {}} onSetParam={() => {}} />);
  const svg = container.querySelector('[data-testid="viz-spans"] svg')!;
  sized(svg);
  const axis = container.querySelector('[data-testid="viz-spans-axis"]')!;
  // The axis runs 128..792 of 800: zoom to its last third, past turn 1's start.
  fireEvent.pointerDown(axis, { clientX: 600, pointerId: 1 });
  fireEvent.pointerMove(axis, { clientX: 790, pointerId: 1 });
  fireEvent.pointerUp(axis, { clientX: 790, pointerId: 1 });
  const stops = [...container.querySelectorAll<SVGElement>('[data-testid="viz-spans-mark"]')].filter((m) => m.getAttribute("tabindex") === "0");
  expect(stops.length).toBe(1);
});

test("spans that open a `uri` are a list the keyboard walks, Enter opening one", () => {
  const opened: string[] = [];
  const nav = { openRef: (ref: string) => opened.push(ref) } as unknown as PageNavigation;
  const { container } = render(
    <PageNavigationContext.Provider value={nav}>
      <VizView
        run={run({ viz: "spans", spans: { ...spanBlock, uri: "u" } } as never, ["lane", "s", "e", "l", "u"], [["a", "2026-11-01T10:00:00Z", "2026-11-01T10:01:00Z", "x", "oxplow:oxplow/turn?id=trn1"]])}
        onOpenPage={() => {}}
      />
    </PageNavigationContext.Provider>,
  );
  const mark = container.querySelector<SVGElement>('[data-testid="viz-spans-mark"]')!;
  expect(mark.getAttribute("role")).toBe("option");
  fireEvent.keyDown(mark, { key: "Enter" });
  expect(opened).toEqual(["oxplow:oxplow/turn?id=trn1"]);
});

test("a first click on a span after a zoom picks it", () => {
  const picked: [string, unknown][] = [];
  const r = run({ viz: "spans", spans: spanBlock, columns: [{ key: "id", select: "span_id" }] } as never, ["lane", "s", "e", "l", "id"], spanRows);
  const { container } = render(<VizView run={r} onOpenPage={() => {}} onSetParam={(n, v) => picked.push([n, v])} />);
  const svg = container.querySelector('[data-testid="viz-spans"] svg')!;
  sized(svg);
  const axis = container.querySelector('[data-testid="viz-spans-axis"]')!;
  fireEvent.pointerDown(axis, { clientX: 130, pointerId: 1 });
  fireEvent.pointerMove(axis, { clientX: 700, pointerId: 1 });
  fireEvent.pointerUp(axis, { clientX: 700, pointerId: 1 });
  fireEvent.click(container.querySelector('[data-testid="viz-spans-mark"]')!);
  expect(picked.length).toBe(1);
});

const files = [
  ["src/viz/a.ts", 30, 9],
  ["src/viz/b.ts", 10, 1],
  ["src/app.ts", 20, 5],
  ["docs/x.md", 5, 0],
];

test("a treemap over paths drills into a folder, and its breadcrumbs and Escape go back out", () => {
  const { container, getByRole } = render(
    <VizView run={run({ viz: "treemap", hierarchy: { path: "p", size: "n", color: "churn" } } as never, ["p", "n", "churn"], files)} onOpenPage={() => {}} />,
  );
  const labels = () => [...container.querySelectorAll('[data-testid="viz-treemap-tile"] text')].map((t) => t.textContent);
  expect(labels()).toContain("src");
  const src = [...container.querySelectorAll('[data-testid="viz-treemap-tile"]')].find((t) => t.querySelector("text")?.textContent === "src")!;
  expect(src.getAttribute("data-drills")).toBe("true");
  fireEvent.click(src);
  expect(container.querySelector('[data-testid="viz-hierarchy-crumbs"]')!.textContent).toContain("src");
  expect(labels()).toContain("viz");
  expect(labels()).not.toContain("docs");
  fireEvent.keyDown(container.querySelector('[data-testid="viz-treemap"]')!, { key: "Escape" });
  expect(labels()).toContain("docs");
  fireEvent.click(src);
  fireEvent.click(getByRole("button", { name: "All" }));
  expect(labels()).toContain("docs");
});

test("a numeric colour draws on the sequential scale, with a legend", () => {
  const { container } = render(
    <VizView run={run({ viz: "treemap", hierarchy: { path: "p", size: "n", color: "churn" } } as never, ["p", "n", "churn"], files)} onOpenPage={() => {}} />,
  );
  const fills = [...container.querySelectorAll('[data-testid="viz-treemap-tile"] rect')].map((r) => r.getAttribute("fill"));
  expect(fills.some((f) => f?.startsWith("var(--chart-seq-"))).toBe(true);
  expect(container.textContent).toContain("churn:");
});

test("a flame graph draws a bar per node a level below its parent, zooms into one, and dims what a search misses", () => {
  const rows = [
    ["t", null, "turn", 100],
    ["a", "t", "Read", 30],
    ["b", "t", "Edit", 20],
  ];
  const { container, getByRole } = render(
    <VizView run={run({ viz: "flame", hierarchy: { id: "id", parent: "up", label: "l", size: "ms" } } as never, ["id", "up", "l", "ms"], rows)} onOpenPage={() => {}} />,
  );
  const bars = () => [...container.querySelectorAll('[data-testid="viz-flame-bar"]')];
  expect(bars().length).toBe(3);
  const y = (label: string) => Number(bars().find((b) => b.querySelector("text")?.textContent === label)!.querySelector("rect")!.getAttribute("y"));
  expect(y("Read")).toBeGreaterThan(y("turn"));
  fireEvent.change(getByRole("searchbox", { name: "Find" }), { target: { value: "edit" } });
  expect(bars().filter((b) => b.getAttribute("data-match") === "true").length).toBe(1);
  fireEvent.click(bars().find((b) => b.querySelector("text")?.textContent === "turn")!);
  expect(container.querySelector('[data-testid="viz-hierarchy-crumbs"]')!.textContent).toContain("turn");
});

test("a flame graph's leaf picks its row when a column selects", () => {
  const picked: [string, unknown][] = [];
  const rows = [
    ["t", null, "turn", 100],
    ["a", "t", "Read", 30],
  ];
  const r = run({ viz: "flame", hierarchy: { id: "id", parent: "up", label: "l", size: "ms" }, columns: [{ key: "id", select: "call" }] } as never, ["id", "up", "l", "ms"], rows);
  const { container } = render(<VizView run={{ ...r, params: { call: "a" } }} onOpenPage={() => {}} onSetParam={(n, v) => picked.push([n, v])} />);
  const read = [...container.querySelectorAll('[data-testid="viz-flame-bar"]')].find((b) => b.querySelector("text")?.textContent === "Read")!;
  expect(read.getAttribute("aria-selected")).toBe("true");
  fireEvent.click(read);
  expect(picked).toEqual([["call", "a"]]);
});

test("a drilled-in treemap stays on its folder when the rows come back in another order", () => {
  const cfg = { viz: "treemap", hierarchy: { path: "p", size: "n" } } as never;
  const view = render(<VizView run={run(cfg, ["p", "n"], files.map(([p, n]) => [p, n] as (string | number)[]))} onOpenPage={() => {}} />);
  const src = [...view.container.querySelectorAll('[data-testid="viz-treemap-tile"]')].find((t) => t.querySelector("text")?.textContent === "src")!;
  fireEvent.click(src);
  view.rerender(<VizView run={run(cfg, ["p", "n"], [...files].reverse().map(([p, n]) => [p, n] as (string | number)[]))} onOpenPage={() => {}} />);
  expect(view.container.querySelector('[data-testid="viz-hierarchy-crumbs"]')!.textContent).toBe("All › src");
});

test("the tab stop is a tile that does something, and Escape inside the view goes back out a level", () => {
  // `README.md` is the largest and a leaf with nothing to do.
  const rows = [["README.md", 50], ["src/a.rs", 10], ["src/b.rs", 5]];
  const { container } = render(<VizView run={run({ viz: "treemap", hierarchy: { path: "p", size: "n" } } as never, ["p", "n"], rows)} onOpenPage={() => {}} />);
  const stops = [...container.querySelectorAll<SVGElement>('[data-testid="viz-treemap-tile"]')].filter((t) => t.getAttribute("tabindex") === "0");
  expect(stops.length).toBe(1);
  expect(stops[0]!.getAttribute("data-drills")).toBe("true");
  fireEvent.keyDown(stops[0]!, { key: "Enter" });
  expect(container.querySelector('[data-testid="viz-hierarchy-crumbs"]')!.textContent).toContain("src");
  // Escape elsewhere on the page leaves the view alone.
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(container.querySelector('[data-testid="viz-hierarchy-crumbs"]')!.textContent).toContain("src");
  fireEvent.keyDown(container.querySelector('[data-testid="viz-treemap"]')!, { key: "Escape" });
  expect(container.querySelector('[data-testid="viz-hierarchy-crumbs"]')!.textContent).toBe("All");
});

const graphBlock = { source: "s", target: "t", label: null, weight: null, certainty: "c", source_group: null, target_group: null, select: null };
const graphRows = [
  ["app", "db", "exact"],
  ["app", "domain", "exact"],
  ["db", "domain", "name"],
  ["cli", "app", "exact"],
];

test("a graph draws a node per end and an edge per row, an approximate one dashed", () => {
  const { container } = render(<VizView run={run({ viz: "graph", graph: graphBlock } as never, ["s", "t", "c"], graphRows)} onOpenPage={() => {}} />);
  expect(container.querySelectorAll('[data-testid="viz-graph-node"]').length).toBe(4);
  const edges = [...container.querySelectorAll('[data-testid="viz-graph-edge"]')];
  expect(edges.length).toBe(4);
  expect(edges.filter((e) => e.getAttribute("stroke-dasharray")).length).toBe(1);
  for (const el of container.querySelectorAll('[data-testid="viz-graph"] rect, [data-testid="viz-graph"] path, [data-testid="viz-graph"] text')) {
    for (const attr of ["fill", "stroke"]) {
      const v = el.getAttribute(attr);
      if (v !== null && v !== "none" && v !== "transparent") expect(v).toMatch(/^var\(--[a-z0-9-]+\)$/);
    }
  }
});

test("a node click focuses its neighbours, sets the select param, and Show all undoes the focus", () => {
  const picked: [string, unknown][] = [];
  const r = run({ viz: "graph", graph: { ...graphBlock, select: "node" }, params: [{ name: "node" }] } as never, ["s", "t", "c"], graphRows);
  const { container, getByRole } = render(<VizView run={r} onOpenPage={() => {}} onSetParam={(n, v) => picked.push([n, v])} />);
  const node = (id: string) => container.querySelector(`[data-testid="viz-graph-node"][data-node="${id}"]`)!;
  fireEvent.click(node("db"));
  expect(picked).toEqual([["node", "db"]]);
  // db's neighbours stay; cli, two hops away, is dimmed.
  expect(node("app").getAttribute("data-dim")).toBeNull();
  expect(node("domain").getAttribute("data-dim")).toBeNull();
  expect(node("cli").getAttribute("data-dim")).toBe("true");
  fireEvent.click(getByRole("button", { name: "Show all" }));
  expect(node("cli").getAttribute("data-dim")).toBeNull();
});

test("a matrix caps a cell's width and clips its text; a focused cell is not under the sticky labels", () => {
  const long = "x".repeat(60);
  const { container } = render(
    <VizView run={run({ viz: "matrix", matrix: { row: "r", column: "c", value: "n", label: null } }, ["r", "c", "n"], [["alpha", "beta", long]])} onOpenPage={() => {}} />,
  );
  const rect = container.querySelector('[data-testid="viz-matrix-cell"] rect')!;
  expect(Number(rect.getAttribute("width"))).toBeLessThanOrEqual(162);
  expect(container.querySelector('[data-testid="viz-matrix-cell"] text')!.textContent!.endsWith("…")).toBe(true);
  const scroll = container.querySelector<HTMLElement>('[data-testid="viz-matrix-scroll"]')!;
  const labels = [...container.querySelectorAll<SVGElement>("svg")].find((s) => (s as unknown as HTMLElement).style.left === "0px")!;
  expect(scroll.style.scrollPaddingLeft).toBe(`${labels.getAttribute("width")}px`);
});

// Escape closes the topmost layer only: a key a view used (clearing Find,
// letting go of a drag) is not seen by the layer under it, such as a drawer
// listening on the window.
function escapeReaches(target: Element | Window) {
  let seen = false;
  const onKey = (e: KeyboardEvent) => {
    if (e.key === "Escape" && !e.defaultPrevented) seen = true;
  };
  window.addEventListener("keydown", onKey);
  fireEvent.keyDown(target, { key: "Escape" });
  window.removeEventListener("keydown", onKey);
  return seen;
}

test("Escape that clears a flame graph's Find is not passed on to the layer under it", () => {
  const rows = [["t", null, "turn", 100], ["a", "t", "Read", 30]];
  const { getByRole } = render(
    <VizView run={run({ viz: "flame", hierarchy: { id: "id", parent: "up", label: "l", size: "ms" } } as never, ["id", "up", "l", "ms"], rows)} onOpenPage={() => {}} />,
  );
  const find = getByRole("searchbox", { name: "Find" });
  fireEvent.change(find, { target: { value: "read" } });
  expect(escapeReaches(find)).toBe(false);
  expect((find as HTMLInputElement).value).toBe("");
  // Nothing to clear: Escape goes on to the layer under.
  expect(escapeReaches(find)).toBe(true);
});

test("Escape that lets go of a spans drag is not passed on to the layer under it", () => {
  const { container } = render(
    <VizView run={run({ viz: "spans", spans: spanBlock } as never, ["lane", "s", "e", "l", "id"], spanRows)} onOpenPage={() => {}} />,
  );
  const axis = container.querySelector('[data-testid="viz-spans-axis"]')!;
  sized(container.querySelector('[data-testid="viz-spans"] svg')!);
  fireEvent.pointerDown(axis, { clientX: 300, pointerId: 1 });
  expect(escapeReaches(window)).toBe(false);
  // No drag left: Escape goes on.
  expect(escapeReaches(window)).toBe(true);
});

test("a zoom is dropped when the rows come back in another window of time", () => {
  const view = render(
    <VizView run={run({ viz: "spans", spans: spanBlock } as never, ["lane", "s", "e", "l", "id"], spanRows)} onOpenPage={() => {}} />,
  );
  const axis = view.container.querySelector('[data-testid="viz-spans-axis"]')!;
  sized(view.container.querySelector('[data-testid="viz-spans"] svg')!);
  fireEvent.pointerDown(axis, { clientX: 300, pointerId: 1 });
  fireEvent.pointerMove(axis, { clientX: 500, pointerId: 1 });
  fireEvent.pointerUp(axis, { clientX: 500, pointerId: 1 });
  const later = [["agent", "2026-11-02T10:00:00Z", "2026-11-02T10:05:00Z", "turn 9", "t9"]];
  view.rerender(<VizView run={run({ viz: "spans", spans: spanBlock } as never, ["lane", "s", "e", "l", "id"], later)} onOpenPage={() => {}} />);
  expect(view.container.querySelectorAll('[data-testid="viz-spans-mark"]').length).toBe(1);
});
