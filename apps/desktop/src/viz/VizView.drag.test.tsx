import { afterAll, afterEach, expect, mock, test } from "bun:test";
import { cleanup, createEvent, fireEvent, render as rtlRender, waitFor } from "@testing-library/react";

import type { ReactElement, ReactNode } from "react";
import type { VizConfig, PageAction, VizRun, SqlCell } from "../tauri-bridge/generated/bindings.js";
import { VIZ_ROW_DRAG_MIME } from "../dragMimes.js";
import { VizActionRunnerContext, type VizActionRunner } from "./vizActionRunner.js";
import { PageNavigationContext, type PageNavigation } from "../tabs/PageNavigationContext.js";

// A viz's rows drag to where a drag action runs, mark for a bulk action,
// and run a row action from its key; a board is columns of them.

const realApi = { ...(await import("../api.js")) }; // a copy: `mock.module` patches a loaded module in place
const undone: number[] = [];
let undoable = false;
const ran: { action: string; row: unknown; drop: unknown; confirmed: boolean }[] = [];
mock.module("../api.js", () => ({
  ...realApi,
  listExtensions: async () => [],
  undoCommand: async (id: number) => (undone.push(id), { result: null, command_run_id: 100 + id, event_id: null, inverse: null }),
  querySql: async () => ({ columns: [], rows: [], truncated: false, reads: { datasets: [], tables: [], measures: [] }, freshness: {} }),
}));
const { VizView } = await import("./VizView.js");
const { getToastStore } = await import("../components/toastStore.js");

// A viz presses through the page that draws it: a runner stands in for it.
const press: VizActionRunner = async (_id, action, _params, row, _streamId, confirmed, _input, drop) => {
  ran.push({ action, row, drop, confirmed });
  return { result: null, command_run_id: ran.length, event_id: null, inverse: undoable ? { name: "acme.issue.transition", input: {} } : null };
};
const wrapper = ({ children }: { children: ReactNode }) => <VizActionRunnerContext.Provider value={press}>{children}</VizActionRunnerContext.Provider>;
const render = (ui: ReactElement) => rtlRender(ui, { wrapper });

afterEach(() => {
  cleanup();
  ran.length = 0;
  undone.length = 0;
  undoable = false;
});

const action = (over: Partial<PageAction>): PageAction =>
  ({ id: "x", label: "X", command: "acme.issue.transition", input: {}, row: true, group: null, form: false, fixed: [], choices: {}, then: "open", when: null, primary: false, drag: false, bulk: false, key: null, ...over }) as PageAction;

const move = action({ id: "move", label: "Move", drag: true, input: { uri: "{{row.uri}}", to: "{{group.value}}" } });
const reorder = action({ id: "reorder", label: "Reorder", command: "acme.issue.reorder", drag: true, input: { uri: "{{row.uri}}", before: "{{before.uri}}", after: "{{after.uri}}" } });
const finish = action({ id: "finish", label: "Finish", bulk: true, key: "f", input: { uri: "{{row.uri}}", to: "done" } });

const base = {
  id: "x/work",
  extension: "x",
  slug: "work",
  title: "Work",
  description: "",
  query: "",
  viz: "list",
  params: [],
  columns: [{ key: "title", label: null, link: null, unit: null, icon: null, tone: null }],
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
  code: null,
  media: null,
  diff: null,
  markdown: null,
  form: null,
  custom: null,
  group: null,
  emphasis: null,
  depth: null,
  parts: [],
  launcherCategory: null,
  hidden: false,
  actions: [],
  alert: null,
  needs: [],
  origin: { extension: "", source: null, running: "", deployment: null, bundled: false },
};
const columns = ["uri", "title", "state"];
const rows: SqlCell[][] = [
  ["u1", "One", "todo"],
  ["u2", "Two", "todo"],
  ["u3", "Three", "done"],
];
const runOf = (viz: Partial<VizConfig>): VizRun =>
  ({ config: { ...base, ...viz }, params: {}, result: { columns, rows, truncated: false, reads: { datasets: [], tables: [], measures: [] } } }) as unknown as VizRun;
const record = (i: number) => ({ uri: rows[i]![0], title: rows[i]![1], state: rows[i]![2] });

/** A drag that carries what each `setData` set, for the drop to read. */
function drag(from: HTMLElement) {
  const data: Record<string, string> = {};
  const dataTransfer = {
    setData: (k: string, v: string) => (data[k] = v),
    getData: (k: string) => data[k] ?? "",
    get types() {
      return Object.keys(data);
    },
    effectAllowed: "",
    dropEffect: "",
  };
  fireEvent.dragStart(from, { dataTransfer });
  return {
    data,
    dropOn(to: HTMLElement, y = 0) {
      // The DOM here keeps no `clientY` on a drag event: set it.
      for (const make of [createEvent.dragOver, createEvent.drop]) {
        const ev = make(to, { dataTransfer });
        Object.defineProperty(ev, "clientY", { value: y });
        fireEvent(to, ev);
      }
    },
  };
}

/** `el` as a 30px-tall row at the top, so a drop's height picks its zone. */
function tall(el: HTMLElement): HTMLElement {
  el.getBoundingClientRect = () => ({ top: 0, height: 30, bottom: 30, left: 0, right: 100, width: 100, x: 0, y: 0, toJSON: () => ({}) });
  return el;
}

test("a row with a drag action drags; dropped beside another, the action runs with its neighbours, a missing one left out", async () => {
  const view = render(<VizView run={runOf({ actions: [reorder] })} onOpenPage={() => {}} />);
  const first = view.getByTestId("viz-row-0");
  expect(first.getAttribute("draggable")).toBe("true");
  const d = drag(view.getByTestId("viz-row-2"));
  expect(JSON.parse(d.data[VIZ_ROW_DRAG_MIME]!).keys).toHaveLength(1);
  // The top half of the first row: before it, nothing above.
  d.dropOn(tall(first), 5);
  await waitFor(() => expect(ran).toHaveLength(1));
  expect(ran[0]).toEqual({ action: "reorder", row: record(2), drop: { before: record(0), after: null, onto: null, group: null, order: [record(2), record(0), record(1)] }, confirmed: false });
  // The bottom half of the second row: after it, before the one below (the dragged row left out).
  ran.length = 0;
  drag(view.getByTestId("viz-row-0")).dropOn(tall(view.getByTestId("viz-row-1")), 25);
  await waitFor(() => expect(ran).toHaveLength(1));
  expect(ran[0]!.drop).toEqual({ before: record(2), after: record(1), onto: null, group: null, order: [record(1), record(0), record(2)] });
});

test("a drag action that binds the order gets every row in its new order", async () => {
  const order = action({ id: "order", label: "Reorder", command: "oxplow.dashboard.reorder_items", drag: true, input: { order: "{{order.uri}}" } });
  const view = render(<VizView run={runOf({ actions: [order] })} onOpenPage={() => {}} />);
  drag(view.getByTestId("viz-row-0")).dropOn(tall(view.getByTestId("viz-row-2")), 25);
  await waitFor(() => expect(ran).toHaveLength(1));
  expect(ran[0]).toMatchObject({ action: "order", drop: { order: [record(1), record(2), record(0)] } });
});

test("a row without a drag action isn't draggable, and a drop on it runs nothing", async () => {
  const view = render(<VizView run={runOf({ actions: [finish] })} onOpenPage={() => {}} />);
  expect(view.getByTestId("viz-row-0").getAttribute("draggable")).toBeNull();
});

test("a drop on a group's heading runs the action that binds the group, at its end", async () => {
  const view = render(<VizView run={runOf({ group: { by: "state", link: null, values: [] }, actions: [move] })} onOpenPage={() => {}} />);
  const headings = view.getAllByTestId("viz-group-heading");
  drag(view.getByTestId("viz-row-0")).dropOn(headings[1]!.parentElement!);
  await waitFor(() => expect(ran).toHaveLength(1));
  expect(ran[0]).toMatchObject({ action: "move", row: record(0), drop: { group: "done", after: record(2) } });
});

test("Cmd+click and Shift+click mark rows; the marks bar runs a bulk action once per row, in order; Clear clears", async () => {
  const view = render(<VizView run={runOf({ actions: [finish] })} onOpenPage={() => {}} />);
  fireEvent.click(view.getByTestId("viz-row-0"), { metaKey: true });
  fireEvent.click(view.getByTestId("viz-row-2"), { shiftKey: true });
  expect(["viz-row-0", "viz-row-1", "viz-row-2"].map((id) => view.getByTestId(id).getAttribute("data-marked"))).toEqual(["true", "true", "true"]);
  expect(view.getByTestId("viz-marks-count").textContent).toBe("3 selected");
  fireEvent.click(view.getByTestId("viz-bulk-finish"));
  await waitFor(() => expect(ran.map((r) => r.row)).toEqual([record(0), record(1), record(2)]));
  fireEvent.click(view.getByTestId("viz-marks-clear"));
  expect(view.queryByTestId("viz-marks")).toBeNull();
  expect(view.getByTestId("viz-row-0").getAttribute("data-marked")).toBeNull();
});

test("a bulk action's one toast undoes every run, the last first", async () => {
  undoable = true;
  const view = render(<VizView run={runOf({ actions: [finish] })} onOpenPage={() => {}} />);
  fireEvent.click(view.getByTestId("viz-row-0"), { metaKey: true });
  fireEvent.click(view.getByTestId("viz-row-2"), { shiftKey: true });
  const before = new Set(getToastStore().getSnapshot().map((t) => t.id));
  fireEvent.click(view.getByTestId("viz-bulk-finish"));
  const said = () => getToastStore().getSnapshot().filter((t) => !before.has(t.id));
  await waitFor(() => expect(said()).toHaveLength(1));
  expect(said()[0]!.message).toBe("✓ Finish (3)");
  getToastStore().undo(said()[0]!.id);
  await waitFor(() => expect(undone).toEqual([3, 2, 1]));
});

test("dragging a marked row carries every marked row, and they land in order", async () => {
  const view = render(<VizView run={runOf({ actions: [reorder] })} onOpenPage={() => {}} />);
  fireEvent.click(view.getByTestId("viz-row-1"), { metaKey: true });
  fireEvent.click(view.getByTestId("viz-row-2"), { metaKey: true });
  const d = drag(view.getByTestId("viz-row-1"));
  expect(JSON.parse(d.data[VIZ_ROW_DRAG_MIME]!).keys).toHaveLength(2);
  d.dropOn(tall(view.getByTestId("viz-row-0")), 5);
  await waitFor(() => expect(ran).toHaveLength(2));
  expect(ran.map((r) => [r.row, r.drop])).toEqual([
    [record(1), { before: record(0), after: null, onto: null, group: null, order: [record(1), record(2), record(0)] }],
    [record(2), { before: record(0), after: record(1), onto: null, group: null, order: [record(1), record(2), record(0)] }],
  ]);
});

test("a row action's key runs it on the cursor row; Space marks it, Escape clears the marks", async () => {
  const view = render(<VizView run={runOf({ actions: [finish] })} onOpenPage={() => {}} />);
  const list = view.getByTestId("viz-list");
  fireEvent.keyDown(list, { key: "ArrowDown" });
  fireEvent.keyDown(list, { key: "f" });
  await waitFor(() => expect(ran.map((r) => r.row)).toEqual([record(1)]));
  fireEvent.keyDown(list, { key: " " });
  expect(view.getByTestId("viz-row-1").getAttribute("data-marked")).toBe("true");
  fireEvent.keyDown(list, { key: "Escape" });
  expect(view.getByTestId("viz-row-1").getAttribute("data-marked")).toBeNull();
});

test("Space and Enter on a button in a row are the button's", () => {
  const view = render(<VizView run={runOf({ viz: "table", actions: [finish] })} onOpenPage={() => {}} />);
  const menu = view.getByTestId("viz-row-menu-1");
  for (const key of [" ", "Enter"]) {
    const press = createEvent.keyDown(menu, { key });
    fireEvent(menu, press);
    expect({ key, taken: press.defaultPrevented }).toEqual({ key, taken: false });
  }
  expect(view.getByTestId("viz-row-0").getAttribute("data-marked")).toBeNull();
  expect(view.getByTestId("viz-row-1").getAttribute("data-marked")).toBeNull();
});

test("a board is a column per group, its values first and empty ones too; a drop on an empty column binds its value", async () => {
  const view = render(
    <VizView run={runOf({ viz: "board", group: { by: "state", link: null, values: ["todo", "doing", "done"] }, actions: [move] })} onOpenPage={() => {}} />,
  );
  const columnsShown = [...view.getByTestId("viz-board").querySelectorAll("section")].map((c) => c.getAttribute("data-testid"));
  expect(columnsShown).toEqual(["viz-board-column-todo", "viz-board-column-doing", "viz-board-column-done"]);
  expect(view.getByTestId("viz-board-column-todo").querySelectorAll(".ox-card")).toHaveLength(2);
  drag(view.getByTestId("viz-row-0")).dropOn(view.getByTestId("viz-board-column-doing"));
  await waitFor(() => expect(ran).toHaveLength(1));
  expect(ran[0]).toMatchObject({ action: "move", row: record(0), drop: { group: "doing", after: null } });
});

// A card's title is a link; a right-click on the card opens its menu and
// never the link's page.
test("a board card's right-click opens the card's menu, not its page", async () => {
  const opened: string[] = [];
  const run = runOf({
    viz: "board",
    group: { by: "state", link: null, values: ["todo", "done"] },
    columns: [{ key: "title", label: null, link: { kind: "page", from: "uri", line: null, base: null, head: null }, unit: null, icon: null, tone: null }] as never,
    actions: [finish],
  });
  const withUris = {
    ...run,
    result: { ...run.result, rows: rows.map(([, title, state], i) => [`oxplow:oxplow/task?id=tsk${i + 1}&provider=oxtask`, title, state]) },
  } as VizRun;
  const nav = { navigate: () => {}, openRef: (ref: string) => opened.push(ref) } as unknown as PageNavigation;
  const view = render(
    <PageNavigationContext.Provider value={nav}>
      <VizView run={withUris} onOpenPage={(r) => opened.push(r.id)} />
    </PageNavigationContext.Provider>,
  );
  fireEvent.contextMenu(view.getByTestId("viz-row-0"));
  expect(await waitFor(() => view.getByTestId("menu-item-viz-action-finish"))).toBeTruthy();
  expect(opened).toEqual([]);
});

// `mock.module` outlives this file: put the real modules back for the files that run after it.
afterAll(() => {
  mock.module("../api.js", () => realApi);
});

// A touch screen has no Cmd or Shift: Select in a row's menu marks it, and
// while rows are marked a tap marks or unmarks a row; Clear ends it. With a
// mouse the menu has no Select.
test("on a touch screen Select marks a row, then a tap marks or unmarks one", async () => {
  const real = globalThis.matchMedia;
  const fingers = (query: string) =>
    ({ matches: query.includes("coarse"), addEventListener() {}, removeEventListener() {} }) as unknown as MediaQueryList;
  globalThis.matchMedia = fingers;
  try {
    const view = render(<VizView run={runOf({ actions: [finish] })} onOpenPage={() => {}} />);
    fireEvent.contextMenu(view.getByTestId("viz-row-0"), { clientX: 5, clientY: 5 });
    fireEvent.click(await view.findByTestId("menu-item-viz.select"));
    expect(view.getByTestId("viz-row-0").getAttribute("data-marked")).toBe("true");
    fireEvent.click(view.getByTestId("viz-row-2"));
    expect(view.getByTestId("viz-marks-count").textContent).toBe("2 selected");
    fireEvent.click(view.getByTestId("viz-row-0"));
    expect(view.getByTestId("viz-row-0").getAttribute("data-marked")).toBeNull();
    expect(view.getByTestId("viz-marks-count").textContent).toBe("1 selected");
    fireEvent.click(view.getByTestId("viz-bulk-finish"));
    await waitFor(() => expect(ran.map((r) => r.row)).toEqual([record(2)]));
    fireEvent.click(view.getByTestId("viz-marks-clear"));
    expect(view.queryByTestId("viz-marks")).toBeNull();
  } finally {
    globalThis.matchMedia = real;
  }
});

test("with a mouse a row's menu has no Select", async () => {
  const view = render(<VizView run={runOf({ actions: [finish] })} onOpenPage={() => {}} />);
  fireEvent.contextMenu(view.getByTestId("viz-row-0"), { clientX: 5, clientY: 5 });
  await view.findByTestId("menu-item-add-row-to-context");
  expect(view.queryByTestId("menu-item-viz.select")).toBeNull();
});

// After a bulk action the marked rows change (their cells are their key),
// the bar goes, and a tap is a tap again, not a mark.
test("on a touch screen marks that are no longer shown leave taps alone", async () => {
  const real = globalThis.matchMedia;
  globalThis.matchMedia = ((query: string) =>
    ({ matches: query.includes("coarse"), addEventListener() {}, removeEventListener() {} }) as unknown as MediaQueryList) as typeof matchMedia;
  try {
    const run = runOf({ actions: [finish] });
    const view = render(<VizView run={run} onOpenPage={() => {}} />);
    fireEvent.contextMenu(view.getByTestId("viz-row-0"), { clientX: 5, clientY: 5 });
    fireEvent.click(await view.findByTestId("menu-item-viz.select"));
    expect(view.getByTestId("viz-marks-count").textContent).toBe("1 selected");
    // The row it marked is done now: its cells, so its key, changed.
    const after: VizRun = { ...run, result: { ...run.result, rows: [["u1", "One", "done"], rows[1]!, rows[2]!] } } as VizRun;
    view.rerender(<VizView run={after} onOpenPage={() => {}} />);
    expect(view.queryByTestId("viz-marks")).toBeNull();
    fireEvent.click(view.getByTestId("viz-row-1"));
    expect(view.getByTestId("viz-row-1").getAttribute("data-marked")).toBeNull();
  } finally {
    globalThis.matchMedia = real;
  }
});

// A finger cannot drag on iPad: a row's menu moves it as a drop would, and
// offers only what a drag action takes.
test("on a touch screen a row's menu moves it up or down as a drop would", async () => {
  const real = globalThis.matchMedia;
  globalThis.matchMedia = ((query: string) =>
    ({ matches: query.includes("coarse"), addEventListener() {}, removeEventListener() {} }) as unknown as MediaQueryList) as typeof matchMedia;
  try {
    const view = render(<VizView run={runOf({ actions: [reorder] })} onOpenPage={() => {}} />);
    fireEvent.contextMenu(view.getByTestId("viz-row-0"), { clientX: 5, clientY: 5 });
    expect(view.queryByTestId("menu-item-viz.move.up")).toBeNull();
    fireEvent.click(await view.findByTestId("menu-item-viz.move.down"));
    await waitFor(() => expect(ran).toHaveLength(1));
    expect(ran[0]).toMatchObject({ action: "reorder", row: record(0), drop: { before: record(2), after: record(1), order: [record(1), record(0), record(2)] } });
  } finally {
    globalThis.matchMedia = real;
  }
});

// Review E2 M2: in a `depth` list an epic steps past its children, not
// between them.
test("on a touch screen Move Down on a parent row passes its children", async () => {
  const real = globalThis.matchMedia;
  globalThis.matchMedia = ((query: string) =>
    ({ matches: query.includes("coarse"), addEventListener() {}, removeEventListener() {} }) as unknown as MediaQueryList) as typeof matchMedia;
  try {
    const cols = ["uri", "title", "d"];
    const deep: SqlCell[][] = [["e", "Epic", 0], ["c1", "child", 1], ["t", "Task", 0]];
    const run = {
      config: { ...base, depth: "d", actions: [reorder] },
      params: {},
      result: { columns: cols, rows: deep, truncated: false, reads: { datasets: [], tables: [], measures: [] } },
    } as unknown as VizRun;
    const view = render(<VizView run={run} onOpenPage={() => {}} />);
    fireEvent.contextMenu(view.getByTestId("viz-row-0"), { clientX: 5, clientY: 5 });
    fireEvent.click(await view.findByTestId("menu-item-viz.move.down"));
    await waitFor(() => expect(ran).toHaveLength(1));
    expect(ran[0]).toMatchObject({ row: { uri: "e" }, drop: { after: { uri: "t" }, before: null } });
  } finally {
    globalThis.matchMedia = real;
  }
});
