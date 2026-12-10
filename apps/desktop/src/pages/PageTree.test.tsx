import { afterEach, expect, test } from "bun:test";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";

import { PageTree, NodeRegistryContext, createNodeRegistry, useNodeFocus, type NodeRegistry } from "./PageTree.js";
import { PageActionContext, type RunPageAction } from "./useNodeActions.js";
import { fakeAction, fakePage, fakeRun, gridPage, loader, node, stackPage, switchPage, tablePage, tabsPage } from "./testing/fakeRun.js";
import type { PageRun } from "../tauri-bridge/generated/bindings.js";

afterEach(cleanup);

const nodeIds = (root: ParentNode) => [...root.querySelectorAll("[data-node]")].map((e) => e.getAttribute("data-node"));

test("every node kind draws with its id; an embed's nodes are prefixed with the embed's", () => {
  const run = stackPage();
  const { container, getByText } = render(<PageTree run={run} runId="run-1" />);
  expect(nodeIds(container)).toEqual(["stack", "intro", "items", "notes", "notes/notes", "more", "chart"]);
  // A stack's children are sections, titled.
  const intro = container.querySelector('[data-node="intro"]')!;
  expect(intro.querySelector(".ox-section-title")?.textContent).toBe("Intro");
  // Markdown is the Markdown component's.
  expect(getByText("there").tagName).toBe("STRONG");
  // The viz shows its loader's rows; the embed its own page's.
  expect(container.querySelector('[data-node="items"]')!.textContent).toContain("a");
  expect(container.querySelector('[data-node="notes/notes"]')!.textContent).toContain("inner note");
  // An empty slot draws nothing; a component with no daemon to serve it
  // says so in its place.
  expect(container.querySelector('[data-node="more"]')!.textContent).toBe("");
  expect(container.querySelector('[data-node="chart"] [data-testid="custom-component-fallback"]')).not.toBeNull();
});

// The daemon runs nothing of a page whose needs are unmet, so the page says
// what it needs where its body would be. A part mounted on another page has
// nothing to say there.
test("a page whose needs are unmet says what it needs; one embedded in another page draws nothing", () => {
  const unmet = { needs: ["model:oxplow/task_record"], message: "Needs a task store." };
  const inactive: PageRun = { ...stackPage(), inactive: unmet };
  const own = render(<PageTree run={inactive} runId="run-1" />);
  expect(own.getByTestId("page-inactive").textContent).toBe("Needs a task store.");
  expect(nodeIds(own.container)).toEqual([]);
  cleanup();
  const embedded = render(<PageTree run={inactive} runId="run-1" prefix="notes/" />);
  expect(embedded.container.textContent).toBe("");
});

// A section's `description` is the ⓘ after its heading: the sentence is
// its hover and its accessible name, and the page stays quiet.
test("a section's description is a ⓘ after its heading with the text as its hover", () => {
  const page = fakePage(
    node.stack("s", [
      node.viz("items", "items", { columns: [{ key: "id" }] }, { title: "Items", description: "What is there." }),
      node.viz("more", "items", { columns: [{ key: "id" }] }, { title: "More" }),
    ]),
  );
  const run = fakeRun(page, { loaders: { items: loader(["id"], [["a"]]) } });
  const { container } = render(<PageTree run={run} runId="run-1" />);
  const help = container.querySelector('[data-node="items"] [data-testid="section-help"]')!;
  expect(help.getAttribute("title")).toBe("What is there.");
  expect(help.getAttribute("aria-label")).toBe("What is there.");
  expect(help.closest(".ox-section-head")).not.toBeNull();
  expect(container.querySelector('[data-node="more"] [data-testid="section-help"]')).toBeNull();
});

test("a switch draws only the child the server put in view", () => {
  const list = render(<PageTree run={switchPage("list")} runId="run-1" />);
  expect(nodeIds(list.container)).toEqual(["modes", "list"]);
  cleanup();
  const board = render(<PageTree run={switchPage("board")} runId="run-1" />);
  expect(nodeIds(board.container)).toEqual(["modes", "board"]);
});

test("a switch inside the page's body draws its children as tabs; a tab sets the switch's param", () => {
  const set: [string, unknown][] = [];
  const { getByRole, getAllByRole, container } = render(<PageTree run={tabsPage("board")} runId="run-1" onSetParam={(n, v) => set.push([n, v])} />);
  const tabs = getAllByRole("tab");
  expect(tabs.map((t) => t.textContent)).toEqual(["List", "Board"]);
  expect(tabs.map((t) => t.getAttribute("aria-selected"))).toEqual(["false", "true"]);
  expect(getByRole("tabpanel").getAttribute("aria-labelledby")).toBe(tabs[1]!.id);
  expect(nodeIds(container)).toEqual(["body", "intro", "modes", "board"]);
  fireEvent.click(tabs[0]!);
  expect(set).toEqual([["mode", "list"]]);
  // The arrows move to the next and previous tab, and wrap.
  fireEvent.keyDown(tabs[1]!, { key: "ArrowRight" });
  fireEvent.keyDown(tabs[1]!, { key: "ArrowLeft" });
  expect(set).toEqual([["mode", "list"], ["mode", "list"], ["mode", "list"]]);
  // The one in view is clicked again: nothing changes.
  fireEvent.click(tabs[1]!);
  expect(set.length).toBe(3);
});

test("a switch that is the page's view draws no tabs: the rail lists its sections", () => {
  const { queryByRole } = render(<PageTree run={switchPage("list")} runId="run-1" onSetParam={() => {}} />);
  expect(queryByRole("tablist")).toBeNull();
});

test("a grid's children are tiles at their size; a failed loader says why in its tile", () => {
  const { container } = render(<PageTree run={gridPage()} runId="run-1" />);
  expect(nodeIds(container)).toEqual(["tiles", "count", "broken"]);
  const broken = container.querySelector('[data-node="broken"]')!;
  expect(broken.closest(".ox-tile-slot")!.className).toContain("ox-tile-wide");
  expect(broken.querySelector(".ox-tile-title")?.textContent).toBe("Broken");
  expect(broken.querySelector(".ox-error")?.textContent).toContain("no such table: v_nope");
  expect(container.querySelector('[data-node="count"]')!.textContent).toContain("3");
});

test("a node the server couldn't run shows its error inline", () => {
  const run = stackPage();
  const tree = { ...run.tree, children: run.tree.children.map((c) => (c.id === "notes" ? { ...c, embed: null, error: "page acme/notes is gone" } : c)) };
  const { container } = render(<PageTree run={{ ...run, tree }} runId="run-1" />);
  expect(container.querySelector('[data-node="notes"] .ox-error')?.textContent).toContain("page acme/notes is gone");
});

function recorder() {
  const calls: unknown[][] = [];
  const press: RunPageAction = async (...args) => {
    calls.push(args);
    return { result: null, command_run_id: null, event_id: null, inverse: null } as never;
  };
  return { calls, press };
}

test("a row action runs on the open run, naming the node and the row", async () => {
  const { calls, press } = recorder();
  const run = tablePage({ rowActions: [fakeAction({ id: "finish", label: "Finish", row: true })] });
  const { getByTestId } = render(
    <PageActionContext.Provider value={press}>
      <PageTree run={run} runId="run-1" />
    </PageActionContext.Provider>,
  );
  fireEvent.click(getByTestId("viz-row-menu-1"));
  fireEvent.click(getByTestId("menu-item-viz-action-finish"));
  await waitFor(() => expect(calls).toEqual([["run-1", "items", "finish", { id: "b", title: "Beta" }, null, null, null, false]]));
});

test("an embedded node's action names it by its path", async () => {
  const { calls, press } = recorder();
  const inner = fakeRun(
    fakePage(node.viz("notes", "notes", { columns: [{ key: "note" }], actions: [fakeAction({ id: "drop", row: true })] }), { id: "acme/notes" }),
    { loaders: { notes: loader(["note"], [["n1"]]) } },
  );
  const run = fakeRun(fakePage(node.stack("s", [node.embed("side", "acme/notes")])), { embeds: { side: inner } });
  const { getByTestId } = render(
    <PageActionContext.Provider value={press}>
      <PageTree run={run} runId="run-1" />
    </PageActionContext.Provider>,
  );
  fireEvent.click(getByTestId("viz-row-menu-0"));
  fireEvent.click(getByTestId("menu-item-viz-action-drop"));
  await waitFor(() => expect(calls).toEqual([["run-1", "side/notes", "drop", { note: "n1" }, null, null, null, false]]));
});

function Focused({ run, registry, focus, ms }: { run: PageRun; registry: NodeRegistry; focus: string | null; ms?: number }) {
  useNodeFocus(registry, focus, ms);
  return (
    <NodeRegistryContext.Provider value={registry}>
      <PageTree run={run} runId="run-1" />
    </NodeRegistryContext.Provider>
  );
}

test("`#node=<id>` scrolls to the node and marks it a moment", async () => {
  const scrolled: string[] = [];
  // An own property on HTMLElement's prototype, taken away after: the real
  // one (Element's) shows through again.
  const proto = HTMLElement.prototype as unknown as { scrollIntoView: (o?: unknown) => void };
  const owned = Object.getOwnPropertyDescriptor(proto, "scrollIntoView");
  proto.scrollIntoView = function (this: HTMLElement) {
    scrolled.push(this.getAttribute("data-node") ?? "");
  };
  try {
    const registry = createNodeRegistry();
    const { container } = render(<Focused run={stackPage()} registry={registry} focus="notes/notes" ms={40} />);
    const el = container.querySelector<HTMLElement>('[data-node="notes/notes"]')!;
    expect(scrolled).toEqual(["notes/notes"]);
    expect(el.getAttribute("data-focused")).toBe("true");
    await act(() => new Promise((r) => setTimeout(r, 80)));
    expect(el.hasAttribute("data-focused")).toBe(false);
  } finally {
    if (owned) Object.defineProperty(proto, "scrollIntoView", owned);
    else delete (proto as { scrollIntoView?: unknown }).scrollIntoView;
  }
});

test("a focus on a node not drawn yet lands once it registers", () => {
  const registry = createNodeRegistry();
  const scrolled: string[] = [];
  function Late() {
    useNodeFocus(registry, "late");
    return null;
  }
  render(<Late />);
  const el = document.createElement("div");
  el.scrollIntoView = () => scrolled.push("late");
  registry.register("late", el);
  expect(scrolled).toEqual(["late"]);
  expect(el.getAttribute("data-focused")).toBe("true");
  // Registering again (a re-render) doesn't land again.
  registry.register("late", el);
  expect(scrolled).toEqual(["late"]);
});

// A page keeps one shape whatever its data holds: every titled section
// stays, an empty one over its viz's own `empty` line, an empty embedded
// page the same under its title. Nothing folds into a closing line.
test("a stack keeps its empty titled sections and embeds, each over its own empty line", () => {
  const empty = fakeRun(
    fakePage(node.viz("rows", "rows", { columns: [{ key: "id" }], empty: "No reaction failed." }), { id: "acme/reactions", title: "Failed reactions" }),
    { loaders: { rows: loader(["id"], []) } },
  );
  const page = fakePage(
    node.stack("stack", [
      node.viz("full", "full", { columns: [{ key: "id" }] }, { title: "Full" }),
      node.viz("none", "none", { columns: [{ key: "id" }], empty: "No notices." }, { title: "Notices" }),
      node.embed("reactions", "acme/reactions", { title: "Failed reactions" }),
      node.viz("add", "none", { columns: [{ key: "id" }], actions: [fakeAction({ id: "add" })] }, { title: "With Add" }),
    ]),
  );
  const run = fakeRun(page, { loaders: { full: loader(["id"], [["a"]]), none: loader(["id"], []) }, embeds: { reactions: empty } });
  const { container, queryByTestId, getAllByTestId } = render(<PageTree run={run} runId="run-1" />);
  expect(nodeIds(container)).toEqual(["stack", "full", "none", "reactions", "reactions/rows", "add"]);
  expect(queryByTestId("page-nothing-found")).toBeNull();
  expect(getAllByTestId("viz-empty").map((e) => e.textContent)).toEqual(["No notices.", "No reaction failed.", "No rows."]);
});

test("a page a slot mounted is a section titled by that page", () => {
  const run = stackPage();
  const mounted = fakeRun(
    fakePage(node.viz("review", "review", { columns: [{ key: "note" }] }), { id: "beta/review", title: "Change Analysis" }),
    { loaders: { review: loader(["note"], [["look here"]]) } },
  );
  const tree = {
    ...run.tree,
    children: run.tree.children.map((c) =>
      c.id === "more" ? { ...c, children: [{ id: "beta.review", children: [], embed: mounted, error: null }] } : c,
    ),
  };
  const { container } = render(<PageTree run={{ ...run, tree } as PageRun} runId="run-1" />);
  const slot = container.querySelector('[data-node="beta.review"]')!;
  expect(slot.querySelector(".ox-section-title")?.textContent).toBe("Change Analysis");
  expect(slot.textContent).toContain("look here");
});

test("a page a slot mounted with nothing to show keeps its section, over its own empty line", () => {
  const run = stackPage();
  const mounted = fakeRun(
    fakePage(node.viz("review", "review", { columns: [{ key: "note" }] }), { id: "beta/review", title: "Change Analysis" }),
    { loaders: { review: loader(["note"], []) } },
  );
  const tree = {
    ...run.tree,
    children: run.tree.children.map((c) =>
      c.id === "more" ? { ...c, children: [{ id: "beta.review", children: [], embed: mounted, error: null }] } : c,
    ),
  };
  const { container } = render(<PageTree run={{ ...run, tree } as PageRun} runId="run-1" />);
  const slot = container.querySelector('[data-node="beta.review"]');
  expect(slot?.querySelector(".ox-section-title")?.textContent).toBe("Change Analysis");
  expect(slot?.querySelector('[data-testid="viz-empty"]')?.textContent).toBe("No rows.");
});

test("an embedded page's own actions are buttons above it, pressed naming the embed's node", async () => {
  const { calls, press } = recorder();
  const inner = fakeRun(
    fakePage(node.viz("notes", "notes", { columns: [{ key: "note" }] }), {
      id: "acme/notes",
      title: "Notes",
      actions: [fakeAction({ id: "tidy", label: "Tidy" })],
    }),
    { loaders: { notes: loader(["note"], [["n"]]) } },
  );
  const host = fakeRun(fakePage(node.stack("s", [node.embed("notes", "acme/notes")])), { embeds: { notes: inner } });
  const { getByTestId } = render(
    <PageActionContext.Provider value={press}>
      <PageTree run={host} runId="run-1" />
    </PageActionContext.Provider>,
  );
  fireEvent.click(getByTestId("viz-action-tidy"));
  await waitFor(() => expect(calls).toEqual([["run-1", "notes", "tidy", null, null, null, null, false]]));
});

// A section's title says what it is; `hide_title` only keeps it from being
// drawn: the heading stays in the page, visually hidden.
test("a hidden-title section keeps its heading in the page, visually hidden", () => {
  const page = fakePage(
    node.stack("stack", [
      node.viz("facts", "items", { columns: [{ key: "id" }] }, { title: "Facts", hideTitle: true }),
      node.viz("more", "items", { columns: [{ key: "id" }] }, { title: "More" }),
    ]),
  );
  const run = fakeRun(page, { loaders: { items: loader(["id"], [["a"]]) } });
  const { container } = render(<PageTree run={run} runId="run-1" />);
  const facts = container.querySelector('[data-node="facts"] section.ox-section')!;
  const heading = facts.querySelector("h2.ox-section-title")!;
  expect(heading.textContent).toBe("Facts");
  expect(heading.className).toContain("ox-sr-only");
  expect(facts.querySelector(".ox-section-head")!.className).toContain("ox-sr-only");
  const more = container.querySelector('[data-node="more"] h2.ox-section-title')!;
  expect(more.className).not.toContain("ox-sr-only");
});

// A callout draws its title, the one Contents lists, and its icon if it has
// one; `hide_title` still keeps a banner's off the page.
test("a callout section shows its title and icon, and hide_title still hides it", () => {
  const page = fakePage(
    node.stack("stack", [
      node.viz("facts", "items", { columns: [{ key: "id" }] }, { title: "Facts", callout: true, icon: "git-branch" }),
      node.viz("banner", "items", { columns: [{ key: "id" }] }, { title: "Banner", callout: true, hideTitle: true }),
    ]),
  );
  const run = fakeRun(page, { loaders: { items: loader(["id"], [["a"]]) } });
  const { container } = render(<PageTree run={run} runId="run-1" />);
  const section = container.querySelector('[data-node="facts"] section.ox-section')!;
  expect(section.getAttribute("data-callout")).toBe("true");
  const heading = section.querySelector("h2.ox-section-title")!;
  expect(heading.textContent).toBe("Facts");
  expect(heading.className).not.toContain("ox-sr-only");
  expect(heading.querySelector("svg")).not.toBeNull();
  const banner = container.querySelector('[data-node="banner"] h2.ox-section-title')!;
  expect(banner.className).toContain("ox-sr-only");
});

// A collapsible section folds at its own heading; its link is the arrow
// beside it, and the heading is not the link.
test("a collapsible section folds at its heading and its link is an arrow beside it", () => {
  const page = fakePage(node.stack("stack", [node.viz("list", "items", { columns: [{ key: "id" }] }, { title: "List", collapsible: true, link: "acme/history" })]));
  const run = fakeRun(page, { loaders: { items: loader(["id"], [["a"]]) } });
  const { container } = render(<PageTree run={run} runId="run-1" />);
  const section = container.querySelector('[data-node="list"] section.ox-section')!;
  const toggle = section.querySelector<HTMLButtonElement>("button.ox-section-toggle")!;
  expect(toggle.getAttribute("aria-expanded")).toBe("true");
  expect(section.querySelector('[aria-label="Open List"]')).not.toBeNull();
  expect(section.textContent).toContain("a");
  fireEvent.click(toggle);
  expect(section.getAttribute("data-collapsed")).toBe("true");
  expect(section.querySelector('[data-testid="viz-detail"], table, ul')).toBeNull();
});

// A `collapsed` section starts folded: its heading opens it.
test("a collapsed section starts folded and its heading opens it", () => {
  const page = fakePage(node.stack("stack", [node.viz("list", "items", { columns: [{ key: "id" }] }, { title: "Advanced", collapsed: true })]));
  const run = fakeRun(page, { loaders: { items: loader(["id"], [["a"]]) } });
  const { container } = render(<PageTree run={run} runId="run-1" />);
  const section = container.querySelector('[data-node="list"] section.ox-section')!;
  const toggle = section.querySelector<HTMLButtonElement>("button.ox-section-toggle")!;
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(toggle);
  expect(toggle.getAttribute("aria-expanded")).toBe("true");
  expect(section.textContent).toContain("a");
});

// A button on a fact's line sits with what it acts on, not with the rest
// under the section; a button with no fact stays where buttons go.
test("a detail's action with a fact is drawn on that fact's line", () => {
  const page = fakePage(
    node.viz(
      "facts",
      "items",
      {
        viz: "detail",
        columns: [{ key: "upstream" }, { key: "base" }] as never,
        actions: [
          fakeAction({ id: "push", label: "Push", oneRow: true, fact: "upstream" }),
          fakeAction({ id: "merge", label: "Merge", oneRow: true, fact: "base" }),
          fakeAction({ id: "other", label: "Other", oneRow: true }),
        ],
      },
      { title: "Facts" },
    ),
  );
  const run = fakeRun(page, { loaders: { items: loader(["upstream", "base"], [["u", "b"]]) } });
  const { container, getByTestId } = render(<PageTree run={run} runId="run-1" />);
  const lines = [...container.querySelectorAll(".ox-fact")];
  expect(lines).toHaveLength(2);
  expect(lines[0]!.contains(getByTestId("viz-action-push"))).toBe(true);
  expect(lines[1]!.contains(getByTestId("viz-action-merge"))).toBe(true);
  expect(getByTestId("viz-part-actions").contains(getByTestId("viz-action-other"))).toBe(true);
  expect(getByTestId("viz-part-actions").contains(getByTestId("viz-action-push"))).toBe(false);
});

// A callout whose name depends on what it shows: the row says, and with no
// row the file's title stands.
test("a section's title_from names it from its row", () => {
  const page = fakePage(
    node.stack("stack", [
      node.viz("named", "items", { viz: "detail", columns: [{ key: "id" }] as never }, { title: "Fallback", titleFrom: "heading" }),
      node.viz("none", "empty", { viz: "detail", columns: [{ key: "id" }] as never }, { title: "Fallback", titleFrom: "heading" }),
    ]),
  );
  const run = fakeRun(page, { loaders: { items: loader(["id", "heading"], [["a", "Worktree"]]), empty: loader(["id", "heading"], []) } });
  const { container } = render(<PageTree run={run} runId="run-1" />);
  expect(container.querySelector('[data-node="named"] .ox-section-title')!.textContent).toBe("Worktree");
  expect(container.querySelector('[data-node="none"] .ox-section-title')!.textContent).toBe("Fallback");
});

// "Show as" is a chartable table's, and the page's own: a table of an
// embedded page (a dashboard tile, an Alerts section) is that page's, and a
// table of records (a log, a list of problems) has nothing to chart.
test("show as is offered on the page's own chartable tables only", () => {
  const inner = fakeRun(
    fakePage(node.viz("notes", "notes", { columns: [{ key: "note" }], chartable: true }), { id: "acme/notes" }),
    { loaders: { notes: loader(["note"], [["n1"]]) } },
  );
  const run = fakeRun(
    fakePage(node.stack("s", [
      node.viz("items", "items", { columns: [{ key: "id" }], chartable: true }),
      node.viz("log", "items", { columns: [{ key: "id" }] }),
      node.embed("side", "acme/notes"),
    ])),
    { loaders: { items: loader(["id"], [["a"]]) }, embeds: { side: inner } },
  );
  const { queryByTestId } = render(<PageTree run={run} runId="run-1" showAs={{ given: {} }} />);
  expect(queryByTestId("show-as-items")).not.toBeNull();
  expect(queryByTestId("show-as-log")).toBeNull();
  expect(queryByTestId("show-as-notes")).toBeNull();
  expect(queryByTestId("show-as-side/notes")).toBeNull();
});
