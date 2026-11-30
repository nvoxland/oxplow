import { describe, expect, test } from "bun:test";

import type { VizConfig } from "../tauri-bridge/generated/bindings.js";
import { spanLayout } from "./spans.js";

const config = (spans: Partial<NonNullable<VizConfig["spans"]>>) =>
  ({ spans: { start: "s", label: "l", end: null, lane: null, id: null, parent: null, tone: null, uri: null, select_range: null, ...spans } }) as VizConfig;
const result = (columns: string[], rows: (string | number | null)[][]) => ({ columns, rows, truncated: false });
const T = (m: number) => `2026-11-01T10:${String(m).padStart(2, "0")}:00Z`;

describe("spanLayout", () => {
  test("lanes come in the order their first span starts; spans keep their row", () => {
    const out = spanLayout(
      config({ end: "e", lane: "lane" }),
      result(["lane", "s", "e", "l"], [
        ["tests", T(5), T(6), "cargo test"],
        ["agent", T(1), T(9), "turn"],
      ]),
    );
    expect(out.lanes.map((l) => l.name)).toEqual(["agent", "tests"]);
    expect(out.marks.map((m) => [m.label, m.lane, m.row[0]])).toEqual([
      ["turn", 0, "agent"],
      ["cargo test", 1, "tests"],
    ]);
    expect(out.from).toBe(Date.parse(T(1)));
    expect(out.to).toBe(Date.parse(T(9)));
  });

  test("a child sits on a track under its parent; overlapping siblings take separate tracks", () => {
    const out = spanLayout(
      config({ end: "e", id: "id", parent: "up" }),
      result(["id", "up", "s", "e", "l"], [
        ["t", null, T(0), T(10), "turn"],
        ["a", "t", T(1), T(5), "Read"],
        ["b", "t", T(3), T(6), "Grep"],
        ["c", "t", T(7), T(8), "Edit"],
      ]),
    );
    const track = Object.fromEntries(out.marks.map((m) => [m.label, [m.depth, m.track]]));
    expect(track).toEqual({ turn: [0, 0], Read: [1, 1], Grep: [1, 2], Edit: [1, 1] });
    expect(out.lanes[0]!.tracks).toBe(3);
  });

  test("a row with no start isn't placed and is counted; one with no end is a moment", () => {
    const out = spanLayout(config({ end: "e" }), result(["s", "e", "l"], [[null, null, "lost"], [T(2), null, "now"]]));
    expect(out.unplaced).toBe(1);
    expect(out.marks.map((m) => [m.label, m.end])).toEqual([["now", null]]);
  });

  test("a tone keyword is its tone; any other value is a series colour per value", () => {
    const out = spanLayout(
      config({ tone: "k" }),
      result(["s", "l", "k"], [[T(1), "a", "danger"], [T(2), "b", "Read"], [T(3), "c", "Edit"], [T(4), "d", "Read"]]),
    );
    expect(out.marks.map((m) => m.color)).toEqual(["var(--severity-critical)", "var(--chart-1)", "var(--chart-2)", "var(--chart-1)"]);
    expect(out.legend).toEqual([
      { label: "Read", color: "var(--chart-1)" },
      { label: "Edit", color: "var(--chart-2)" },
    ]);
  });

  test("over its cap it keeps the shallow spans first, and says how many it left out", () => {
    const rows = [
      ["t", null, "agent", T(0), "turn"],
      ...Array.from({ length: 5 }, (_, i) => [`c${i}`, "t", "agent", T(i + 1), `call ${i}`]),
      ["x", null, "tests", T(30), "test run"],
    ];
    const out = spanLayout(config({ id: "id", parent: "up", lane: "lane" }), result(["id", "up", "lane", "s", "l"], rows), 4);
    // The turn and the late test run (depth 0) stay; the deepest go first.
    expect(out.marks.map((m) => m.label)).toEqual(["turn", "call 0", "call 1", "test run"]);
    expect(out.lanes.map((l) => l.name)).toEqual(["agent", "tests"]);
    expect(out.left).toBe(3);
  });

  test("zoomed to a window, the cap counts only the spans in it", () => {
    const rows = Array.from({ length: 6 }, (_, i) => [T(i * 2), T(i * 2 + 1), `s${i}`]);
    const all = spanLayout(config({ end: "e" }), result(["s", "e", "l"], rows), 2);
    expect(all.left).toBe(4);
    const window = { from: Date.parse(T(6)), to: Date.parse(T(11)) };
    const zoomed = spanLayout(config({ end: "e" }), result(["s", "e", "l"], rows), 2, window);
    expect(zoomed.marks.map((m) => m.label)).toEqual(["s3", "s4"]);
    expect(zoomed.left).toBe(1);
  });

  test("a child sits right under its own parent when parents run side by side", () => {
    const out = spanLayout(
      config({ end: "e", id: "id", parent: "up" }),
      result(["id", "up", "s", "e", "l"], [
        ["a", null, T(0), T(10), "A"],
        ["b", null, T(1), T(10), "B"],
        ["a1", "a", T(2), T(3), "A1"],
        ["b1", "b", T(2), T(3), "B1"],
      ]),
    );
    const track = Object.fromEntries(out.marks.map((m) => [m.label, m.track]));
    expect(track).toEqual({ A: 0, A1: 1, B: 2, B1: 3 });
  });

  test("an SQLite time without a zone is UTC, as the text form reads it", () => {
    const out = spanLayout(config({}), result(["s", "l"], [["2026-11-01 10:00:00", "a"]]));
    expect(out.marks[0]!.start).toBe(Date.parse("2026-11-01T10:00:00Z"));
  });

  test("an end before its start is a moment", () => {
    const out = spanLayout(config({ end: "e" }), result(["s", "e", "l"], [[T(5), T(1), "a"]]));
    expect(out.marks[0]!.end).toBeNull();
  });
});
