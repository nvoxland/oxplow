import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render } from "@testing-library/react";

import { fakeViz } from "../pages/testing/fakeRun.js";
import type { SqlCell, VizRun } from "../tauri-bridge/generated/bindings.js";

const { VizView } = await import("./VizView.js");

afterEach(cleanup);

const columns = ["t", "b", "anchor_path", "anchor_from", "anchor_to", "anchor_state"];
const rows: SqlCell[][] = [
  ["Enter the bus", "It **starts** here.", "src/bus.rs", 10, 20, "current"],
  ["Validate", "Then it checks.", "src/bus.rs", 30, 42, "changed"],
  ["Gone", null, null, null, null, "missing"],
];
const run = (walkthrough: Record<string, unknown>, params: Record<string, SqlCell> = {}): VizRun => ({
  config: { ...fakeViz(), viz: "walkthrough", walkthrough: { title: "t", body: "b", ...walkthrough } as never },
  params,
  result: { columns, rows, truncated: false },
});

test("a walkthrough opens on its first step: its title, its text and the code it points at", () => {
  const { getByTestId, getAllByTestId } = render(<VizView run={run({})} onOpenPage={() => {}} />);
  expect(getAllByTestId("viz-walkthrough-step").map((s) => s.textContent)).toEqual(["Enter the bus", "Validate", "Gone"]);
  expect(getByTestId("viz-walkthrough-title").textContent).toBe("Enter the bus");
  expect(getByTestId("viz-walkthrough-body").textContent).toContain("starts");
  const code = getByTestId("viz-walkthrough-code");
  expect(code.getAttribute("data-path")).toBe("src/bus.rs");
  expect(code.getAttribute("data-lines")).toBe("10-20");
  expect(getByTestId("viz-walkthrough-where").textContent).toContain("Step 1 of 3");
});

test("Next, Previous and the arrow keys move between steps; a changed or missing anchor says so", () => {
  const { getByTestId, getByRole, queryByTestId } = render(<VizView run={run({})} onOpenPage={() => {}} />);
  fireEvent.click(getByRole("button", { name: "Next" }));
  expect(getByTestId("viz-walkthrough-title").textContent).toBe("Validate");
  expect(getByTestId("viz-walkthrough-state").textContent).toContain("changed since this step was written");
  fireEvent.keyDown(getByTestId("viz-walkthrough"), { key: "ArrowRight" });
  expect(getByTestId("viz-walkthrough-title").textContent).toBe("Gone");
  expect(getByTestId("viz-walkthrough-state").textContent).toContain("isn't in this stream");
  expect(queryByTestId("viz-walkthrough-code")).toBeNull();
  fireEvent.keyDown(getByTestId("viz-walkthrough"), { key: "ArrowLeft" });
  fireEvent.click(getByRole("button", { name: "Previous" }));
  expect(getByTestId("viz-walkthrough-title").textContent).toBe("Enter the bus");
  expect((getByRole("button", { name: "Previous" }) as HTMLButtonElement).disabled).toBe(true);
});

test("with a `step` param the step shown is the param's, and moving sets it", () => {
  const set: [string, unknown][] = [];
  const r = run({ step: "at" }, { at: "1" });
  const { getByTestId, getByRole } = render(<VizView run={r} onOpenPage={() => {}} onSetParam={(n, v) => set.push([n, v])} />);
  expect(getByTestId("viz-walkthrough-title").textContent).toBe("Validate");
  fireEvent.click(getByRole("button", { name: "Next" }));
  expect(set).toEqual([["at", "2"]]);
});

test("clicking a step in the list opens it", () => {
  const { getAllByTestId, getByTestId } = render(<VizView run={run({})} onOpenPage={() => {}} />);
  fireEvent.click(getAllByTestId("viz-walkthrough-step")[1]!);
  expect(getByTestId("viz-walkthrough-title").textContent).toBe("Validate");
});

const markRows: SqlCell[][] = [
  ["agent", "2026-11-01T10:00:00Z", "2026-11-01T10:05:00Z", "a", 1],
  ["agent", "2026-11-01T10:06:00Z", "2026-11-01T10:07:00Z", "b", 2],
  ["agent", "2026-11-01T10:08:00Z", "2026-11-01T10:09:00Z", "c", null],
];
const spansRun = (params: Record<string, SqlCell>): VizRun => ({
  config: {
    ...fakeViz(),
    viz: "spans",
    spans: { start: "s", end: "e", label: "l", lane: "lane", id: null, parent: null, tone: null, uri: null, select_range: null } as never,
    columns: [{ key: "step", select: "step" }] as never,
  },
  params,
  result: { columns: ["lane", "s", "e", "l", "step"], rows: markRows, truncated: false },
});

test("another node's marks of the current step are selected, and a click on a mark moves the step", () => {
  const set: [string, unknown][] = [];
  const { container } = render(<VizView run={spansRun({ step: "1" })} onOpenPage={() => {}} onSetParam={(n, v) => set.push([n, v])} />);
  const marks = [...container.querySelectorAll('[data-testid="viz-spans-mark"]')];
  expect(marks.map((m) => m.getAttribute("aria-selected"))).toEqual(["true", "false", "false"]);
  fireEvent.click(marks[1]!);
  expect(set).toEqual([["step", 2]]);
});

test("a mark whose select value is null picks nothing: the walk keeps its step", () => {
  const set: [string, unknown][] = [];
  const { container } = render(<VizView run={spansRun({ step: "2" })} onOpenPage={() => {}} onSetParam={(n, v) => set.push([n, v])} />);
  const marks = [...container.querySelectorAll('[data-testid="viz-spans-mark"]')];
  fireEvent.click(marks[2]!);
  expect(set).toEqual([]);
});

// The param answers after a re-run: a second press before then goes on from
// the step the first asked for, not from the one still shown.
test("two arrow presses before the re-run answers go two steps", () => {
  const set: [string, unknown][] = [];
  const { getByTestId } = render(<VizView run={run({ step: "at" }, { at: "0" })} onOpenPage={() => {}} onSetParam={(n, v) => set.push([n, v])} />);
  fireEvent.keyDown(getByTestId("viz-walkthrough"), { key: "ArrowRight" });
  fireEvent.keyDown(getByTestId("viz-walkthrough"), { key: "ArrowRight" });
  expect(set).toEqual([["at", "1"], ["at", "2"]]);
});
