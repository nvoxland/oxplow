import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";

// The window's openers over its tabs: a page opens a tab, a working-tree
// file opens only once its buffer reads (a missing one says so), and a
// page opened in a tab is a step Back returns from.

const realOpenFiles = { ...(await import("../editor/openFiles.js")) }; // a copy: `mock.module` patches a loaded module in place
const missing = new Set<string>();
mock.module("../editor/openFiles.js", () => ({
  ...realOpenFiles,
  buffers: {
    ...realOpenFiles.buffers,
    open: async (_stream: unknown, path: string) =>
      missing.has(path) ? { state: "missing" } : { state: "ready" },
  },
}));
mock.module("../workspaceFiles.js", () => ({
  // As the daemon answers: a path outside the workspace is refused.
  isWorkspaceDir: async (_stream: string, path: string) => {
    if (path.startsWith("/")) throw new Error(`\`${path}\` isn't a folder inside the workspace`);
    return false;
  },
}));
const realApiForTabs = { ...(await import("../api.js")) }; // a copy: `mock.module` patches a loaded module in place
mock.module("../api.js", () => ({
  ...realApiForTabs,
  // This device has no stored tabs yet; saves are kept nowhere.
  listTabSessions: async () => [],
  saveTabSession: async () => ({ saved: true, revision: 1 }),
  forgetTabSession: async () => {},
}));
let sessionRead: Promise<void> = Promise.resolve();
const realAgentSessions = { ...(await import("../agentSessions.js")) }; // a copy: `mock.module` patches a loaded module in place
mock.module("../agentSessions.js", () => ({
  ...realAgentSessions,
  readThreadSessions: async () => {
    await sessionRead;
    return { sessions: [{ id: "ses9" }] };
  },
}));
const { useWindowTabs } = await import("./useWindowTabs.js");
const { useWindowOpeners } = await import("./useWindowOpeners.js");

const stream = { id: "str1", title: "s", branch: "main", created_at: "1", worktree_path: "/w" } as never;
const thread = { id: "thr1", title: "t" } as never;
const page = (n: number) => ({ id: `oxplow:oxplow/page?page=e2e/item&uri=${n}` });

function setup() {
  const errors: Array<string | null> = [];
  const hook = renderHook(() => {
    const tabs = useWindowTabs({ selectedThreadId: "thr1", stream, streams: [], threadStates: {}, selectedThreadSessions: null });
    const openers = useWindowOpeners({
      stream,
      selectedThread: thread,
      selectedThreadSessions: null,
      setError: (e) => errors.push(e),
      streams: {
        threadStatesRef: { current: {} },
        selectThread: async () => {},
        streamCreated: async () => {},
        switchStream: async () => {},
      },
      tabs,
    });
    return { tabs, openers };
  });
  return { hook, errors };
}

beforeEach(() => {
  missing.clear();
});
afterEach(() => {
  sessionRead = Promise.resolve();
  cleanup();
});

test("a page opens its tab, and the opener ref reaches the same opener", async () => {
  const { hook } = setup();
  act(() => hook.result.current.openers.handleOpenPage(page(1)));
  expect(hook.result.current.tabs.centerActive).toBe(page(1).id);
  await waitFor(() => expect(hook.result.current.openers.handleOpenPageRef.current).not.toBeNull());
  act(() => hook.result.current.openers.handleOpenPageRef.current!(page(2)));
  expect(hook.result.current.tabs.centerActive).toBe(page(2).id);
});

test("a working-tree file opens once its buffer reads; a missing one opens nothing and says so", async () => {
  const { hook, errors } = setup();
  missing.add("gone.txt");
  await act(() => hook.result.current.openers.handleOpenFile("gone.txt"));
  expect(hook.result.current.tabs.threadPageTabs.thr1 ?? []).toEqual([]);
  expect(errors).toContain("File not found: gone.txt");
  await act(() => hook.result.current.openers.handleOpenFile("here.txt"));
  expect(hook.result.current.tabs.threadPageTabs.thr1.map((t) => t.id)).toEqual(["oxplow:oxplow/file?path=here.txt"]);
});

test("a path outside the workspace, a folder or a file, says it can't open", async () => {
  const { hook, errors } = setup();
  for (const path of ["/private/tmp/scratch/", "/private/tmp/scratch"]) {
    missing.add(path);
    await act(() => hook.result.current.openers.handleOpenFile(path));
    expect(errors.at(-1)).toBe(`File not found: ${path}`);
  }
  expect(hook.result.current.tabs.threadPageTabs.thr1 ?? []).toEqual([]);
});

test("a page opened in a tab is a step Back returns from", () => {
  const { hook } = setup();
  act(() => hook.result.current.openers.handleOpenPage(page(1)));
  act(() => hook.result.current.openers.handleNavigateInTab(page(1).id, page(2)));
  expect(hook.result.current.tabs.threadPageTabs.thr1.map((t) => t.id)).toEqual([page(2).id]);
  const slot = hook.result.current.tabs.sessions.thr1.active!;
  act(() => hook.result.current.tabs.handleGoBack(slot));
  expect(hook.result.current.tabs.centerActive).toBe(page(1).id);
});

// A session opened a moment ago is shown once the list has it, in the thread
// it was opened in: if the person went to another thread while the read ran,
// it is not shown when they come back.
test("a session read that ends in another thread is not shown on the way back", async () => {
  let release!: () => void;
  sessionRead = new Promise<void>((r) => (release = r));
  const errors: Array<string | null> = [];
  const hook = renderHook(
    ({ thread }: { thread: { id: string; title: string } }) => {
      const tabs = useWindowTabs({ selectedThreadId: thread.id, stream, streams: [], threadStates: {}, selectedThreadSessions: null });
      const openers = useWindowOpeners({
        stream,
        selectedThread: thread as never,
        selectedThreadSessions: null,
        setError: (e) => errors.push(e),
        streams: { threadStatesRef: { current: {} }, selectThread: async () => {}, streamCreated: async () => {}, switchStream: async () => {} },
        tabs,
      });
      return { tabs, openers };
    },
    { initialProps: { thread: { id: "thr1", title: "t" } } },
  );
  act(() => hook.result.current.openers.handleOpenPage({ id: "oxplow:oxplow/agent_session?id=ses9" }));
  hook.rerender({ thread: { id: "thr2", title: "u" } });
  await act(async () => {
    release();
    await sessionRead;
  });
  expect(hook.result.current.tabs.pendingSessionRef.current).toBeNull();
  sessionRead = Promise.resolve();
});

// A session's tab takes the front when the list has its row, unless the
// person showed something else since they asked for it.
type Rows = Parameters<typeof useWindowTabs>[0]["selectedThreadSessions"];
function setupWithSessions() {
  return renderHook(
    ({ rows }: { rows: Rows }) => {
      const tabs = useWindowTabs({ selectedThreadId: "thr1", stream, streams: [], threadStates: {}, selectedThreadSessions: rows });
      const openers = useWindowOpeners({
        stream,
        selectedThread: thread,
        selectedThreadSessions: rows,
        setError: () => {},
        streams: { threadStatesRef: { current: {} }, selectThread: async () => {}, streamCreated: async () => {}, switchStream: async () => {} },
        tabs,
      });
      return { tabs, openers };
    },
    { initialProps: { rows: [] as Rows } },
  );
}
const ses9 = "oxplow:oxplow/agent_session?id=ses9";
const ses9Row = [{ id: "ses9" }] as unknown as Rows;

/** Two pages open, the second shown, and the session asked for: its read
 *  ends with `readEnds`, its row is listed with `listed`. */
async function askForSession() {
  const hook = setupWithSessions();
  await waitFor(() => expect(hook.result.current.tabs.threadPageTabs.thr1).toHaveLength(1));
  act(() => hook.result.current.tabs.openTab(page(1)));
  act(() => hook.result.current.tabs.openTab(page(2)));
  let release!: () => void;
  sessionRead = new Promise<void>((r) => (release = r));
  act(() => hook.result.current.openers.handleOpenPage({ id: ses9 }));
  const readEnds = () =>
    act(async () => {
      release();
      await new Promise((r) => setTimeout(r, 0));
    });
  const listed = async () => act(() => hook.rerender({ rows: ses9Row }));
  return { hook, readEnds, listed };
}

for (const order of [["readEnds", "listed"], ["listed", "readEnds"]] as const) {
  const then = order.join(", then ");
  test(`a session just opened takes the front (${then})`, async () => {
    const asked = await askForSession();
    for (const step of order) await asked[step]();
    expect(asked.hook.result.current.tabs.centerActive).toBe(ses9);
  });

  for (const [how, go] of [
    ["opened", (h) => h.result.current.openers.handleOpenPage(page(3))],
    ["chosen", (h) => h.result.current.tabs.setCenterActive(page(1).id)],
    ["gone to in the shown tab", (h) => h.result.current.openers.handleNavigateInTab(page(2).id, page(3))],
  ] as Array<[string, (h: ReturnType<typeof setupWithSessions>) => void]>) {
    test(`a page ${how} meanwhile stays in front of it (${then})`, async () => {
      const asked = await askForSession();
      act(() => go(asked.hook));
      const shown = asked.hook.result.current.tabs.centerActive;
      expect(shown).not.toBe(page(2).id);
      for (const step of order) await asked[step]();
      const { tabs } = asked.hook.result.current;
      expect(tabs.threadPageTabs.thr1.map((t) => t.id)).toContain(ses9);
      expect(tabs.centerActive).toBe(shown);
    });
  }
}

// Openers handed down and memoized on are the same function from one render
// to the next: a render of the window does not rebuild what depends on them.
test("the page opener is the same function across renders", () => {
  const { hook } = setup();
  const first = hook.result.current.openers.handleOpenPage;
  hook.rerender();
  expect(hook.result.current.openers.handleOpenPage).toBe(first);
});
