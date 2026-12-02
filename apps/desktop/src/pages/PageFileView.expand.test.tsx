import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

import { PageNavigationContext, type PageNavigation } from "../tabs/PageNavigationContext.js";
import { extPageRef, viewParamsOf } from "../tabs/pageRefs.js";
import type { Page, PageParam, SqlCell } from "../tauri-bridge/generated/bindings.js";
import { PageFileView } from "./PageFileView.js";
import { decl, fakePage, fakePageRuns, fakeRun, loader, node } from "./testing/fakeRun.js";

afterEach(cleanup);

// The expanded section is the tab's `#expand=<id>`: a link opens a section
// expanded, expanding is a step of the tab's history, and a filter set
// inside the expanded section keeps it.

const param = (name: string, role: PageParam["role"], over: Partial<PageParam> = {}): PageParam =>
  ({ name, label: null, default: null, options: [], type: "text", role, presets: [], ...over }) as PageParam;

const page: Page = fakePage(
  node.stack("s", [
    node.viz("a", "items", { columns: [{ key: "id" }] }, { title: "Alpha" }),
    node.viz("b", "items", { columns: [{ key: "id" }] }, { title: "Beta" }),
  ]),
  { id: "acme/two", slug: "two", title: "Two", loaders: [decl("items")], params: [param("q", "filter", { default: "", label: "Search" })] },
);

interface Log {
  patches: { patch: Record<string, SqlCell | undefined>; push: boolean }[];
  sets: { view: Record<string, SqlCell>; push: boolean }[];
  back: number;
}

function tree(view: Record<string, SqlCell>, canGoBack: boolean, l: Log, runs: ReturnType<typeof fakePageRuns>["runs"]) {
  const ref = extPageRef("acme", "two", {}, view);
  const nav = {
    navigate: () => {},
    goBack: () => void l.back++,
    goForward: () => {},
    canGoBack,
    canGoForward: false,
    ref,
    viewParams: viewParamsOf(ref),
    setViewParams: (v: Record<string, SqlCell>, o?: { push?: boolean }) => l.sets.push({ view: v, push: !!o?.push }),
    patchViewParams: (patch: Record<string, SqlCell | undefined>, o?: { push?: boolean }) => l.patches.push({ patch, push: !!o?.push }),
    setTitle: () => {},
  } as unknown as PageNavigation;
  return (
    <PageNavigationContext.Provider value={nav}>
      <PageFileView page={page} resource={{}} stream={null} threadId={null} runs={runs} />
    </PageNavigationContext.Provider>
  );
}

function open(view: Record<string, SqlCell>, canGoBack: boolean, l: Log) {
  const { runs } = fakePageRuns(fakeRun(page, { loaders: { items: loader(["id"], [["x"]]) } }));
  const out = render(tree(view, canGoBack, l, runs));
  return Object.assign(out, { show: (next: Record<string, SqlCell>) => out.rerender(tree(next, canGoBack, l, runs)) });
}
const log = (): Log => ({ patches: [], sets: [], back: 0 });

test("a link's #expand=<id> opens the section expanded", async () => {
  const view = open({ expand: "b" }, false, log());
  await view.findByTestId("section-expand-bar");
  expect(view.container.querySelector('[data-node="a"]')!.getAttribute("data-expand")).toBe("hidden");
  expect(view.container.querySelector('[data-node="b"]')!.getAttribute("data-expand")).toBe("self");
});

test("expanding pushes a history entry holding #expand", async () => {
  const l = log();
  const view = open({}, true, l);
  fireEvent.click(await view.findByLabelText("Expand Beta"));
  expect(l.patches).toEqual([{ patch: { expand: "b" }, push: true }]);
});

test("Back to the page replaces the entry when a link opened the section", async () => {
  const l = log();
  const view = open({ expand: "b" }, true, l);
  fireEvent.click(await view.findByTestId("section-expand-back"));
  expect(l.patches).toEqual([{ patch: { expand: undefined }, push: false }]);
  expect(l.back).toBe(0);
});

test("Back to the page steps back in history when this view pushed the expansion", async () => {
  const l = log();
  const view = open({}, true, l);
  fireEvent.click(await view.findByLabelText("Expand Beta"));
  view.show({ expand: "b" });
  fireEvent.click(await view.findByTestId("section-expand-back"));
  expect(l.back).toBe(1);
  expect(l.patches).toEqual([{ patch: { expand: "b" }, push: true }]);
});

test("a filter set while expanded keeps the expansion", async () => {
  const l = log();
  const view = open({ expand: "b" }, false, l);
  await view.findByTestId("section-expand-bar");
  fireEvent.click(await view.findByTestId("page-param-q-value"));
  const input = view.getByTestId("page-param-q-edit") as HTMLInputElement;
  fireEvent.change(input, { target: { value: "be" } });
  fireEvent.keyDown(input, { key: "Enter" });
  await waitFor(() => expect(l.sets).toEqual([{ view: { q: "be", expand: "b" }, push: false }]));
});
