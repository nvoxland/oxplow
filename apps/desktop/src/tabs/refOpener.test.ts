import { expect, test } from "bun:test";

import { eventUri, fileUri, resourceUri, streamUri, threadUri, knowledgeUri, taskUri } from "../uri/uri.js";
import { fileRef, knowledgePageRef, taskTabRef } from "./pageRefs.js";
import { refTarget, refTargetNow } from "./refOpener.js";

// Every URI opens by one rule: as itself (its tab's id is the URI, drawn by
// the page that renders it, or by the fallback); a thread or a stream
// selects instead of opening a tab. The registry plays no part.
test("a URI opens as itself, a thread's or a stream's selects", () => {
  const item = taskUri("oxtask", "tsk1");
  expect(refTargetNow(item)).toEqual({ tab: taskTabRef(item) });
  expect(refTargetNow(knowledgeUri("oxwiki", "home"))).toEqual({ tab: knowledgePageRef("oxwiki", "home") });
  expect(refTargetNow(fileUri("src/a.ts"))).toEqual({ tab: fileRef("src/a.ts") });
  expect(refTargetNow(threadUri("thr4"))).toEqual({ thread: "thr4" });
  expect(refTargetNow(streamUri("s1"))).toEqual({ stream: "s1" });
  const pr = resourceUri("acme/pr", { id: 12 });
  expect(refTargetNow(pr)).toEqual({ tab: { id: pr } });
});

test("an oxplow resource with no declared page opens as itself too", () => {
  // Intent moved: a resource no longer names a page that it opens with a `uri`.
  const event = eventUri("0190");
  expect(refTargetNow(event)).toEqual({ tab: { id: event } });
});

test("before the registry is read, a URI opens as itself", () => {
  expect(refTargetNow(knowledgeUri("oxwiki", "home"))).toEqual({ tab: knowledgePageRef("oxwiki", "home") });
  expect(refTargetNow(threadUri("thr4"))).toEqual({ thread: "thr4" });
});

test("refTarget is refTargetNow, awaited", async () => {
  expect(await refTarget(threadUri("thr4"))).toEqual({ thread: "thr4" });
});

test("a resource nobody declares opens as itself; only what is no URI opens nothing", async () => {
  // The fallback page shows a URI of an undeclared resource as a dead link.
  const gone = resourceUri("gone/kind", { id: 1 });
  expect(await refTarget(gone)).toEqual({ tab: { id: gone } });
  expect("unopenable" in (await refTarget("gone_kind:1"))).toBe(true);
});

// A web page is no tab: oxplow has no browser of its own, so an http(s)
// URL opens in the person's browser. Another scheme opens nothing.
test("a web URL opens in the browser, never as a tab", () => {
  expect(refTargetNow("https://example.com/a?b=1#c")).toEqual({ browser: "https://example.com/a?b=1#c" });
  expect(refTargetNow("HTTP://Example.com/")).toEqual({ browser: "http://example.com/" });
  expect("unopenable" in refTargetNow("javascript:alert(1)")).toBe(true);
});
