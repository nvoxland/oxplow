import { afterEach, expect, test } from "bun:test";
import { act, cleanup, createEvent, fireEvent, render, waitFor } from "@testing-library/react";

import type { Stream, Thread, ThreadState } from "../api.js";
import { requestNavigatorMenu, requestNavigatorOpen } from "../navigator-bus.js";
import { setOpenInHost } from "../openIn.js";
import { Navigator } from "./Navigator.js";

afterEach(cleanup);

const NOOP_ASYNC = async () => {};

/** The overlay's pointer-leave grace (180ms) plus slack. */
const AFTER_GRACE = 260;
const settle = () => new Promise((r) => setTimeout(r, AFTER_GRACE));

const STREAM = {
  id: "str1",
  kind: "primary",
  title: "Main",
  branch: "main",
} as unknown as Stream;

// A thread the person marked amber, and one they didn't mark.
const MARKED = {
  id: "thr1",
  stream_id: "str1",
  title: "Writer",
  mark: "amber",
} as unknown as Thread;

const UNMARKED = {
  id: "thr2",
  stream_id: "str1",
  title: "Research",
  mark: null,
} as unknown as Thread;

const THREAD_STATES: Record<string, ThreadState> = {
  str1: { selectedThreadId: "thr1", threads: [MARKED, UNMARKED] },
};

function renderNavigator(opts?: {
  onMarkThread?: (threadId: string, mark: string | null) => void;
  onSwitchStream?: (streamId: string) => void;
  onSelectThread?: (streamId: string, threadId: string) => void;
  onRenameThread?: (threadId: string, title: string) => void;
  onMoveThread?: (threadId: string, before: string | null) => void;
  streams?: Stream[];
}) {
  return render(
    <Navigator
      streams={opts?.streams ?? [STREAM]}
      currentStreamId="str1"
      threadStates={THREAD_STATES}
      streamStatuses={{}}
      agentStatuses={{}}
      enabledAgents={["claude"]}
      onSwitchStream={opts?.onSwitchStream ?? NOOP_ASYNC}
      onSelectThread={opts?.onSelectThread ?? NOOP_ASYNC}
      onCreateThread={async () => true}
      onMarkThread={opts?.onMarkThread}
      onRenameThread={opts?.onRenameThread}
      onMoveThread={opts?.onMoveThread}
      vcsEnabled
    />,
  );
}

/**
 * The overlay opens by CLICKING the strip's bottom-pinned chevron —
 * hover no longer opens it.
 */
function openOverlay(getByTestId: (id: string) => HTMLElement) {
  fireEvent.click(getByTestId("navigator-expand"));
  return getByTestId("navigator-overlay");
}

/**
 * Give the overlay panel a real rect so the geometric pointer-leave test
 * has something to compare against — happy-dom reports all-zero rects.
 */
function stubPanelRect(panel: HTMLElement, right = 280, bottom = 800) {
  Object.defineProperty(panel, "getBoundingClientRect", {
    configurable: true,
    value: () => ({
      left: 0,
      top: 0,
      right,
      bottom,
      width: right,
      height: bottom,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    }),
  });
}

// --- Hover no longer expands ------------------------------------

test("hovering the strip does not open the overlay", () => {
  const { getByTestId, queryByTestId } = renderNavigator();

  // The whole point of a pointer that merely drifts left while
  // aiming at the rail HUD must not throw a 280px panel over the rail.
  fireEvent.mouseEnter(getByTestId("navigator-strip").parentElement as HTMLElement);
  fireEvent.mouseEnter(getByTestId("navigator-strip"));

  expect(queryByTestId("navigator-overlay") === null).toBe(true);
});

test("strip glyphs carry their full title as a tooltip", () => {
  const { getByTestId } = renderNavigator();

  // Hover's only job now is answering "what is this glyph?" — so the
  // title has to be on the row itself.
  expect(getByTestId("navigator-strip-stream-str1").title).toBe("Main");
  expect(getByTestId("navigator-strip-thread-thr1").title).toBe("Writer");
  expect(getByTestId("navigator-strip-thread-thr2").title).toBe("Research");
});

test("clicking a stream glyph in the strip switches to that stream and expands the panel", () => {
  const switched: string[] = [];
  const selected: string[] = [];
  const { getByTestId, queryByTestId } = renderNavigator({
    onSwitchStream: (id) => switched.push(id),
    onSelectThread: (_s, t) => selected.push(t),
  });

  fireEvent.click(getByTestId("navigator-strip-stream-str1"));

  expect(switched).toEqual(["str1"]);
  // Dispatching onSelectThread alongside it races the thread-state
  // writes and can leave the old thread selected — switch only.
  expect(selected).toEqual([]);
  // A stream glyph heads its threads: it opens the panel to show them.
  expect(queryByTestId("navigator-overlay") !== null).toBe(true);
});

test("clicking a thread glyph in the strip selects that thread", () => {
  const selected: string[] = [];
  const { getByTestId, queryByTestId } = renderNavigator({ onSelectThread: (_s, t) => selected.push(t) });

  fireEvent.click(getByTestId("navigator-strip-thread-thr2"));

  expect(selected).toEqual(["thr2"]);
  expect(queryByTestId("navigator-overlay") === null).toBe(true);
});

test("clicking the selected thread's glyph expands the panel", () => {
  const selected: string[] = [];
  const { getByTestId, queryByTestId } = renderNavigator({ onSelectThread: (_s, t) => selected.push(t) });

  // Selecting it again would do nothing, so the click opens the panel —
  // as a click in the strip's empty space does.
  fireEvent.click(getByTestId("navigator-strip-thread-thr1"));

  expect(selected).toEqual([]);
  expect(queryByTestId("navigator-overlay") !== null).toBe(true);
});

// --- Expanding ------------------------------------------------------------

test("the bottom-pinned chevron expands the panel", () => {
  const { getByTestId, queryByTestId } = renderNavigator();

  expect(queryByTestId("navigator-overlay") === null).toBe(true);
  fireEvent.click(getByTestId("navigator-expand"));
  expect(queryByTestId("navigator-overlay") !== null).toBe(true);
});

test("the expand and collapse toggles show the open/close-sidebar icons", () => {
  const { getByTestId } = renderNavigator();

  // A lone "›" didn't read as "show the streams panel"; the standard
  // sidebar icons do.
  expect(getByTestId("navigator-expand").querySelector("svg.lucide-panel-left-open")).not.toBeNull();
  fireEvent.click(getByTestId("navigator-expand"));
  expect(getByTestId("navigator-collapse").querySelector("svg.lucide-panel-left-close")).not.toBeNull();
});

test("a request from elsewhere (the title bar's stream name) expands the panel", () => {
  const { queryByTestId } = renderNavigator();
  act(() => requestNavigatorOpen());
  expect(queryByTestId("navigator-overlay") !== null).toBe(true);
});

test("clicking empty space in the strip expands the panel", () => {
  const { getByTestId, queryByTestId } = renderNavigator();

  // The scroll container's own background — i.e. below the last stream
  // panel. A bonus route in; the chevron is the discoverable one.
  const empty = getByTestId("navigator-strip-empty");
  fireEvent.click(empty, { target: empty });
  expect(queryByTestId("navigator-overlay") !== null).toBe(true);
});

// --- Collapsing -----------------------------------------------------------

test("a pointerdown outside the overlay collapses it so rail clicks aren't intercepted", () => {
  const { getByTestId, queryByTestId } = renderNavigator();

  openOverlay(getByTestId);
  expect(queryByTestId("navigator-overlay") !== null).toBe(true);

  // A press anywhere outside the overlay (the rail / center / tab bar)
  // must collapse it immediately — the very next click then
  // lands on the rail instead of being swallowed by the overlay.
  fireEvent.pointerDown(document.body);
  expect(queryByTestId("navigator-overlay") === null).toBe(true);
});

test("Escape collapses the expanded overlay", () => {
  const { getByTestId, queryByTestId } = renderNavigator();

  openOverlay(getByTestId);
  expect(queryByTestId("navigator-overlay") !== null).toBe(true);

  fireEvent.keyDown(document, { key: "Escape" });
  expect(queryByTestId("navigator-overlay") === null).toBe(true);
});

test("clicking an empty area inside the panel closes it", () => {
  const { getByTestId, queryByTestId } = renderNavigator();

  const panel = openOverlay(getByTestId);
  fireEvent.click(panel, { target: panel });

  expect(queryByTestId("navigator-overlay") === null).toBe(true);
});

test("clicking a control inside the panel does NOT close it", () => {
  const { getByTestId, queryByTestId } = renderNavigator();

  openOverlay(getByTestId);
  // Open the inline new-thread form from the stream row's menu, then
  // interact with its input — a control click must never dismiss.
  fireEvent.contextMenu(getByTestId("navigator-stream-row-str1"));
  fireEvent.click(getByTestId("menu-item-stream.add-thread"));

  const input = getByTestId("navigator-new-thread-input");
  fireEvent.click(input);

  expect(queryByTestId("navigator-overlay") !== null).toBe(true);
  expect(queryByTestId("navigator-new-thread-input") !== null).toBe(true);
});

test("the panel closes when the pointer moves outside its bounds", async () => {
  const { getByTestId, queryByTestId } = renderNavigator();

  const panel = openOverlay(getByTestId);
  stubPanelRect(panel);

  // Geometric, not `mouseleave`: the panel covers the rail HUD, and
  // because it's inside the wrapper's subtree the wrapper's mouseleave
  // never fires while the pointer sits over the covered region.
  fireEvent.pointerMove(document, { clientX: 40, clientY: 300 });
  fireEvent.pointerMove(document, { clientX: 400, clientY: 300 });
  await waitFor(() => expect(queryByTestId("navigator-overlay") === null).toBe(true));
});

test("opened from outside it (the title bar), the panel stays open until the pointer has been in it", async () => {
  const { getByTestId, queryByTestId } = renderNavigator();
  act(() => requestNavigatorOpen());
  stubPanelRect(getByTestId("navigator-overlay"));

  // The pointer is over the title bar, above the panel, and drifts there.
  fireEvent.pointerMove(document, { clientX: 120, clientY: -10 });
  fireEvent.pointerMove(document, { clientX: 140, clientY: -12 });
  await settle();
  expect(queryByTestId("navigator-overlay") !== null).toBe(true);

  // Once it has been in the panel, leaving it closes it as usual.
  fireEvent.pointerMove(document, { clientX: 100, clientY: 200 });
  fireEvent.pointerMove(document, { clientX: 400, clientY: 300 });
  await waitFor(() => expect(queryByTestId("navigator-overlay") === null).toBe(true));
});

test("a pointer still inside the panel keeps it open", async () => {
  const { getByTestId, queryByTestId } = renderNavigator();

  const panel = openOverlay(getByTestId);
  stubPanelRect(panel);

  fireEvent.pointerMove(document, { clientX: 120, clientY: 300 });
  await act(settle);

  expect(queryByTestId("navigator-overlay") !== null).toBe(true);
});

test("the panel stays open while a form is active even if the pointer leaves", async () => {
  const { getByTestId, queryByTestId } = renderNavigator();

  const panel = openOverlay(getByTestId);
  stubPanelRect(panel);

  fireEvent.contextMenu(getByTestId("navigator-stream-row-str1"));
  fireEvent.click(getByTestId("menu-item-stream.add-thread"));

  // Mid-new-thread the user is committed to an action inside the panel —
  // an overshoot with the mouse must not throw their typing away.
  fireEvent.pointerMove(document, { clientX: 400, clientY: 300 });
  await act(settle);

  expect(queryByTestId("navigator-overlay") !== null).toBe(true);
  expect(queryByTestId("navigator-new-thread-input") !== null).toBe(true);
});

// --- "Mark with…": the person's colour for a thread's tab ----------------

/** Open a thread row's right-click menu inside the expanded overlay. */
async function openThreadMenu(
  getByTestId: (id: string) => HTMLElement,
  threadId: string,
) {
  openOverlay(getByTestId);
  fireEvent.contextMenu(getByTestId(`navigator-thread-row-${threadId}`));
  // A thread's menu opens once the daemon has said which commands about it apply.
  await waitFor(() => getByTestId("menu-item-thread.mark"));
}

test("a thread's menu offers 'Mark with…': what it does, five colours and None", async () => {
  const { getByTestId } = renderNavigator({ onMarkThread: () => {} });
  await openThreadMenu(getByTestId, "thr1");

  const mark = getByTestId("menu-item-thread.mark");
  expect(mark.textContent).toContain("Mark with…");
  fireEvent.click(mark);

  expect(getByTestId("context-submenu-header").textContent).toMatch(
    /colour on the thread's tab.*changes nothing else/,
  );
  for (const colour of ["amber", "red", "green", "blue", "violet", "none"]) {
    expect(getByTestId(`menu-item-thread.mark.${colour}`)).toBeTruthy();
  }
  // The current mark is checked.
  expect(getByTestId("menu-item-thread.mark.amber").textContent).toContain("✓");
  expect(getByTestId("menu-item-thread.mark.red").textContent).not.toContain("✓");
});

test("choosing a colour marks the thread; None clears it", async () => {
  const marked: [string, string | null][] = [];
  const { getByTestId, queryByTestId } = renderNavigator({ onMarkThread: (id, m) => marked.push([id, m]) });

  await openThreadMenu(getByTestId, "thr2");
  fireEvent.click(getByTestId("menu-item-thread.mark"));
  fireEvent.click(getByTestId("menu-item-thread.mark.violet"));
  // Choosing closes the menu.
  await waitFor(() => expect(queryByTestId("menu-item-thread.mark") === null).toBe(true));
  fireEvent.contextMenu(getByTestId("navigator-thread-row-thr1"));
  fireEvent.click(await waitFor(() => getByTestId("menu-item-thread.mark")));
  fireEvent.click(getByTestId("menu-item-thread.mark.none"));

  expect(marked).toEqual([["thr2", "violet"], ["thr1", null]]);
});

// --- Right-click on the strip's icons ---------------------------------------

test("right-clicking a thread icon in the strip opens its row menu, headed by its title", async () => {
  const { getByTestId, queryByTestId } = renderNavigator({ onMarkThread: () => {} });

  fireEvent.contextMenu(getByTestId("navigator-strip-thread-thr2"));
  await waitFor(() => getByTestId("context-menu-header"));

  // The icon shows only initials, so the menu names the thread.
  expect(getByTestId("context-menu-header").textContent).toBe("Research");
  // The same items as the expanded row's menu.
  expect(getByTestId("menu-item-thread.mark")).toBeTruthy();
  expect(getByTestId("menu-item-thread.rename")).toBeTruthy();
  expect(getByTestId("menu-item-thread.settings")).toBeTruthy();
  expect(getByTestId("menu-item-thread.close")).toBeTruthy();
  // Sessions start from the thread's own page, not its menu.
  expect(queryByTestId("menu-item-thread.new-session") === null).toBe(true);
  // Right-click opens a menu, not the panel.
  expect(queryByTestId("navigator-overlay") === null).toBe(true);
});

test("right-clicking a stream icon in the strip opens the stream's menu, headed by its title", () => {
  const { getByTestId } = renderNavigator();

  fireEvent.contextMenu(getByTestId("navigator-strip-stream-str1"));

  expect(getByTestId("context-menu-header").textContent).toBe("Main");
  expect(getByTestId("menu-item-stream.add-thread")).toBeTruthy();
  expect(getByTestId("menu-item-stream.rename")).toBeTruthy();
  expect(getByTestId("menu-item-stream.settings")).toBeTruthy();
});

test("Rename from a strip icon's menu opens the panel with the rename field", async () => {
  const { getByTestId, queryByTestId } = renderNavigator({ onRenameThread: () => {} });

  fireEvent.contextMenu(getByTestId("navigator-strip-thread-thr2"));
  fireEvent.click(await waitFor(() => getByTestId("menu-item-thread.rename")));

  expect(queryByTestId("navigator-overlay") !== null).toBe(true);
  expect(getByTestId("navigator-thread-row-thr2").querySelector("input")).not.toBeNull();
});

test("the expanded rows' menus are headed by the name too", async () => {
  const { getByTestId } = renderNavigator();
  openOverlay(getByTestId);
  fireEvent.contextMenu(getByTestId("navigator-thread-row-thr2"));
  expect(await waitFor(() => getByTestId("menu-item-thread.rename"))).toBeTruthy();
  expect(getByTestId("context-menu-header").textContent).toBe("Research");
});

test("a menu request from elsewhere (the title bar) opens that row's menu, headed by its name", async () => {
  const marked: string[] = [];
  const { getByTestId, queryByTestId } = renderNavigator({ onMarkThread: (id) => marked.push(id) });

  act(() => requestNavigatorMenu({ kind: "thread", id: "thr2", x: 200, y: 15 }));
  await waitFor(() => getByTestId("context-menu-header"));
  expect(getByTestId("context-menu-header").textContent).toBe("Research");
  fireEvent.click(getByTestId("menu-item-thread.mark"));
  fireEvent.click(getByTestId("menu-item-thread.mark.green"));
  expect(marked).toEqual(["thr2"]);

  act(() => requestNavigatorMenu({ kind: "stream", id: "str1", x: 120, y: 14 }));
  expect(getByTestId("context-menu-header").textContent).toBe("Main");
  expect(getByTestId("menu-item-stream.add-thread")).toBeTruthy();
  // A menu, not the panel.
  expect(queryByTestId("navigator-overlay") === null).toBe(true);
});

test("streams are inverted tiles and threads indented tabs, tied by a guide line", () => {
  const { getByTestId } = renderNavigator();
  const glyph = (rowId: string) =>
    getByTestId(rowId).querySelector("[data-glyph]") as HTMLElement;

  // Tabs coming out of the window's left edge: rounded on the right only.
  const stream = glyph("navigator-strip-stream-str1");
  expect(stream.dataset.glyph).toBe("stream");
  // The guide line's grey with dark text; rounded only at the stack's top.
  expect(stream.style.background).toBe("var(--text-muted)");
  expect(stream.style.color).toBe("var(--text-on-stream-tile)");
  expect(stream.style.borderRadius).toBe("0px 6px 0px 0px");

  // A stream's threads are tabs butted up against each other: each fills
  // its row, and only the last closes the stack along its bottom.
  const writer = glyph("navigator-strip-thread-thr1");
  const queued = glyph("navigator-strip-thread-thr2");
  for (const [rowId, t] of [
    ["navigator-strip-thread-thr1", writer],
    ["navigator-strip-thread-thr2", queued],
  ] as const) {
    expect(t.dataset.glyph).toBe("thread");
    expect(t.style.height).toBe(getByTestId(rowId).style.height);
  }
  // Flat where another tab sits next to it; the last rounds the bottom.
  expect(writer.style.borderRadius).toBe("0px");
  expect(queued.style.borderRadius).toBe("0px 0px 6px");
  expect(writer.style.borderWidth).toBe("0px 1px 1px 0px");
  expect(queued.style.borderWidth).toBe("0px 1px 1px 0px");
  // A marked thread is not outlined like the selection: a corner fold in
  // its mark's colour sits in its top-left corner, at the window's edge;
  // an unmarked thread has none.
  const mark = writer.querySelector("[data-testid=navigator-thread-mark]") as HTMLElement;
  expect(mark.getAttribute("title")).toBe("Marked amber");
  expect(mark.style.color).toBe("var(--thread-mark-amber)");
  expect(mark.style.top).toBe("0px");
  expect(mark.style.left).toBe("0px");
  expect(queued.querySelector("[data-testid=navigator-thread-mark]")).toBeNull();
  // A grey divider in the guide line's colour falls between stacked tabs,
  // along each one's bottom but the last's, so none sits under the
  // stream's tab; the outer right and bottom edges keep their frame.
  // (The DOM folds the left side, equal to the right, away.)
  expect(writer.style.borderColor).toBe("transparent var(--border-strong) var(--text-muted)");
  expect(writer.style.borderTopWidth).toBe("0px");
  expect(queued.style.borderColor).toBe("var(--border-strong)");
  // The column behind the tabs is one colour: the app's.
  expect(getByTestId("navigator-strip").style.background).toBe("var(--surface-app)");

  // The guide runs from the stream through its threads, ending at the last.
  const guide = (rowId: string) =>
    getByTestId(rowId).querySelector("[data-guide]")?.getAttribute("data-guide") ?? null;
  expect(guide("navigator-strip-stream-str1")).toBe("stream");
  expect(guide("navigator-strip-thread-thr1")).toBe("mid");
  expect(guide("navigator-strip-thread-thr2")).toBe("last");
  // The guide runs flush with the stream tab's right edge.
  const guideLine = getByTestId("navigator-strip-stream-str1").querySelector("[data-guide] > span") as HTMLElement;
  const streamGlyph = getByTestId("navigator-strip-stream-str1").querySelector("[data-glyph]") as HTMLElement;
  expect(Number.parseInt(guideLine.style.right)).toBe(40 - Number.parseInt(streamGlyph.style.width));

  // No line between the strip and the HUD rail.
  expect(getByTestId("navigator-strip").style.borderRightWidth).toBe("");

  // The panel draws the same, so its rows stay lined up with the strip's.
  openOverlay(getByTestId);
  // There a second tab of the same colour carries the title.
  const streamTitle = getByTestId("navigator-stream-row-str1").querySelector('[data-testid="navigator-tab-title"]') as HTMLElement;
  expect(streamTitle.textContent).toContain("Main");
  expect(streamTitle.style.background).toBe("var(--text-muted)");
  expect(streamTitle.style.flexGrow).toBe("1");
  const threadRow = getByTestId("navigator-thread-row-thr2");
  const threadTitle = threadRow.querySelector('[data-testid="navigator-tab-title"]') as HTMLElement;
  expect(threadTitle.textContent).toContain("Research");
  expect(threadTitle.style.flexGrow).toBe("1");
  // The abbreviation stays in its own tab, the strip's.
  expect((threadRow.querySelector("[data-glyph]") as HTMLElement).textContent).toBe("Re");
  expect(guide("navigator-stream-row-str1")).toBe("stream");
  expect(guide("navigator-thread-row-thr2")).toBe("last");
  expect(
    (getByTestId("navigator-thread-row-thr1").querySelector("[data-glyph]") as HTMLElement).dataset.glyph,
  ).toBe("thread");
});

// The panel draws what the strip draws, then the same thing again for the
// title: the abbreviation's tab, the gap, the title's tab, the gap, the guide.
test("the panel keeps the strip's tab, gap and bar, and repeats them after the title", () => {
  const { container, getByTestId } = renderNavigator();
  const strip = getByTestId("navigator-strip");
  const fills = (root: Element) => root.querySelectorAll('[data-testid="navigator-selected-fill"]');
  expect(fills(strip)).toHaveLength(1);
  const stripTab = getByTestId("navigator-strip-thread-thr1").querySelector("[data-glyph]") as HTMLElement;
  expect(stripTab.style.boxShadow).toBe("");

  openOverlay(getByTestId);
  const overlay = getByTestId("navigator-overlay");
  // Behind the gaps, the same dark the strip has.
  expect(overlay.style.background).toBe("var(--surface-app)");
  // One bar beside the abbreviation, one beside the title.
  expect(fills(overlay)).toHaveLength(2);
  expect(container.querySelectorAll('[data-testid="navigator-selected-fill"]')).toHaveLength(3);

  const row = getByTestId("navigator-thread-row-thr1");
  const tab = row.querySelector("[data-glyph]") as HTMLElement;
  const gap = row.querySelector('[data-testid="navigator-tab-gap"]') as HTMLElement;
  const title = row.querySelector('[data-testid="navigator-tab-title"]') as HTMLElement;
  // The abbreviation's tab is the strip's tab, the same width and no bar inside.
  expect(tab.style.width).toBe(stripTab.style.width);
  expect(tab.style.boxShadow).toBe("");
  expect(tab.nextElementSibling).toBe(gap);
  expect(gap.nextElementSibling).toBe(title);
  expect(gap.style.width).toBe("5px");
  expect(gap.querySelector('[data-testid="navigator-selected-fill"]')).not.toBeNull();
  expect(title.style.backgroundColor).toBe(tab.style.backgroundColor);

  // An unselected thread has the gap too, with no bar in it.
  const lastRow = getByTestId("navigator-thread-row-thr2");
  const other = lastRow.querySelector('[data-testid="navigator-tab-gap"]') as HTMLElement;
  expect(other.style.width).toBe("5px");
  expect(other.childElementCount).toBe(0);
  // The last thread's corner curves at the row's end only, not on its abbreviation.
  const lastStrip = getByTestId("navigator-strip-thread-thr2").querySelector("[data-glyph]") as HTMLElement;
  expect(lastStrip.style.borderRadius).toContain("6px");
  expect((lastRow.querySelector("[data-glyph]") as HTMLElement).style.borderRadius).not.toContain("6px");
  expect((lastRow.querySelector('[data-testid="navigator-tab-title"]') as HTMLElement).style.borderRadius).toContain("6px");

  // A stream's row is one tab, with no gap and a curve only at its end.
  const stream = getByTestId("navigator-stream-row-str1");
  expect(stream.querySelector('[data-testid="navigator-tab-gap"]')).toBeNull();
  const streamTabs = stream.querySelectorAll("[data-glyph]");
  expect(streamTabs).toHaveLength(1);
  expect(streamTabs[0]!.textContent).toContain("Main");
  expect((streamTabs[0] as HTMLElement).style.borderRadius).toContain("6px");
  // A thin dark line carries the thread rows' gap up through the header, and
  // the abbreviation stays at the strip's width, so it doesn't move.
  const streamAbbreviation = stream.querySelector('[data-testid="navigator-stream-abbreviation"]') as HTMLElement;
  const stripStream = getByTestId("navigator-strip-stream-str1").querySelector("[data-glyph]") as HTMLElement;
  expect(streamAbbreviation.style.width).toBe(stripStream.style.width);
  const headerLine = stream.querySelector('[data-testid="navigator-stream-divider"]') as HTMLElement;
  expect(headerLine.style.left).toBe("33px");
  expect(headerLine.style.width).toBe("1px");
  expect(headerLine.style.background).toBe("var(--surface-app)");

  // The line between stacked threads runs on through the gap; the last has none.
  expect(gap.style.borderBottomWidth).toBe("1px");
  expect(gap.style.borderBottomColor).toBe("var(--text-muted)");
  expect(gap.style.boxSizing).toBe("border-box");
  expect(other.style.borderBottomWidth).toBe("");
});

test("a stream's menu has Open In ▸ Terminal for this window's stream", () => {
  const opened: string[] = [];
  setOpenInHost({ worktree: "/w", openTerminalAt: (d) => opened.push(d) });
  try {
    const { getByTestId } = renderNavigator({ streams: [{ ...STREAM, worktree_path: "/w" } as Stream] });
    fireEvent.contextMenu(getByTestId("navigator-strip-stream-str1"));
    fireEvent.click(getByTestId("menu-item-open-in"));
    fireEvent.click(getByTestId("menu-item-open-in.terminal"));
    expect(opened).toEqual(["/w"]);
  } finally {
    setOpenInHost(null);
  }
});

/** A drag's data, as the browser keeps it between dragstart and drop. */
function dataTransfer() {
  const data: Record<string, string> = {};
  return {
    setData: (key: string, value: string) => {
      data[key] = value;
    },
    getData: (key: string) => data[key] ?? "",
    get types() {
      return Object.keys(data);
    },
    effectAllowed: "",
    dropEffect: "",
  };
}

/** A drag event at `clientY`: happy-dom has no DragEvent, so the plain
 *  Event it makes drops the pointer's place unless it is set on it. */
function dragAt(kind: "dragEnter" | "dragOver" | "drop", el: HTMLElement, dt: unknown, clientY: number) {
  const e = createEvent[kind](el, { dataTransfer: dt });
  Object.defineProperty(e, "clientY", { value: clientY });
  fireEvent(el, e);
}

/** A row 20px high at y 100: its top half is y < 110. */
function giveRowRect(el: HTMLElement) {
  el.getBoundingClientRect = () =>
    ({ top: 100, bottom: 120, height: 20, left: 0, right: 200, width: 200, x: 0, y: 100, toJSON() {} }) as DOMRect;
}

test("each thread row in the panel ends in a move handle; a stream row has none", () => {
  const { getByTestId, queryByTestId } = renderNavigator({ onMoveThread: () => {} });
  openOverlay(getByTestId);
  for (const id of ["thr1", "thr2"]) {
    const row = getByTestId(`navigator-thread-row-${id}`);
    const handle = getByTestId(`navigator-thread-move-${id}`);
    expect(handle.getAttribute("draggable")).toBe("true");
    expect(row.lastElementChild?.contains(handle) || row.lastElementChild === handle).toBe(true);
  }
  expect(queryByTestId("navigator-stream-move-str1")).toBeNull();
});

test("dragging a thread shows the line it will go in, and a drop moves it there", async () => {
  const moves: Array<[string, string | null]> = [];
  const { getByTestId, queryByTestId } = renderNavigator({ onMoveThread: (t, b) => void moves.push([t, b]) });
  openOverlay(getByTestId);
  const dt = dataTransfer();
  fireEvent.dragStart(getByTestId("navigator-thread-move-thr2"), { dataTransfer: dt });
  const target = getByTestId("navigator-thread-row-thr1");
  giveRowRect(target);
  dragAt("dragEnter", target, dt, 104);
  dragAt("dragOver", target, dt, 104);
  await waitFor(() => getByTestId("navigator-thread-drop-line-thr1-before"));
  // The lower half: the line moves below the row.
  dragAt("dragOver", target, dt, 116);
  await waitFor(() => getByTestId("navigator-thread-drop-line-thr1-after"));
  expect(queryByTestId("navigator-thread-drop-line-thr1-before")).toBeNull();
  dragAt("dragOver", target, dt, 104);
  dragAt("drop", target, dt, 104);
  expect(moves).toEqual([["thr2", "thr1"]]);
  await waitFor(() => expect(queryByTestId("navigator-thread-drop-line-thr1-before") === null).toBe(true));
});

test("a drop where the thread already is moves nothing", () => {
  const moves: Array<[string, string | null]> = [];
  const { getByTestId } = renderNavigator({ onMoveThread: (t, b) => void moves.push([t, b]) });
  openOverlay(getByTestId);
  const dt = dataTransfer();
  fireEvent.dragStart(getByTestId("navigator-thread-move-thr2"), { dataTransfer: dt });
  const target = getByTestId("navigator-thread-row-thr1");
  giveRowRect(target);
  dragAt("dragOver", target, dt, 116);
  dragAt("drop", target, dt, 116);
  expect(moves).toEqual([]);
});

test("a drag from outside the navigator shows no line and moves nothing", async () => {
  const moves: Array<[string, string | null]> = [];
  const { getByTestId, queryByTestId } = renderNavigator({ onMoveThread: (t, b) => void moves.push([t, b]) });
  openOverlay(getByTestId);
  const dt = dataTransfer();
  dt.setData("text/plain", "hello");
  const target = getByTestId("navigator-thread-row-thr1");
  giveRowRect(target);
  dragAt("dragOver", target, dt, 104);
  dragAt("drop", target, dt, 104);
  expect(queryByTestId("navigator-thread-drop-line-thr1-before")).toBeNull();
  expect(moves).toEqual([]);
});

test("Enter in a strip icon's menu is the item's: the icon under it switches nothing", async () => {
  const selected: unknown[] = [];
  const { getByTestId } = renderNavigator({ onSelectThread: (...a: unknown[]) => void selected.push(a) });
  fireEvent.contextMenu(getByTestId("navigator-strip-thread-thr2"));
  const item = await waitFor(() => getByTestId("menu-item-thread.rename"));
  expect(fireEvent.keyDown(item, { key: "Enter" })).toBe(true);
  expect(selected).toEqual([]);
});
