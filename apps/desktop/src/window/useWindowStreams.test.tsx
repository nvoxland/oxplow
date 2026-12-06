import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";

// The window's streams and each stream's threads: loaded on mount and again
// on a reconnect, a switch picks the stream's first thread when none is
// selected, and the person's thread commands keep each stream's state.

const realApi = { ...(await import("../api.js")) }; // a copy: `mock.module` patches a loaded module in place
const stream = (id: string, created_at: string) => ({ id, title: id, branch: id, created_at }) as never;
const thread = (id: string) => ({ id, title: id }) as never;
const calls: string[] = [];
let threadsOf: Record<string, { selectedThreadId: string | null; threads: unknown[] }> = {};
let reconnect: (() => void) | null = null;
let failSwitch = false;
mock.module("../api.js", () => ({
  ...realApi,
  listStreams: async () => [stream("s1", "1"), stream("s2", "2")],
  getCurrentStream: async () => stream("s1", "1"),
  getWorkspaceContext: async () => ({ vcsEnabled: true }),
  getThreadState: async (id: string) => {
    calls.push(`state ${id}`);
    return threadsOf[id];
  },
  switchStream: async (id: string) => {
    calls.push(`switch ${id}`);
    if (failSwitch) throw new Error("switch refused");
    return stream(id, id === "s1" ? "1" : "2");
  },
  selectThread: async (streamId: string, threadId: string) => {
    calls.push(`select ${streamId} ${threadId}`);
    threadsOf[streamId] = { ...threadsOf[streamId], selectedThreadId: threadId };
    return threadsOf[streamId];
  },
  createThread: async (streamId: string, title: string) => {
    calls.push(`create ${streamId} ${title}`);
    const made = thread(`new-${title}`);
    threadsOf[streamId] = { ...threadsOf[streamId]!, threads: [...threadsOf[streamId]!.threads, made] };
    return { state: threadsOf[streamId] };
  },
  renameStream: async (id: string, title: string) => {
    calls.push(`rename ${id} ${title}`);
    if (title === "boom") throw new Error("rename refused");
    return { ...stream(id, id === "s1" ? "1" : "2"), title } as never;
  },
  renameThread: async (streamId: string, threadId: string, title: string) => {
    calls.push(`rename-thread ${streamId} ${threadId} ${title}`);
  },
  closeThread: async (streamId: string, threadId: string) => {
    calls.push(`close-thread ${streamId} ${threadId}`);
    threadsOf[streamId] = { ...threadsOf[streamId]!, threads: threadsOf[streamId]!.threads.filter((t) => (t as { id: string }).id !== threadId) };
    return threadsOf[streamId];
  },
  onRemoteReconnect: (handler: () => void) => {
    reconnect = handler;
    return () => {
      reconnect = null;
    };
  },
}));
const { useWindowStreams } = await import("./useWindowStreams.js");

function setup() {
  calls.length = 0;
  failSwitch = false;
  threadsOf = {
    s1: { selectedThreadId: "t1", threads: [thread("t1")] },
    s2: { selectedThreadId: null, threads: [thread("t2"), thread("t3")] },
  };
  const errors: Array<string | null> = [];
  const hook = renderHook(() =>
    useWindowStreams({ setError: (e) => errors.push(e), setDaemonUnavailable: () => {} }),
  );
  return { hook, errors };
}

afterEach(() => cleanup());

test("the window loads every stream, the current one and its selected thread", async () => {
  const { hook } = setup();
  await waitFor(() => expect(hook.result.current.selectedThread?.id).toBe("t1"));
  expect(hook.result.current.streams.map((s) => s.id)).toEqual(["s1", "s2"]);
  expect(hook.result.current.stream?.id).toBe("s1");
  expect(hook.result.current.workspaceContext).toEqual({ vcsEnabled: true });
  // The other stream's threads are there too, for the navigator.
  await waitFor(() => expect(hook.result.current.threadStates.s2?.threads).toHaveLength(2));
});

test("switching to a stream with no selected thread selects its first", async () => {
  const { hook } = setup();
  await waitFor(() => expect(hook.result.current.stream?.id).toBe("s1"));
  await act(() => hook.result.current.switchStream("s2"));
  expect(hook.result.current.stream?.id).toBe("s2");
  expect(hook.result.current.selectedThread?.id).toBe("t2");
  expect(calls).toContain("select s2 t2");
});

test("selecting a thread in another stream switches to that stream first", async () => {
  const { hook } = setup();
  await waitFor(() => expect(hook.result.current.stream?.id).toBe("s1"));
  await act(() => hook.result.current.selectThread("s2", "t3"));
  expect(hook.result.current.stream?.id).toBe("s2");
  expect(hook.result.current.selectedThread?.id).toBe("t3");
  expect(calls.indexOf("switch s2")).toBeLessThan(calls.indexOf("select s2 t3"));
});

test("a reconnect loads the window's state again", async () => {
  const { hook } = setup();
  await waitFor(() => expect(hook.result.current.selectedThread?.id).toBe("t1"));
  threadsOf.s1 = { selectedThreadId: "t9", threads: [thread("t1"), thread("t9")] };
  act(() => reconnect!());
  await waitFor(() => expect(hook.result.current.selectedThread?.id).toBe("t9"));
});

// A thread is made in the stream it is asked for, whatever stream is shown
// (the switcher lists "+ New thread" under every stream).
test("a new thread is made in the stream named, not the one shown", async () => {
  const { hook } = setup();
  await waitFor(() => expect(hook.result.current.stream?.id).toBe("s1"));
  await act(async () => void (await hook.result.current.createThread("s2", "Plan")));
  expect(calls).toContain("create s2 Plan");
  expect(hook.result.current.threadStates.s2?.threads).toHaveLength(3);
  expect(hook.result.current.stream?.id).toBe("s1");
});

// A failed stream rename is a person's command that failed: it is recorded
// and shown, never thrown at the Navigator.
test("a stream rename that fails does not throw and changes nothing", async () => {
  const { hook } = setup();
  await waitFor(() => expect(hook.result.current.stream?.id).toBe("s1"));
  await act(async () => void (await hook.result.current.renameStream("s1", "boom")));
  expect(calls).toContain("rename s1 boom");
  expect(hook.result.current.stream?.title).toBe("s1");
});

test("a stream rename that works updates the stream", async () => {
  const { hook } = setup();
  await waitFor(() => expect(hook.result.current.stream?.id).toBe("s1"));
  await act(async () => void (await hook.result.current.renameStream("s1", "Fresh")));
  expect(hook.result.current.stream?.title).toBe("Fresh");
});

// A stream's cached threads may be older than the daemon's (an event
// landed or was missed): switching to it reads them again, not writes the
// cache back.
test("switching to a stream reads its threads again, not the cache", async () => {
  const { hook } = setup();
  await waitFor(() => expect(hook.result.current.threadStates.s2?.threads).toHaveLength(2));
  // The cache holds a stream with a thread selected (nothing to select on a switch)…
  threadsOf.s2 = { selectedThreadId: "t2", threads: [thread("t2"), thread("t3")] };
  act(() => reconnect!());
  await waitFor(() => expect(hook.result.current.threadStates.s2?.selectedThreadId).toBe("t2"));
  // …that has since gained a thread the window did not hear of.
  threadsOf.s2 = { selectedThreadId: "t2", threads: [thread("t2"), thread("t3"), thread("t4")] };
  await act(() => hook.result.current.switchStream("s2"));
  expect(hook.result.current.threadStates.s2?.threads).toHaveLength(3);
});

// A thread is renamed and closed in the stream it belongs to, whichever
// stream is shown.
test("renaming and closing a thread act on the thread's own stream", async () => {
  const { hook } = setup();
  await waitFor(() => expect(hook.result.current.threadStates.s2?.threads).toHaveLength(2));
  expect(hook.result.current.stream?.id).toBe("s1");
  await act(() => hook.result.current.renameThread("t3", "Renamed"));
  await act(() => hook.result.current.closeThread("t3"));
  expect(calls).toContain("rename-thread s2 t3 Renamed");
  expect(calls).toContain("close-thread s2 t3");
  expect(hook.result.current.threadStates.s2?.threads).toHaveLength(1);
});

// The daemon's current stream is what a reload shows: a stream made is shown
// only once the daemon switched to it.
test("a created stream is not shown when the switch to it failed", async () => {
  const { hook } = setup();
  await waitFor(() => expect(hook.result.current.stream?.id).toBe("s1"));
  threadsOf.s3 = { selectedThreadId: null, threads: [] };
  failSwitch = true;
  await act(() => hook.result.current.streamCreated(stream("s3", "3")));
  expect(hook.result.current.streams.map((s) => s.id)).toContain("s3");
  expect(hook.result.current.stream?.id).toBe("s1");
});
