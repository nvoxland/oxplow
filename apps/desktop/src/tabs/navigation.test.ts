import { expect, test } from "bun:test";

import { planNavigation } from "./navigation.js";
import { knowledgePageRef } from "./pageRefs.js";

const states = {
  str1: { selectedThreadId: "thr1", threads: [{ id: "thr1" }, { id: "thr2" }] },
  str2: { selectedThreadId: "thr5", threads: [{ id: "thr5" }] },
};

test("a ref opens its page, in the shown stream unless one is named", async () => {
  const plan = await planNavigation({ uri: "oxplow:oxplow/file?path=src/auth.rs" }, states, "str1");
  expect(plan.streamId).toBe("str1");
  expect(plan.threadId).toBe("thr1");
  expect(plan.page?.id).toBe("oxplow:oxplow/file?path=src/auth.rs");
  expect(plan.selectThread).toBe(false);
});

test("the pages a ref can name each resolve", async () => {
  for (const ref of ["oxplow:oxplow/task?id=tsk3&provider=oxtask", "oxplow:oxplow/request?id=req9", "oxplow:oxplow/page?page=oxplow/tasks", "oxplow:oxplow/knowledge?id=overview&store=oxwiki", "oxplow:oxplow/dir?path=src", "oxplow:oxplow/page?page=git-dashboard"]) {
    expect((await planNavigation({ uri: ref }, states, "str1")).page?.id).toBe(ref);
  }
});

test("a named stream is switched to, and its selected thread shows the page", async () => {
  const plan = await planNavigation({ uri: "oxplow:oxplow/knowledge?id=overview&store=oxwiki", stream: "oxplow:oxplow/stream?id=str2" }, states, "str1");
  expect(plan.streamId).toBe("str2");
  expect(plan.threadId).toBe("thr5");
  expect(plan.page?.id).toBe("oxplow:oxplow/knowledge?id=overview&store=oxwiki");
  expect((await planNavigation({ uri: "oxplow:oxplow/knowledge?id=overview&store=oxwiki", stream: "str2" }, states, "str1")).streamId).toBe("str2");
});

test("a bare stream or thread ref selects it and opens nothing", async () => {
  const stream = await planNavigation({ uri: "oxplow:oxplow/stream?id=str2" }, states, "str1");
  expect(stream).toMatchObject({ streamId: "str2", threadId: "thr5", selectThread: false });
  expect(stream.page).toBeNull();
  const thread = await planNavigation({ uri: "oxplow:oxplow/thread?id=thr2" }, states, "str2");
  expect(thread).toMatchObject({ streamId: "str1", threadId: "thr2", selectThread: true });
  expect(thread.page).toBeNull();
});

test("what can't be reached is refused", async () => {
  await expect(planNavigation({ uri: "nonsense" }, states, "str1")).rejects.toThrow();
  await expect(planNavigation({}, states, "str1")).rejects.toThrow(/uri/);
  await expect(planNavigation({ uri: "oxplow:oxplow/knowledge?id=x&store=oxwiki", stream: "oxplow:oxplow/stream?id=str9" }, states, "str1")).rejects.toThrow(/no stream/);
  await expect(planNavigation({ uri: "oxplow:oxplow/thread?id=thr9" }, states, "str1")).rejects.toThrow(/no thread/);
  await expect(planNavigation({ uri: "oxplow:oxplow/stream?id=str9" }, states, "str1")).rejects.toThrow(/no stream/);
  await expect(planNavigation({ uri: "oxplow:oxplow/knowledge?id=x&store=oxwiki" }, states, null)).rejects.toThrow(/no stream/);
});

// Where a ref opens is the opener's: a task opens its thread, whatever
// the opener reads to say so.
test("a ref goes where the opener says", async () => {
  const note = await planNavigation({ uri: "oxplow:oxplow/task?id=tsk3&provider=oxtask" }, states, "str1", async () => ({ thread: "thr5" }));
  expect(note).toMatchObject({ streamId: "str2", threadId: "thr5", selectThread: true, page: null });
  const page = await planNavigation({ uri: "oxplow:oxplow/proposal?id=4" }, states, "str1", async () => ({ tab: knowledgePageRef("oxwiki", "overview") }));
  expect(page.page?.id).toBe("oxplow:oxplow/knowledge?id=overview&store=oxwiki");
  await expect(planNavigation({ uri: "oxplow:oxplow/event?id=x" }, states, "str1", async () => ({ unopenable: "no page" }))).rejects.toThrow(/no page/);
});

// A request can arrive before the window has loaded its stream: it asks for
// the daemon's current one (and its threads) instead of failing.
test("a window that hasn't loaded its stream looks it up", async () => {
  const lookup = {
    current: async () => "str2",
    threads: async (id: string) => (id === "str2" ? { selectedThreadId: "thr5", threads: [{ id: "thr5" }] } : undefined),
  };
  const plan = await planNavigation({ uri: "oxplow:oxplow/knowledge?id=overview&store=oxwiki" }, {}, null, undefined, lookup);
  expect(plan.streamId).toBe("str2");
  expect(plan.threadId).toBe("thr5");
  expect(plan.page?.id).toBe("oxplow:oxplow/knowledge?id=overview&store=oxwiki");
  // Nothing to look up: it still says so.
  await expect(planNavigation({ uri: "oxplow:oxplow/knowledge?id=overview&store=oxwiki" }, {}, null)).rejects.toThrow("no stream is shown");
});

test("a web URL opens the browser and switches nothing", async () => {
  expect(await planNavigation({ uri: "https://example.com/docs" }, states, "str1")).toEqual({ browse: "https://example.com/docs" });
  expect(await planNavigation({ uri: "https://example.com/docs" }, states, null)).toEqual({ browse: "https://example.com/docs" });
});
