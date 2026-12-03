import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render, within } from "@testing-library/react";
import { useState } from "react";

import { TabVisibleContext } from "../tabs/TabVisible.js";
import { PageTree } from "./PageTree.js";
import { decl, fakePage, fakeRun, loader, node } from "./testing/fakeRun.js";
import type { PageRun } from "../tauri-bridge/generated/bindings.js";

afterEach(cleanup);

// Every titled section of a page that has more than one can fill the tab:
// the other nodes are hidden (never unmounted: no state is lost), a bar says
// so, and Escape, Back to the page or the button again returns.

const items = (id: string, o = {}, cfg = {}) => node.viz(id, "items", { columns: [{ key: "id" }], ...cfg }, o);
const run = (): PageRun =>
  fakeRun(fakePage(node.stack("s", [items("a", { title: "Alpha" }), items("b", { title: "Beta" }), items("c", { title: "Gamma" })]), { loaders: [decl("items")] }), {
    loaders: { items: loader(["id"], [["row1"]]) },
  });

function Host({ run: r, start = null, onSetParam }: { run: PageRun; start?: string | null; onSetParam?: (n: string, v: unknown) => void }) {
  const [expanded, setExpanded] = useState<string | null>(start);
  return <PageTree run={r} runId="run-1" expanded={expanded} onExpand={setExpanded} onSetParam={onSetParam as never} />;
}

const state = (root: ParentNode, id: string) => root.querySelector(`[data-node="${id}"]`)!.getAttribute("data-expand");
const hiddenStyle = (root: ParentNode, id: string) => (root.querySelector(`[data-node="${id}"]`) as HTMLElement).style.display;

test("each titled section has an Expand button named for it; none without onExpand, none compact", () => {
  const view = render(<Host run={run()} />);
  expect(["Alpha", "Beta", "Gamma"].map((t) => !!view.queryByLabelText(`Expand ${t}`))).toEqual([true, true, true]);
  cleanup();
  expect(render(<PageTree run={run()} runId="run-1" />).queryByTestId("section-expand")).toBeNull();
  cleanup();
  expect(render(<PageTree run={run()} runId="run-1" expanded={null} onExpand={() => {}} compact />).queryByTestId("section-expand")).toBeNull();
});

test("a page with one titled section has no Expand button", () => {
  const one = fakeRun(fakePage(node.stack("s", [items("a", { title: "Alpha" }), items("b")]), { loaders: [decl("items")] }), { loaders: { items: loader(["id"], [["x"]]) } });
  expect(render(<Host run={one} />).queryByTestId("section-expand")).toBeNull();
});

test("expanding hides the other sections and says so; nothing is unmounted", () => {
  const view = render(<Host run={run()} />);
  const table = view.container.querySelector('[data-node="b"] [data-testid^="viz"]')!;
  expect(table).not.toBeNull();
  fireEvent.click(view.getByLabelText("Expand Beta"));
  expect(state(view.container, "b")).toBe("self");
  expect(hiddenStyle(view.container, "a")).toBe("none");
  expect(hiddenStyle(view.container, "c")).toBe("none");
  expect(hiddenStyle(view.container, "b")).toBe("");
  expect(view.getByTestId("section-expand-bar").textContent).toContain("Showing one section of this page");
  expect(view.getByTestId("section-expand-back").textContent).toContain("Back to the page");
  // The same DOM node: hidden, not moved.
  expect(view.container.querySelector('[data-node="b"] [data-testid^="viz"]')).toBe(table);
  const button = within(view.container.querySelector('[data-node="b"]') as HTMLElement).getByTestId("section-expand");
  expect(button.getAttribute("aria-label")).toBe("Back to the page");
  expect(button.getAttribute("aria-pressed")).toBe("true");
});

test("Back to the page, the button again and Escape return", () => {
  const view = render(<Host run={run()} start="b" />);
  expect(state(view.container, "b")).toBe("self");
  fireEvent.click(view.getByTestId("section-expand-back"));
  expect(view.container.querySelector("[data-expand]")).toBeNull();
  expect(view.queryByTestId("section-expand-bar")).toBeNull();
  fireEvent.click(view.getByLabelText("Expand Beta"));
  fireEvent.click(view.getByLabelText("Back to the page", { selector: '[data-testid="section-expand"]' }));
  expect(view.queryByTestId("section-expand-bar")).toBeNull();
  fireEvent.click(view.getByLabelText("Expand Alpha"));
  fireEvent.keyDown(window, { key: "Escape" });
  expect(view.queryByTestId("section-expand-bar")).toBeNull();
});

test("Escape closes a layer above it first: a menu, a dialog, a field that took the key", () => {
  const view = render(<Host run={run()} start="b" />);
  const menu = document.createElement("div");
  menu.setAttribute("data-oxplow-menu", "");
  document.body.appendChild(menu);
  fireEvent.keyDown(window, { key: "Escape" });
  expect(view.queryByTestId("section-expand-bar")).not.toBeNull();
  menu.remove();
  const dialog = document.createElement("div");
  dialog.setAttribute("role", "dialog");
  document.body.appendChild(dialog);
  fireEvent.keyDown(window, { key: "Escape" });
  expect(view.queryByTestId("section-expand-bar")).not.toBeNull();
  dialog.remove();
  const input = document.createElement("input");
  document.body.appendChild(input);
  fireEvent.keyDown(input, { key: "Escape" });
  expect(view.queryByTestId("section-expand-bar")).not.toBeNull();
  input.remove();
  const event = new KeyboardEvent("keydown", { key: "Escape", cancelable: true, bubbles: true });
  event.preventDefault();
  window.dispatchEvent(event);
  expect(view.queryByTestId("section-expand-bar")).not.toBeNull();
  fireEvent.keyDown(window, { key: "Escape" });
  expect(view.queryByTestId("section-expand-bar")).toBeNull();
});

test("a chart's listbox is no open layer: Escape still returns", () => {
  const view = render(<Host run={run()} start="b" />);
  const chart = document.createElement("div");
  chart.setAttribute("role", "listbox");
  document.body.appendChild(chart);
  fireEvent.keyDown(window, { key: "Escape" });
  chart.remove();
  expect(view.queryByTestId("section-expand-bar")).toBeNull();
});

test("a menu or dialog in a hidden tab is no open layer", () => {
  const view = render(<Host run={run()} start="b" />);
  const hidden = document.createElement("div");
  hidden.style.display = "none";
  const menu = document.createElement("div");
  menu.setAttribute("data-oxplow-menu", "");
  hidden.appendChild(menu);
  document.body.appendChild(hidden);
  fireEvent.keyDown(window, { key: "Escape" });
  hidden.remove();
  expect(view.queryByTestId("section-expand-bar")).toBeNull();
});

test("Escape is ignored while the tab holding the page is hidden", () => {
  const hiddenTab = render(
    <TabVisibleContext.Provider value={false}>
      <Host run={run()} start="b" />
    </TabVisibleContext.Provider>,
  );
  fireEvent.keyDown(window, { key: "Escape" });
  expect(hiddenTab.queryByTestId("section-expand-bar")).not.toBeNull();
  hiddenTab.rerender(
    <TabVisibleContext.Provider value={true}>
      <Host run={run()} start="b" />
    </TabVisibleContext.Provider>,
  );
  fireEvent.keyDown(window, { key: "Escape" });
  expect(hiddenTab.queryByTestId("section-expand-bar")).toBeNull();
});

test("focus goes to Back to the page when expanded, and to the Expand button when it returns", () => {
  const view = render(<Host run={run()} />);
  fireEvent.click(view.getByLabelText("Expand Beta"));
  expect(document.activeElement).toBe(view.getByTestId("section-expand-back"));
  fireEvent.click(view.getByTestId("section-expand-back"));
  expect(document.activeElement).toBe(view.getByLabelText("Expand Beta"));
});

test("nothing is remounted: a component keeps its frame element through a round trip", () => {
  const page = fakePage(node.stack("s", [node.component("c1", "acme:c", { title: "Counter" }), items("b", { title: "Beta" })]), { loaders: [decl("items")] });
  const r = fakeRun(page, { loaders: { items: loader(["id"], [["x"]]) } });
  const view = render(<Host run={r} />);
  const frame = () => view.container.querySelector('[data-node="c1"] [data-testid="custom-component-fallback"]');
  const before = frame();
  expect(before).not.toBeNull();
  fireEvent.click(view.getByLabelText("Expand Counter"));
  expect(frame()).toBe(before);
  fireEvent.click(view.getByTestId("section-expand-back"));
  expect(frame()).toBe(before);
});

test("a pick in the expanded section still sets the page's params", () => {
  const sets: [string, unknown][] = [];
  const picks = fakeRun(
    fakePage(node.stack("s", [items("a", { title: "Alpha" }, { columns: [{ key: "id", select: "item" }] }), items("b", { title: "Beta" })]), { loaders: [decl("items")] }),
    { loaders: { items: loader(["id"], [["row1"]]) } },
  );
  const view = render(<Host run={picks} start="a" onSetParam={(n, v) => sets.push([n, v])} />);
  fireEvent.click(within(view.container.querySelector('[data-node="a"]') as HTMLElement).getByTestId("viz-row-0"));
  expect(sets.map(([n, v]) => [n, v])).toEqual([["item", "row1"]]);
});

test("a nested section expands inside its parent: the parent's heading and the sections beside it hide", () => {
  const nested = fakeRun(
    fakePage(
      node.stack("s", [
        node.stack("outer", [items("in1", { title: "In1" }), items("in2", { title: "In2" })], { title: "Outer" }),
        items("c", { title: "Gamma" }),
      ]),
      { loaders: [decl("items")] },
    ),
    { loaders: { items: loader(["id"], [["x"]]) } },
  );
  const view = render(<Host run={nested} />);
  fireEvent.click(view.getByLabelText("Expand In1"));
  expect(state(view.container, "outer")).toBe("ancestor");
  expect(state(view.container, "in1")).toBe("self");
  expect(state(view.container, "in2")).toBe("hidden");
  expect(hiddenStyle(view.container, "in2")).toBe("none");
  expect(hiddenStyle(view.container, "c")).toBe("none");
  expect(hiddenStyle(view.container, "outer")).toBe("");
});

test("a nested section under a collapsed parent still shows when it is the expanded one", () => {
  const nested = fakeRun(
    fakePage(
      node.stack("s", [
        items("a", { title: "Alpha" }),
        node.stack("group", [items("inner", { title: "Inner" }), items("other", { title: "Other" })], { title: "Group", collapsed: true }),
      ]),
      { loaders: [decl("items")] },
    ),
    { loaders: { items: loader(["id"], [["row1"]]) } },
  );
  const view = render(<Host run={nested} start="inner" />);
  expect(state(view.container, "inner")).toBe("self");
  expect(view.container.querySelector('[data-section="group"]')!.getAttribute("data-collapsed")).toBeNull();
  expect(view.container.querySelector('[data-node="inner"] table, [data-node="inner"] [data-testid^="viz"]')).not.toBeNull();
});
