import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

import { PageHost } from "./PageHost.js";
import { PageNavigationContext, type PageNavigation } from "../tabs/PageNavigationContext.js";
import { contentsHas, railHas } from "./railHas.js";
import { decl, fakePage, fakePageRuns, fakeRun, loader, node, tabsPage } from "./testing/fakeRun.js";
import type { PageKey } from "../pageRuns.js";
import type { Node, PageParam, SqlCell } from "../tauri-bridge/generated/bindings.js";

afterEach(cleanup);

const key: PageKey = { page: "acme/page", params: {}, streamId: null, threadId: null };
const items = loader(["id"], [["a"]]);
const cols = { columns: [{ key: "id" }] };
const filter = { name: "q", role: "filter", type: "text", default: null } as PageParam;
const selection = { name: "picked", role: "selection", type: "text" } as PageParam;

const run = (view: Node, params: PageParam[] = [], rail: Node | null = null, layout: "full" | "reading" = "reading") =>
  fakeRun(fakePage(view, { params, rail, loaders: [decl("items")], layout }), { loaders: { items, other: items } });
const sections = (n: number) => node.stack("s", Array.from({ length: n }, (_, i) => node.viz(`v${i}`, "items", cols, { title: `Section ${i}` })));
const withSections = (rows: number, pad = 0) =>
  fakeRun(
    fakePage(
      node.stack("s", [
        node.viz("pages", "many", { viz: "sections", columns: [{ key: "id" }], sections: { title: "id" } } as never, { title: "Pages" }),
        ...Array.from({ length: pad }, (_, i) => node.viz(`v${i}`, "items", cols, { title: `Other ${i}` })),
      ]),
      { loaders: [decl("items"), decl("many")] },
    ),
    { loaders: { items, many: loader(["id"], Array.from({ length: rows }, (_, i) => [`r${i}`])) } },
  );
const filling = () => node.viz("file", "items", { ...cols, fills: true });
const no = { fills: false, saveOpen: false };

test("railHas: nothing in the rail for a page with no filter, selection, rail node or switch", () => {
  expect(railHas(run(node.viz("items", "items", cols)), no)).toBe(false);
  expect(railHas(run(sections(1)), no)).toBe(false);
});

// Contents is the nav bar's menu now: sections alone put nothing in the rail.
test("railHas: Contents alone is not something in the rail", () => {
  expect(contentsHas(run(sections(4)), false)).toBe(true);
  expect(railHas(run(sections(4)), no)).toBe(false);
  expect(railHas(run(node.markdown("md", "## Hi\n\ntext")), no)).toBe(false);
});

test("railHas: each of a filter, a selection, a rail node, a switch and the save form is something", () => {
  const plain = node.viz("items", "items", cols);
  expect(railHas(run(plain, [filter]), no)).toBe(true);
  expect(railHas(run(plain, [selection]), no)).toBe(true);
  expect(railHas(run(plain, [], node.viz("legend", "items", cols)), no)).toBe(true);
  expect(railHas(run(node.switch("m", "mode", [plain])), no)).toBe(true);
  expect(railHas(run(plain), { fills: false, saveOpen: true })).toBe(true);
});

// A switch inside the body is tabs there: its param puts nothing in the
// rail, so a page with nothing else draws none.
test("railHas: a nested switch's param is no filter, so it alone draws no rail", () => {
  expect(railHas(tabsPage("list"), { fills: false, saveOpen: false })).toBe(false);
});

test("railHas: a page with any see-also link has a rail, though nothing else is in it", () => {
  const plain = run(node.viz("items", "items", cols));
  expect(railHas({ ...plain, seeAlso: [{ title: "Other", uri: "oxplow:oxplow/page?page=a/b", description: null }] }, no)).toBe(true);
  expect(railHas({ ...plain, seeAlso: [] }, no)).toBe(false);
});

test("railHas: a page that fills gets no rail for see-also links alone (its ☰ shows them)", () => {
  const link = { title: "Other", uri: "oxplow:oxplow/page?page=a/b", description: null };
  const filled = { ...run(filling()), seeAlso: [link] };
  expect(railHas(filled, { fills: true, saveOpen: false })).toBe(false);
  expect(railHas({ ...run(node.viz("items", "items", cols)), seeAlso: [link] }, no)).toBe(true);
});

test("railHas: a page that fills gets no rail for a selection (its viz draws the picks: a terminal's tabs)", () => {
  expect(railHas(run(filling(), [selection]), { fills: true, saveOpen: false })).toBe(false);
  expect(railHas(run(node.viz("items", "items", cols), [selection]), no)).toBe(true);
});

test("railHas: a view param is never drawn, so it is not something; a resource param neither", () => {
  const plain = node.viz("items", "items", cols);
  expect(railHas(run(plain, [{ name: "lines", role: "view", type: "text" } as PageParam, { name: "uri", role: "resource", type: "text" } as PageParam]), no)).toBe(false);
});

test("contentsHas: two sections list, one does not, a page that fills never does", () => {
  expect(contentsHas(run(sections(2)), false)).toBe(true);
  expect(contentsHas(run(sections(1)), false)).toBe(false);
  expect(contentsHas(run(sections(4)), true)).toBe(false);
  expect(railHas(run(filling()), { fills: true, saveOpen: false })).toBe(false);
});

test("contentsHas: markdown with a heading lists; markdown without does not", () => {
  expect(contentsHas(run(node.markdown("md", "## Hi\n\ntext")), false)).toBe(true);
  expect(contentsHas(run(node.markdown("md", "plain")), false)).toBe(false);
});

// In a tab: the nav bar is where Contents and the Details button are.
const nav = { navigate: () => {}, goBack: () => {}, goForward: () => {}, canGoBack: false, canGoForward: false } as unknown as PageNavigation;
const host = (r: ReturnType<typeof run>) =>
  render(
    <PageNavigationContext.Provider value={nav}>
      <PageHost pageKey={key} runs={fakePageRuns(r).runs} />
    </PageNavigationContext.Provider>,
  );

test("PageHost: a page that fills with no filter draws no Details", async () => {
  // A page that fills is full width: the daemon says so (`Page.layout`).
  const view = host(run(filling(), [], null, "full"));
  await view.findByTestId("page-file");
  expect(view.queryByTestId("page-rail")).toBeNull();
  expect(view.queryByTestId("page-nav-details")).toBeNull();
  expect(view.queryByTestId("page-nav-contents")).toBeNull();
});

test("PageHost: a page that fills with a filter has its Details in a drawer, shut, and no Contents", async () => {
  const view = host(run(filling(), [filter], null, "full"));
  await view.findByTestId("page-nav-details");
  expect((view.getByTestId("page-rail-drawer") as HTMLElement).style.display).toBe("none");
  fireEvent.click(view.getByTestId("page-nav-details"));
  await view.findByTestId("page-rail-filters");
  expect(view.queryByTestId("page-nav-contents")).toBeNull();
});

test("PageHost: a page of four sections has Contents in its nav bar and no rail", async () => {
  const view = host(run(sections(4)));
  await view.findByTestId("page-nav-contents");
  expect(view.queryByTestId("page-rail")).toBeNull();
  expect(view.queryByTestId("page-nav-contents-menu")).toBeNull();
});

test("PageHost: a page with one section and nothing else draws no Details", async () => {
  const view = host(run(sections(1)));
  await view.findByTestId("page-file");
  expect(view.queryByTestId("page-rail")).toBeNull();
});

test("PageHost: a document page with no rail keeps the reading column", async () => {
  const none = host(run(sections(1)));
  await none.findByTestId("page-file");
  expect(none.queryByTestId("page-rail")).toBeNull();
  expect(none.container.querySelector(".oxplow-reading-column")).not.toBeNull();
  cleanup();
  const some = host(run(sections(1), [filter]));
  await some.findByTestId("page-rail-filters");
  expect(some.getByTestId("page-rail-center").className).toContain("reading");
});

// A `sections` viz's subsections are sections, every one of them: Contents
// lists up to ten, but the page has them all.
test("contentsHas: a sections viz's rows count as sections", () => {
  // The parent's own heading is one section; each row is another.
  expect(contentsHas(withSections(0, 0), false)).toBe(false);
  expect(contentsHas(withSections(1, 0), false)).toBe(true);
  expect(contentsHas(withSections(14, 0), false)).toBe(true);
  expect(contentsHas(withSections(100, 1), false)).toBe(true);
});

test("contentsHas: a single titled section alone gets none", () => {
  expect(contentsHas(run(sections(1)), false)).toBe(false);
});

// A grouped `sections` viz: each distinct group is a section too.
test("contentsHas: a grouped sections viz counts its groups as well as its rows", () => {
  const grouped = (data: string[][]) =>
    fakeRun(
      fakePage(node.stack("s", [node.viz("pages", "many", { viz: "sections", columns: [{ key: "id" }], sections: { title: "id", group: "g" } } as never)]), {
        loaders: [decl("items"), decl("many")],
      }),
      { loaders: { items, many: loader(["id", "g"], data) } },
    );
  // One row, one group: two sections.
  expect(contentsHas(grouped([["a", "x"]]), false)).toBe(true);
  // One row with no group: one section.
  expect(contentsHas(grouped([["a", ""]]), false)).toBe(false);
});

test("railHas: another view of the tab's item is something, except on a page that fills", () => {
  const plain = sections(1);
  expect(railHas(run(plain), { fills: false, saveOpen: false, views: true })).toBe(true);
  expect(railHas(run(plain), { fills: true, saveOpen: false, views: true })).toBe(false);
});


const withSettings = (rows: number) => fakeRun(
  fakePage(node.viz("settings", "many", { viz: "settings" } as never), { loaders: [decl("many")] }),
  { loaders: { many: loader(["key", "title", "schema"], Array.from({ length: rows }, (_, i) => [`acme.option${i}`, `Option ${i}`, '{"type":"string"}'])) } },
);

test("settings rows count as standard sections when deciding whether to mount Contents", async () => {
  expect(contentsHas(withSettings(0), false)).toBe(false);
  expect(contentsHas(withSettings(1), false)).toBe(false);
  expect(contentsHas(withSettings(2), false)).toBe(true);
  expect(contentsHas(withSettings(2), true)).toBe(false);
  const view = host(withSettings(2));
  fireEvent.click(await view.findByTestId("page-nav-contents"));
  const contents = await view.findByRole("menu", { name: "Contents" });
  expect(Array.from(contents.querySelectorAll("button")).map((button) => button.textContent)).toEqual(["Option 0", "Option 1"]);
});

// The width is the daemon's (`Page.layout`, derived from the views or the
// page's `width:`): a full-width page's rail is a drawer, not a column.
const wideRun = (params: Record<string, SqlCell> = {}, pageParams: PageParam[] = [filter], layout: "full" | "reading" = "full") =>
  fakeRun(fakePage(node.viz("items", "items", cols), { params: pageParams, loaders: [decl("items")], layout }), { loaders: { items }, params });

test("PageHost: a full-width page has no rail column, a shut drawer and a Details button", async () => {
  const view = host(wideRun());
  await view.findByTestId("page-file");
  expect(view.queryByTestId("page-rail-body")).toBeNull();
  expect((view.getByTestId("page-rail-drawer") as HTMLElement).style.display).toBe("none");
  expect(view.getByTestId("page-nav-details").getAttribute("aria-expanded")).toBe("false");
});

test("PageHost: a shut drawer counts the filters that are not at their defaults", async () => {
  const view = host(wideRun({ q: "abc" }));
  const badge = await view.findByTestId("page-nav-details-badge");
  expect(badge.textContent).toBe("1");
  expect(view.getByTestId("page-nav-details").getAttribute("aria-label")).toBe("Details: 1 filter applied");
  cleanup();
  const untouched = host(wideRun({}));
  await untouched.findByTestId("page-file");
  expect(untouched.queryByTestId("page-nav-details-badge")).toBeNull();
});

test("PageHost: the Details button opens the drawer with the rail's filters; Escape shuts it", async () => {
  const view = host(wideRun({ q: "abc" }));
  fireEvent.click(await view.findByTestId("page-nav-details"));
  await view.findByTestId("page-rail-filters");
  expect((view.getByTestId("page-rail-drawer") as HTMLElement).style.display).toBe("");
  fireEvent.keyDown(window, { key: "Escape" });
  await waitFor(() => expect((view.getByTestId("page-rail-drawer") as HTMLElement).style.display).toBe("none"));
});

test("PageHost: a full-width page with nothing in its rail has no Details button, never a greyed one", async () => {
  const view = host(wideRun({}, []));
  await view.findByTestId("page-file");
  expect(view.queryByTestId("page-nav-details")).toBeNull();
  expect(view.queryByTestId("page-rail-drawer")).toBeNull();
});

test("PageHost: a reading-width page keeps its rail column and gets no Details button", async () => {
  const view = host(wideRun({}, [filter], "reading"));
  await view.findByTestId("page-rail-filters");
  expect(view.getByTestId("page-rail")).toBeTruthy();
  expect(view.queryByTestId("page-nav-details")).toBeNull();
});
