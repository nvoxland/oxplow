import { expect, test } from "bun:test";
import { answerOtherTabs, askOtherTab, mustAsk, type TabChannel } from "./oneTab.js";

// The tabs of one browser on one project share a channel; a real one never
// hears its own messages, and delivers later.
function hub() {
  const all = new Set<TabChannel>();
  return () => {
    const me: TabChannel = {
      onmessage: null,
      postMessage(data) {
        for (const c of all) if (c !== me) queueMicrotask(() => c.onmessage?.(new MessageEvent("message", { data })));
      },
      close: () => void all.delete(me),
    };
    all.add(me);
    return me;
  };
}

test("the tab that holds the project answers with its unsaved files", async () => {
  const open = hub();
  let unsaved = 2;
  const stop = answerOtherTabs(() => ({ unsaved }), open);
  expect(await askOtherTab(open, 50)).toEqual({ unsaved: 2 });
  unsaved = 0;
  expect(await askOtherTab(open, 50)).toEqual({ unsaved: 0 });
  stop();
  expect(await askOtherTab(open, 5)).toBeNull();
});

test("a tab that was taken over doesn't answer, nor does one that only asks", async () => {
  const open = hub();
  answerOtherTabs(() => null, open);
  const [a, b] = await Promise.all([askOtherTab(open, 5), askOtherTab(open, 5)]);
  expect(a).toBeNull();
  expect(b).toBeNull();
});

test("with no channel in this browser there is nobody to ask", async () => {
  expect(await askOtherTab(() => null, 5)).toBeNull();
  answerOtherTabs(() => ({ unsaved: 1 }), () => null)();
});

test("a new tab asks; a tab loaded again asks only when the other would lose edits", () => {
  expect(mustAsk(null, false)).toBe(false);
  expect(mustAsk({ unsaved: 0 }, false)).toBe(true);
  expect(mustAsk({ unsaved: 0 }, true)).toBe(false);
  expect(mustAsk({ unsaved: 1 }, true)).toBe(true);
});
