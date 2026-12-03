import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

import { PageNavigationContext, type PageNavigation } from "../tabs/PageNavigationContext.js";
import { PageHost } from "./PageHost.js";
import { SaveViewSourceContext } from "./SaveViewForm.js";
import { decl, fakePage, fakePageRuns, fakeRun, loader, node } from "./testing/fakeRun.js";

afterEach(cleanup);

// A full-width page's rail is a pinned drawer. What is drawn into the rail
// on demand (Save as…) opens it; picking a row or pressing the page does
// not close it.

const nav = {
  navigate: () => {},
  goBack: () => {},
  goForward: () => {},
  canGoBack: false,
  canGoForward: false,
  ref: { id: "oxplow:oxplow/page?page=temp/v" },
  viewParams: {},
  setViewParams: () => {},
} as unknown as PageNavigation;

function view() {
  const base = fakePage(node.viz("t", "items", { columns: [{ key: "id", select: "sel" }] }), {
    id: "temp/v",
    extension: "temp",
    slug: "v",
    layout: "full",
    loaders: [decl("items")],
    params: [{ name: "sel", label: null, default: null, options: [], type: "text", role: "selection", presets: [] } as never],
    origin: { extension: "temp", source: null, running: "", deployment: null, bundled: false, runningUri: null },
  });
  const run = fakeRun(base, { loaders: { items: loader(["id"], [["x"], ["y"]]) } });
  return render(
    <SaveViewSourceContext.Provider value={async () => "title: V\nview: { viz: table, from: items }\n"}>
      <PageNavigationContext.Provider value={nav}>
        <PageHost pageKey={{ page: "temp/v", params: {}, streamId: "s", threadId: null }} runs={fakePageRuns(run).runs} onOpenPage={() => {}} />
      </PageNavigationContext.Provider>
    </SaveViewSourceContext.Provider>,
  );
}
const drawerShown = (v: ReturnType<typeof view>) => (v.getByTestId("page-rail-drawer") as HTMLElement).style.display !== "none";

test("Save as Page… opens the drawer and shows the form in it", async () => {
  const v = view();
  await waitFor(() => v.getByTestId("page-nav-menu"));
  expect(v.queryByTestId("page-rail-drawer")).not.toBeNull();
  expect(drawerShown(v)).toBe(false);
  fireEvent.click(v.getByTestId("page-nav-menu"));
  fireEvent.click(v.getByTestId("menu-item-action-view-save-page"));
  await waitFor(() => expect(drawerShown(v)).toBe(true));
  expect(v.getByTestId("page-rail-drawer").querySelector('[data-testid="save-view-form"], form')).not.toBeNull();
});

test("a press on the page or a picked row keeps an open drawer open", async () => {
  const v = view();
  await waitFor(() => v.getByTestId("page-nav-menu"));
  fireEvent.click(v.getByTestId("page-nav-details"));
  expect(drawerShown(v)).toBe(true);
  const row = await waitFor(() => v.getByText("x"));
  fireEvent.pointerDown(row);
  fireEvent.click(row);
  expect(drawerShown(v)).toBe(true);
});
