import { afterAll, afterEach, beforeEach, expect, mock, test } from "bun:test";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";

// The shown thread's tabs: opening, switching and closing a tab, the tab
// cap, and a new thread's first tabs.

const opening = { tabs: [{ id: "oxplow:oxplow/page?page=new-session" }] };
let openings = 0;
mock.module("../newThreadSession.js", () => ({
  newThreadOpening: async () => {
    openings += 1;
    return opening;
  },
}));
// What the daemon has stored for this device (a test sets it).
let stored: Array<{ threadId: string; sessionJson: string; revision: number }> = [];
const realOpenFiles = { ...(await import("../editor/openFiles.js")) };
const realWatch = { ...(await import("../watchFileEvents.js")) };
const realToasts = { ...(await import("../components/toastStore.js")) };
const realApiForTabs = { ...(await import("../api.js")) }; // a copy: `mock.module` patches a loaded module in place
mock.module("../api.js", () => ({
  ...realApiForTabs,
  // This device has no stored tabs yet; saves are kept nowhere.
  listTabSessions: async () => stored,
  saveTabSession: async () => ({ saved: true, revision: 1 }),
  forgetTabSession: async () => {},
}));
// The window's buffers over a disk and models in memory, and what the event
// log says of the worktree's files.
const disk: Record<string, string> = {};
const models: Record<string, { setValue(text: string): void }> = {};
const { createBufferStore, isDirty } = await import("../editor/buffers.js");
const buffers = createBufferStore({
  read: async (_s, path) => (path in disk ? { text: disk[path]!, readOnly: null } : null),
  save: async (_s, path, content) => void (disk[path] = content),
  model: async (_s, path, text) => {
    const heard = new Set<() => void>();
    const model = {
      getValue: () => text,
      setValue: (next: string) => {
        text = next;
        for (const cb of heard) cb();
      },
      onDidChangeContent: (cb: () => void) => {
        heard.add(cb);
        return { dispose: () => void heard.delete(cb) };
      },
      dispose: () => {},
    };
    models[path] = model;
    return model;
  },
});
mock.module("../editor/openFiles.js", () => ({ buffers }));
let fileEvent: (event: import("../fileEvents.js").FileEvent) => void = () => {};
const following = new Set<string>();
mock.module("../watchFileEvents.js", () => ({
  watchFileEvents: (stream: string, on: typeof fileEvent) => {
    following.add(stream);
    fileEvent = on;
    return () => void following.delete(stream);
  },
}));
const toasts: { message: string; onUndo?: () => void }[] = [];
mock.module("../components/toastStore.js", () => ({
  ...realToasts,
  showToast: (t: (typeof toasts)[number]) => void toasts.push(t),
}));
const { HOME_TAB, useWindowTabs } = await import("./useWindowTabs.js");
const { back, MAX_PAGE_TABS, navigate } = await import("../tabs/session.js");
const { fileRef } = await import("../tabs/pageRefs.js");

const page = (n: number) => ({ id: `oxplow:oxplow/page?page=e2e/item&uri=${n}` });
type Sessions = Parameters<typeof useWindowTabs>[0]["selectedThreadSessions"];

function setup(selectedThreadSessions: Sessions) {
  return renderHook(() =>
    useWindowTabs({ selectedThreadId: "thr1", stream: null, streams: [], threadStates: {}, selectedThreadSessions }),
  );
}

beforeEach(() => {
  openings = 0;
});
afterEach(() => {
  cleanup();
  buffers.retainOnly([]);
  toasts.length = 0;
});
afterAll(() => {
  mock.module("../editor/openFiles.js", () => realOpenFiles);
  mock.module("../watchFileEvents.js", () => realWatch);
  mock.module("../components/toastStore.js", () => realToasts);
});

test("an opened tab becomes active, another can be chosen, and a closed one goes with its title", () => {
  const hook = setup(null);
  expect(hook.result.current.centerActive).toBe(HOME_TAB);
  act(() => hook.result.current.openTab(page(1)));
  act(() => hook.result.current.openTab(page(2)));
  expect(hook.result.current.centerActive).toBe(page(2).id);
  act(() => hook.result.current.setCenterActive(page(1).id));
  expect(hook.result.current.centerActive).toBe(page(1).id);
  act(() => hook.result.current.setPageTitle(page(1).id, "One"));
  act(() => hook.result.current.closePageTab(page(1).id));
  expect(hook.result.current.threadPageTabs.thr1.map((t) => t.id)).toEqual([page(2).id]);
  expect(hook.result.current.pageTitles[page(1).id]).toBeUndefined();
});

test("past the tab cap the least recently used page tab closes", () => {
  const hook = setup(null);
  for (let n = 1; n <= MAX_PAGE_TABS + 1; n += 1) act(() => hook.result.current.openTab(page(n)));
  const ids = hook.result.current.threadPageTabs.thr1.map((t) => t.id);
  expect(ids).toHaveLength(MAX_PAGE_TABS);
  expect(ids).not.toContain(page(1).id);
});

test("a thread first seen with no agent session opens a new thread's first tabs", async () => {
  const hook = setup([]);
  await waitFor(() => expect(hook.result.current.threadPageTabs.thr1?.map((t) => t.id)).toEqual([opening.tabs[0].id]));
  expect(openings).toBe(1);
  expect(hook.result.current.openingThread).toBeNull();
});

test("with no tab chosen the thread's home tab shows: its first agent session's, else its first tab", () => {
  const hook = setup(null);
  act(() => hook.result.current.openTab(page(1)));
  act(() => hook.result.current.openTab({ id: "oxplow:oxplow/agent_session?id=ses1", pinned: true }));
  act(() => hook.result.current.setCenterActive(HOME_TAB));
  expect(hook.result.current.centerActive).toBe(HOME_TAB);
  expect(hook.result.current.effectiveCenterActive).toBe("oxplow:oxplow/agent_session?id=ses1");
});

test("a thread whose stored tabs name a session closed elsewhere keeps its page tabs", async () => {
  const { serializeSession, open: openTab, emptySession } = await import("../tabs/session.js");
  let session = openTab(emptySession(), { ref: { id: "oxplow:oxplow/agent_session?id=ses1", pinned: true } }, { pinned: true });
  session = openTab(session, { ref: page(1) });
  stored = [{ threadId: "thr1", sessionJson: serializeSession(session), revision: 1 }];
  try {
    // The session closed on another device: the thread has none open.
    const hook = setup([{ id: "ses2" } as never]);
    await waitFor(() => expect(hook.result.current.sessionsLoaded).toBe(true));
    await waitFor(() => expect(hook.result.current.threadPageTabs.thr1?.map((t) => t.id)).toContain(page(1).id));
    expect(hook.result.current.threadPageTabs.thr1?.map((t) => t.id)).not.toContain("oxplow:oxplow/agent_session?id=ses1");
  } finally {
    stored = [];
  }
});

// A tab beside the active one (the agent's session beside its page): by its
// id, none for an id no tab shows, and none once it is the active tab.
test("a tab can be shown beside the active one", () => {
  const hook = setup(null);
  act(() => hook.result.current.openTab(page(1)));
  act(() => hook.result.current.openTab(page(2)));
  act(() => hook.result.current.setCenterBeside(page(1).id));
  expect(hook.result.current.centerBeside).toBe(page(1).id);
  act(() => hook.result.current.setCenterActive(page(1).id));
  expect(hook.result.current.centerBeside).toBeNull();
  act(() => hook.result.current.setCenterBeside(page(2).id));
  act(() => hook.result.current.setCenterBeside(null));
  expect(hook.result.current.centerBeside).toBeNull();
  act(() => hook.result.current.setCenterBeside("oxplow:oxplow/page?page=nope"));
  expect(hook.result.current.centerBeside).toBeNull();
});

// A tab's setter is made for it and kept while it is open; closing it
// forgets the setter with the title.
test("a closed tab's editing setter is forgotten", () => {
  const hook = setup(null);
  act(() => hook.result.current.openTab(page(1)));
  const first = hook.result.current.editingSetterFor(page(1).id);
  expect(hook.result.current.editingSetterFor(page(1).id)).toBe(first);
  act(() => hook.result.current.closePageTab(page(1).id));
  expect(hook.result.current.editingSetterFor(page(1).id)).not.toBe(first);
});

// Unsaved edits: they go with their file, and however their last tab goes
// they can be had back.

const str1 = { id: "str1", worktree_path: "/w" } as import("../api.js").Stream;
const withThreads = (...ids: string[]) =>
  ({ str1: { selectedThreadId: ids[0], threads: ids.map((id) => ({ id })) } }) as unknown as Parameters<typeof useWindowTabs>[0]["threadStates"];

/** The window on `thr1`, with `path` open in a tab and edited. */
async function editing(path: string) {
  disk[path] = "disk";
  const hook = renderHook(
    (p: { threadStates: ReturnType<typeof withThreads> }) =>
      useWindowTabs({ selectedThreadId: "thr1", stream: str1, streams: [str1], selectedThreadSessions: null, ...p }),
    { initialProps: { threadStates: withThreads("thr1", "thr2") } },
  );
  await act(async () => {});
  await act(async () => void (await buffers.open(str1, path)));
  act(() => hook.result.current.openTab(fileRef(path)));
  act(() => models[path]!.setValue("my edits"));
  return hook;
}
const drafts = () => buffers.list("str1").filter(isDirty).map((b) => `${b.path}=${b.draft}`);
const tabIds = (hook: Awaited<ReturnType<typeof editing>>) => hook.result.current.threadPageTabs.thr1!.map((t) => t.id);
const slot = (hook: Awaited<ReturnType<typeof editing>>) => hook.result.current.sessions.thr1!.tabs[0]!.slot;

test("a renamed file's tab and unsaved edits go with it", async () => {
  const hook = await editing("src/a.ts");
  act(() => hook.result.current.openTab(page(1)));
  await act(async () => fileEvent({ kind: "renamed", from: "src", to: "lib" }));
  expect(tabIds(hook)).toEqual([fileRef("lib/a.ts").id, page(1).id]);
  act(() => hook.result.current.setCenterActive(fileRef("lib/a.ts").id));
  expect(drafts()).toEqual(["lib/a.ts=my edits"]);
  expect(toasts).toEqual([]);
  act(() => hook.result.current.closePageTab(fileRef("lib/a.ts").id));
  expect(following.size).toBe(0);
});

test("closing a tab with unsaved edits offers them back, also when they are a step back", async () => {
  const hook = await editing("b.ts");
  act(() => hook.result.current.updateSession("thr1", (s) => navigate(s, slot(hook), { ref: page(2) })));
  expect(drafts()).toEqual(["b.ts=my edits"]);
  act(() => hook.result.current.closePageTab(page(2).id));
  expect(drafts()).toEqual([]);
  expect(toasts.map((t) => t.message)).toEqual(['Closed "b.ts" with unsaved changes.']);
  await act(async () => {
    toasts[0]!.onUndo!();
    await Bun.sleep(0);
  });
  expect(drafts()).toEqual(["b.ts=my edits"]);
  expect(tabIds(hook)).toEqual([fileRef("b.ts").id]);
});

test("the edits of a tab closed in another stream come back there, not in the one shown", async () => {
  disk["e.ts"] = "disk";
  const str2 = { id: "str2", worktree_path: "/w2" } as import("../api.js").Stream;
  const threadStates = {
    ...withThreads("thr1"),
    str2: { selectedThreadId: "thr9", threads: [{ id: "thr8" }, { id: "thr9" }] },
  } as unknown as ReturnType<typeof withThreads>;
  const hook = renderHook(
    (p: { selectedThreadId: string; stream: typeof str1 }) =>
      useWindowTabs({ streams: [str1, str2], selectedThreadSessions: null, threadStates, ...p }),
    { initialProps: { selectedThreadId: "thr9", stream: str2 } },
  );
  await act(async () => {});
  await act(async () => void (await buffers.open(str2, "e.ts")));
  act(() => hook.result.current.openTab(fileRef("e.ts")));
  act(() => models["e.ts"]!.setValue("my edits"));
  act(() => hook.result.current.closePageTab(fileRef("e.ts").id));
  hook.rerender({ selectedThreadId: "thr1", stream: str1 });
  await act(async () => {
    toasts[0]!.onUndo!();
    await Bun.sleep(0);
  });
  expect(hook.result.current.threadPageTabs.thr1 ?? []).toEqual([]);
  expect(hook.result.current.threadPageTabs.thr9!.map((t) => t.id)).toEqual([fileRef("e.ts").id]);
  expect(buffers.list("str2").filter(isDirty)).toHaveLength(1);
});

test("a step forward dropped by another link offers its unsaved edits back", async () => {
  const hook = await editing("c.ts");
  act(() =>
    hook.result.current.updateSession("thr1", (s) => {
      const t = slot(hook);
      const there = { ...s, tabs: s.tabs.map((tab) => ({ ...tab, entries: [{ ref: page(3) }, ...tab.entries], at: 1 })) };
      return navigate(back(there, t), t, { ref: page(4) });
    }),
  );
  expect(toasts).toHaveLength(1);
});

test("the tab cap spares a tab that leads back to unsaved edits", async () => {
  const hook = await editing("d.ts");
  act(() => hook.result.current.updateSession("thr1", (s) => navigate(s, slot(hook), { ref: page(100) })));
  for (let n = 1; n <= MAX_PAGE_TABS + 1; n += 1) act(() => hook.result.current.openTab(page(n)));
  expect(tabIds(hook)).toContain(page(100).id);
  expect(drafts()).toEqual(["d.ts=my edits"]);
});

test("a closed thread's stored file tabs keep no buffer", async () => {
  const hook = await editing("e.ts");
  act(() =>
    hook.result.current.updateSession("thr2", (s) => ({ ...s, tabs: [{ slot: "t1", at: 0, entries: [{ ref: fileRef("z.ts") }] }] })),
  );
  hook.rerender({ threadStates: withThreads("thr1") });
  act(() => hook.result.current.closePageTab(fileRef("e.ts").id));
  expect(buffers.get("str1", "e.ts")).toBeUndefined();
});
