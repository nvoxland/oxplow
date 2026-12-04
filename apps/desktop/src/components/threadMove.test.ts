import { describe, expect, test } from "bun:test";
import { applyThreadMove, threadMoveFor } from "./threadMove.js";

const ids = ["a", "b", "c", "d"];

describe("threadMoveFor", () => {
  test("a drop before a row moves the thread before it", () => {
    expect(threadMoveFor(ids, "d", "b", "before")).toEqual({ before: "b" });
  });

  test("a drop after a row moves the thread before the row's next one", () => {
    expect(threadMoveFor(ids, "a", "b", "after")).toEqual({ before: "c" });
  });

  test("a drop after the last row moves the thread last", () => {
    expect(threadMoveFor(ids, "a", "d", "after")).toEqual({ before: null });
  });

  test("a drop after the row before the dragged one skips the dragged one", () => {
    // After b is where c already is.
    expect(threadMoveFor(ids, "c", "b", "after")).toBeNull();
    // After a, with b dragged: before c — where b is now.
    expect(threadMoveFor(ids, "b", "a", "after")).toBeNull();
  });

  test("a drop where the thread already is moves nothing", () => {
    expect(threadMoveFor(ids, "b", "b", "before")).toBeNull();
    expect(threadMoveFor(ids, "b", "b", "after")).toBeNull();
    expect(threadMoveFor(ids, "b", "c", "before")).toBeNull();
    expect(threadMoveFor(ids, "d", "d", "after")).toBeNull();
  });

  test("a thread or row not in the list moves nothing", () => {
    expect(threadMoveFor(ids, "x", "b", "before")).toBeNull();
    expect(threadMoveFor(ids, "a", "x", "before")).toBeNull();
  });
});

describe("applyThreadMove", () => {
  const threads = ids.map((id) => ({ id }));

  test("puts the thread before the named one", () => {
    expect(applyThreadMove(threads, "d", "b").map((t) => t.id)).toEqual(["a", "d", "b", "c"]);
  });

  test("puts the thread last with no before", () => {
    expect(applyThreadMove(threads, "a", null).map((t) => t.id)).toEqual(["b", "c", "d", "a"]);
  });

  test("leaves the list as it is for an unknown thread", () => {
    expect(applyThreadMove(threads, "x", "b")).toBe(threads);
  });
});
