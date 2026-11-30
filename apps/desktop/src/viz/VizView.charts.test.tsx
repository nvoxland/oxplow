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
const chart = { x: null, y: null, series: null, label: null, size: null, group: null };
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
          chart: { ...chart, label: "path", size: "churn", group: "area" },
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
  // Its one column, and the column of its rows' ☰.
  expect(shown.queryAllByRole("columnheader")).toHaveLength(2);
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
  const nav = { viewParams: {}, patchViewParams() {}, historyState: { "viz-tree.closed": ["0"] }, setHistoryState: (p: Record<string, unknown>) => states.push(p) } as unknown as PageNavigation;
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
      chart: { ...chart, label: "path", size: "churn" },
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
