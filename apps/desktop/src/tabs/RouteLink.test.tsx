import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

import { setOpenInHost } from "../openIn.js";

import { metricRef } from "./pageRefs.js";
import { setWindowRefOpener } from "./openRef.js";
import { PageNavigationContext } from "./PageNavigationContext.js";
import { RouteLink } from "./RouteLink.js";
import type { TabRef } from "./tabState.js";

afterEach(cleanup);

// Regression: RouteLink's destination prop must NOT be named `ref` — React 18
// strips a `ref` prop from function components, so it never reaches the
// component and `useRouteDispatch` gets `undefined` (crashing on `ref.id` at
// click). With `to`, the TabRef arrives and a plain click navigates.
test("clicking a RouteLink navigates to its `to` target", () => {
  const target = metricRef("oxplow.tokens.total");
  const calls: TabRef[] = [];
  const { getByTestId } = render(
    <RouteLink to={target} onNavigate={(r) => calls.push(r)} testId="route-link">
      Total tokens
    </RouteLink>,
  );
  fireEvent.click(getByTestId("route-link"));
  expect(calls).toEqual([target]);
});

// A ref string of any kind opens through the page's `openRef`: a plain
// click in this tab, a Cmd-click in a new one. Outside a page it opens
// through the window's opener.
test("a link to a ref string opens through openRef, and Cmd-click asks for a new tab", () => {
  const opened: Array<[string, boolean | undefined]> = [];
  const nav = {
    navigate: () => {},
    openRef: (ref: string, how?: { newTab?: boolean }) => opened.push([ref, how?.newTab]),
    goBack: () => {},
    goForward: () => {},
    canGoBack: false,
    canGoForward: false,
  };
  const { getByTestId } = render(
    <PageNavigationContext.Provider value={nav}>
      <RouteLink to="oxplow:oxplow/thread?id=thr1" testId="ref-link">
        A thread
      </RouteLink>
    </PageNavigationContext.Provider>,
  );
  fireEvent.click(getByTestId("ref-link"));
  fireEvent.click(getByTestId("ref-link"), { metaKey: true });
  expect(opened).toEqual([
    ["oxplow:oxplow/thread?id=thr1", false],
    ["oxplow:oxplow/thread?id=thr1", true],
  ]);
});

test("outside a page a ref string opens through the window's opener", () => {
  const opened: string[] = [];
  setWindowRefOpener((ref) => opened.push(ref));
  const { getByTestId } = render(
    <RouteLink to="oxplow:oxplow/thread?id=thr3" testId="ref-link">
      A thread
    </RouteLink>,
  );
  fireEvent.click(getByTestId("ref-link"));
  setWindowRefOpener(null);
  expect(opened).toEqual(["oxplow:oxplow/thread?id=thr3"]);
});

const nav = (opened: Array<[string, boolean | undefined]>) => ({
  navigate: () => {},
  openRef: (ref: string, how?: { newTab?: boolean }) => opened.push([ref, how?.newTab]),
  goBack: () => {},
  goForward: () => {},
  canGoBack: false,
  canGoForward: false,
});

// A right-click on any link opens the menu of what its target allows, in the
// fixed order: Open, Open in new tab, Add to Context, Open In.
test("a right-click opens the link's menu: Open, Open in new tab, Add to Context, Open In", async () => {
  setOpenInHost({ worktree: "/w", openInApp: () => {}, openTerminalAt: () => {} });
  const opened: Array<[string, boolean | undefined]> = [];
  const ref = "oxplow:oxplow/file?path=src%2Fa.ts";
  const view = render(
    <PageNavigationContext.Provider value={nav(opened)}>
      <RouteLink to={ref} testId="ref-link">
        a.ts
      </RouteLink>
    </PageNavigationContext.Provider>,
  );
  fireEvent.contextMenu(view.getByTestId("ref-link"));
  await waitFor(() => view.getByTestId("menu-item-open"));
  const ids = Array.from(document.querySelectorAll("[data-testid^='menu-item-']"))
    .map((e) => e.getAttribute("data-testid"))
    .filter((id) => !id!.endsWith("-icon"));
  expect(ids.slice(0, 4)).toEqual(["menu-item-open", "menu-item-open-new", "menu-item-add-to-context", "menu-item-open-in"]);
  // The right-click opened nothing itself.
  expect(opened).toEqual([]);
  fireEvent.click(view.getByTestId("menu-item-open-new"));
  expect(opened).toEqual([[ref, true]]);
  setOpenInHost(null);
});

test("Shift+F10 on a focused link opens the same menu", async () => {
  const view = render(
    <PageNavigationContext.Provider value={nav([])}>
      <RouteLink to="oxplow:oxplow/thread?id=thr1" testId="ref-link">
        A thread
      </RouteLink>
    </PageNavigationContext.Provider>,
  );
  fireEvent.keyDown(view.getByTestId("ref-link"), { key: "F10", shiftKey: true });
  await waitFor(() => view.getByTestId("menu-item-open"));
  expect(view.queryByTestId("menu-item-add-to-context")).not.toBeNull();
});

test("a link given a tab ref gets the same menu", async () => {
  const view = render(
    <RouteLink to={metricRef("oxplow.tokens.total")} onNavigate={() => {}} testId="ref-link">
      Total tokens
    </RouteLink>,
  );
  fireEvent.contextMenu(view.getByTestId("ref-link"));
  await waitFor(() => view.getByTestId("menu-item-open"));
});
