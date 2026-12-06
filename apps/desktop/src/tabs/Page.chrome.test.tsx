import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { useState } from "react";

import { Page } from "./Page.js";
import { PageNavigationContext, type PageNavigation } from "./PageNavigationContext.js";

afterEach(cleanup);

const nav = (over: Partial<PageNavigation> = {}): PageNavigation => ({
  navigate: () => {},
  goBack: () => {},
  goForward: () => {},
  canGoBack: true,
  canGoForward: false,
  ...over,
});

// The rail is the page's control panel, beside a body of either width.
test("the width and the rail are separate: a full-width page can have a rail", () => {
  const full = render(
    <Page title="T" rightRail={<p>controls</p>}>
      body
    </Page>,
  );
  expect(full.getByTestId("page-rail")).toBeTruthy();
  expect(full.getByTestId("page-rail-center").className).not.toContain("oxplow-reading-column");
  cleanup();
  const reading = render(
    <Page title="T" width="reading">
      body
    </Page>,
  );
  expect(reading.getByTestId("page-rail-center").className).toContain("oxplow-reading-column");
  expect(reading.queryByTestId("page-rail")).toBeNull();
  cleanup();
  const bare = render(<Page title="T">body</Page>);
  expect(bare.queryByTestId("page-rail-body")).toBeNull();
});

// A page with no rail has the same gutter as one with a rail.
test("a page with no rail has the same side padding as one with a rail", () => {
  const withRail = render(<Page title="T" rightRail={<p>controls</p>}>body</Page>);
  const railPad = withRail.getByTestId("page-rail-body").style.padding;
  cleanup();
  const bare = render(<Page title="T">body</Page>);
  expect(railPad).not.toBe("");
  expect(bare.getByTestId("page-body").style.padding).toBe(railPad);
});

// An editor, terminal or diff that fills its page with no rail runs edge to edge.
test("a page that fills with no rail has no padding", () => {
  const filled = render(<Page title="T" fill>body</Page>);
  expect(filled.getByTestId("page-body").style.padding).toBe("");
});

// The page says what it can do; the bar draws it, in every layout.
test("a page's actions are drawn in the nav bar, also beside a rail: the primary one a button, the rest in the ☰", async () => {
  const ran: string[] = [];
  const { getByTestId, queryByTestId } = render(
    <PageNavigationContext.Provider value={nav()}>
      <Page
        title="T"
        width="reading"
        rightRail={<p>rail</p>}
        actions={[
          { id: "save", label: "Save", primary: true, run: () => void ran.push("save") },
          { id: "close", label: "Close", run: () => void ran.push("close") },
        ]}
      >
        body
      </Page>
    </PageNavigationContext.Provider>,
  );
  const save = getByTestId("action-save");
  expect(getByTestId("page-rail").contains(save)).toBe(false);
  fireEvent.click(save);
  expect(queryByTestId("action-close")).toBeNull();
  fireEvent.click(getByTestId("page-nav-menu"));
  fireEvent.click(getByTestId("menu-item-action-close"));
  await waitFor(() => expect(ran).toEqual(["save", "close"]));
});

// A pinned page is always itself: its bar has no history to step through.
test("a pinned page's bar has no back or forward", () => {
  const pinned = render(
    <PageNavigationContext.Provider value={nav({ pinned: true })}>
      <Page title="Session">body</Page>
    </PageNavigationContext.Provider>,
  );
  expect(pinned.queryByTestId("page-nav-back")).toBeNull();
  expect(pinned.getByTestId("page-nav-title").textContent).toBe("Session");
  cleanup();
  const plain = render(
    <PageNavigationContext.Provider value={nav()}>
      <Page title="Page">body</Page>
    </PageNavigationContext.Provider>,
  );
  expect(plain.getByTestId("page-nav-back")).toBeTruthy();
});

test("a chip that opens something is a button", () => {
  let opened = 0;
  const { getByRole } = render(<Page title="T" chips={[{ label: "Fresh", onClick: () => opened++ }]}>body</Page>);
  fireEvent.click(getByRole("button", { name: "Fresh" }));
  expect(opened).toBe(1);
});

// The title is the nav bar's, always: a scrolling page's body has no heading.
test("the title is in the nav bar and the body draws no heading", () => {
  const { getByTestId, container } = render(
    <PageNavigationContext.Provider value={nav()}>
      <Page title="A rather long page title" titleIcon={<i data-testid="ico" />}>body</Page>
    </PageNavigationContext.Provider>,
  );
  const title = getByTestId("page-nav-title");
  expect(title.textContent).toBe("A rather long page title");
  expect(title.getAttribute("title")).toBe("A rather long page title");
  expect(getByTestId("page-nav-title-icon").contains(getByTestId("ico"))).toBe(true);
  expect(container.querySelector("h1")).toBeNull();
});

// A long rail scrolls inside the page's visible height (the scroll body's,
// not the window's, which includes the app's chrome above the page), and
// its title band is opaque, so what scrolls under it doesn't show through.
test("the side rail is as tall as the page body shows, under an opaque title", () => {
  const real = globalThis.ResizeObserver;
  globalThis.ResizeObserver = class {
    constructor(private readonly cb: ResizeObserverCallback) {}
    observe() {
      this.cb([{ contentRect: { width: 1200, height: 500 } } as ResizeObserverEntry], this as unknown as ResizeObserver);
    }
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
  try {
    const { getByTestId } = render(
      <Page title="T" rightRail={<p>controls</p>}>
        body
      </Page>,
    );
    expect(getByTestId("page-rail").style.maxHeight).toBe("500px");
    expect(getByTestId("page-rail-title").style.background).toBe("var(--surface-chrome)");
  } finally {
    globalThis.ResizeObserver = real;
  }
});

// A full-width page's rail is a drawer over the body: shut at first, opened
// by the Details button in the nav bar, never a column.
function drawerPage(over: { open?: boolean; applied?: { count: number; summary: string }; rail?: boolean; onOpenChange?(open: boolean): void } = {}) {
  const changes: boolean[] = [];
  const view = render(
    <PageNavigationContext.Provider value={nav()}>
      <Page
        title="T"
        width="full"
        rightRail={over.rail === false ? undefined : <p>controls</p>}
        drawer={{ open: over.open ?? false, onOpenChange: (o) => { changes.push(o); over.onOpenChange?.(o); }, applied: over.applied }}
      >
        <p>body</p>
      </Page>
    </PageNavigationContext.Provider>,
  );
  return { view, changes };
}

/** A page whose drawer state is its own, as the host remembers it. */
function Pinned({ initial = false, rail = true }: { initial?: boolean; rail?: boolean }) {
  const [open, setOpen] = useState(initial);
  return (
    <PageNavigationContext.Provider value={nav()}>
      <Page title="T" width="full" rightRail={rail ? <input data-testid="rail-field" aria-label="Search" /> : undefined} drawer={{ open, onOpenChange: setOpen }}>
        <p data-testid="body-text">body</p>
      </Page>
    </PageNavigationContext.Provider>
  );
}
const shown = (view: ReturnType<typeof render>) => (view.getByTestId("page-rail-drawer") as HTMLElement).style.display !== "none";

test("a full-width page has no rail column: the drawer is shut (kept mounted) and the Details button opens it", () => {
  const { view, changes } = drawerPage();
  expect(view.queryByTestId("page-rail-body")).toBeNull();
  expect(shown(view)).toBe(false);
  const button = view.getByTestId("page-nav-details");
  expect(button.getAttribute("aria-label")).toBe("Details");
  expect(button.getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(button);
  expect(changes).toEqual([true]);
});

test("an open drawer floats over the body with the rail's panel, and the button shows it pressed", () => {
  const { view } = drawerPage({ open: true });
  const drawer = view.getByTestId("page-rail-drawer");
  expect(drawer.style.position).toBe("absolute");
  expect(drawer.textContent).toContain("controls");
  expect(view.getByTestId("page-rail-title").textContent).toContain("Details");
  expect(view.getByTestId("page-nav-details").getAttribute("aria-expanded")).toBe("true");
});

test("the drawer is pinned: Escape, its × and the Details button close it, a press elsewhere does not", () => {
  const { view, changes } = drawerPage({ open: true });
  fireEvent.pointerDown(view.getByText("body"));
  fireEvent.mouseDown(view.getByText("body"));
  fireEvent.click(view.getByText("body"));
  expect(changes).toEqual([]);
  fireEvent.keyDown(window, { key: "Escape" });
  expect(changes).toEqual([false]);
  fireEvent.click(view.getByTestId("page-rail-close"));
  expect(changes).toEqual([false, false]);
  fireEvent.click(view.getByTestId("page-nav-details"));
  expect(changes).toEqual([false, false, false]);
});

test("Escape closes only the topmost layer: an open menu or a field that took the key keeps the drawer", () => {
  const { changes } = drawerPage({ open: true });
  const menu = document.createElement("div");
  menu.setAttribute("data-oxplow-menu", "");
  document.body.appendChild(menu);
  fireEvent.keyDown(window, { key: "Escape" });
  menu.remove();
  expect(changes).toEqual([]);
  const taken = new KeyboardEvent("keydown", { key: "Escape", cancelable: true, bubbles: true });
  taken.preventDefault();
  window.dispatchEvent(taken);
  expect(changes).toEqual([]);
});

test("a rail field's Escape that its editor took does not close the drawer", () => {
  const view = render(
    <PageNavigationContext.Provider value={nav()}>
      <Page title="T" width="full" rightRail={<input data-testid="f" onKeyDown={(e) => e.key === "Escape" && e.preventDefault()} />} drawer={{ open: true, onOpenChange: () => { throw new Error("closed"); } }}>
        <p>body</p>
      </Page>
    </PageNavigationContext.Provider>,
  );
  fireEvent.keyDown(view.getByTestId("f"), { key: "Escape" });
});

test("a value typed in the rail survives closing and reopening the drawer", () => {
  const view = render(<Pinned initial />);
  fireEvent.change(view.getByTestId("rail-field"), { target: { value: "half typed" } });
  fireEvent.click(view.getByTestId("page-nav-details"));
  expect(shown(view)).toBe(false);
  fireEvent.click(view.getByTestId("page-nav-details"));
  expect(shown(view)).toBe(true);
  expect((view.getByTestId("rail-field") as HTMLInputElement).value).toBe("half typed");
});

test("opening by the button moves focus into the drawer; closing with focus inside returns it to the button", () => {
  const view = render(<Pinned />);
  fireEvent.click(view.getByTestId("page-nav-details"));
  expect(view.getByTestId("page-rail-drawer").contains(document.activeElement)).toBe(true);
  view.getByTestId("rail-field").focus();
  fireEvent.keyDown(window, { key: "Escape" });
  expect(shown(view)).toBe(false);
  expect(document.activeElement).toBe(view.getByTestId("page-nav-details"));
});

test("a shut drawer says what the page has narrowed: a badge and a label with the count", () => {
  const { view } = drawerPage({ applied: { count: 2, summary: "2 filters" } });
  expect(view.getByTestId("page-nav-details-badge").textContent).toBe("2");
  expect(view.getByTestId("page-nav-details").getAttribute("aria-label")).toBe("Details: 2 filters applied");
  cleanup();
  const none = drawerPage({ applied: { count: 0, summary: "" } });
  expect(none.view.queryByTestId("page-nav-details-badge")).toBeNull();
  expect(none.view.getByTestId("page-nav-details").getAttribute("aria-label")).toBe("Details");
});

test("with nothing in the rail there is no Details button and no drawer, whatever the page", () => {
  const { view } = drawerPage({ rail: false });
  expect(view.queryByTestId("page-nav-details")).toBeNull();
  expect(view.queryByTestId("page-rail-drawer")).toBeNull();
});

test("a reading-width page keeps its rail as a column and has no Details button", () => {
  const view = render(
    <PageNavigationContext.Provider value={nav()}>
      <Page title="T" width="reading" rightRail={<p>controls</p>}>
        body
      </Page>
    </PageNavigationContext.Provider>,
  );
  expect(view.getByTestId("page-rail")).toBeTruthy();
  expect(view.queryByTestId("page-nav-details")).toBeNull();
});

// A section that fills the tab hides the rail and the drawer (kept, not
// unmounted) and takes the body's whole width; the nav bar stays.
test("an expanded page hides its side rail and drops the reading width, keeping both mounted", () => {
  const view = render(
    <PageNavigationContext.Provider value={nav()}>
      <Page title="T" width="reading" rightRail={<p>controls</p>} expanded>
        <p>body</p>
      </Page>
    </PageNavigationContext.Provider>,
  );
  expect((view.getByTestId("page-rail") as HTMLElement).style.display).toBe("none");
  expect(view.getByTestId("page-rail-center").className).not.toContain("oxplow-reading-column");
  expect(view.getByTestId("page-nav-title")).toBeTruthy();
  view.rerender(
    <PageNavigationContext.Provider value={nav()}>
      <Page title="T" width="reading" rightRail={<p>controls</p>}>
        <p>body</p>
      </Page>
    </PageNavigationContext.Provider>,
  );
  expect((view.getByTestId("page-rail") as HTMLElement).style.display).toBe("");
  expect(view.getByTestId("page-rail-center").className).toContain("oxplow-reading-column");
});

// Contents sits between the back/forward arrows and the title, away from
// the ☰ and the other buttons at the bar's right end, where it was lost.
test("Contents is drawn after the arrows and before the title", () => {
  const view = render(
    <PageNavigationContext.Provider value={nav()}>
      <Page title="T" contents={<span data-testid="the-contents" />}>
        <p>body</p>
      </Page>
    </PageNavigationContext.Provider>,
  );
  const contents = view.getByTestId("the-contents");
  const follows = (a: Element, b: Element) => (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
  expect(follows(view.getByTestId("page-nav-forward"), contents)).toBe(true);
  expect(follows(contents, view.getByTestId("page-nav-title"))).toBe(true);
});

// Every tab's body stays mounted, and two panes show two pages: a drawer
// acts on its own page, not on the first one in the document.
function drawerAt(view: ReturnType<typeof render>, n: number) {
  return view.getAllByTestId("page-rail-drawer")[n] as HTMLElement;
}

test("closing a drawer with focus inside gives focus back to its own page's Details button", () => {
  const view = render(
    <>
      <div style={{ display: "none" }}><Pinned /></div>
      <Pinned initial />
    </>,
  );
  view.getAllByTestId("rail-field")[1]!.focus();
  fireEvent.keyDown(window, { key: "Escape" });
  expect(drawerAt(view, 1).style.display).toBe("none");
  expect(document.activeElement === view.getAllByTestId("page-nav-details")[1]).toBe(true);
});

test("with two panes open, Escape closes the drawer focus is in", () => {
  const view = render(
    <>
      <Pinned initial />
      <Pinned initial />
    </>,
  );
  view.getAllByTestId("rail-field")[1]!.focus();
  fireEvent.keyDown(window, { key: "Escape" });
  expect(drawerAt(view, 0).style.display).not.toBe("none");
  expect(drawerAt(view, 1).style.display).toBe("none");
});
