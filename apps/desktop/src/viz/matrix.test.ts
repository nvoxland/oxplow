import { describe, expect, test } from "bun:test";

import type { VizConfig } from "../tauri-bridge/generated/bindings.js";
import { matrixModel, matrixLeftOut, matrixCellWidth } from "./matrix.js";

const config = (m: Partial<NonNullable<VizConfig["matrix"]>> = {}) =>
  ({ matrix: { row: "r", column: "c", value: "v", label: null, ...m } }) as VizConfig;
const result = (columns: string[], rows: (string | number | null)[][]) => ({ columns, rows, truncated: false });

describe("matrixModel", () => {
  test("a repeated (row, column) adds up; one first-seen order sequences both axes", () => {
    const m = matrixModel(config(), result(["r", "c", "v"], [["app", "db", 3], ["app", "domain", 1], ["db", "domain", 2], ["app", "db", 4]]));
    expect(m.rows).toEqual(["app", "db"]);
    expect(m.cols).toEqual(["db", "domain"]);
    expect(m.cells.map((c) => [c.row, c.col, c.value, c.text])).toEqual([
      ["app", "db", 7, "7"],
      ["app", "domain", 1, "1"],
      ["db", "domain", 2, "2"],
    ]);
  });

  test("both axes are ordered by one first-seen sequence, not each by its own; a shared name sits at the same place only in relative order", () => {
    // Seen in this order: x, y. Columns seen alone would read y, x.
    const m = matrixModel(config(), result(["r", "c", "v"], [["x", "y", 1], ["y", "x", 1]]));
    expect(m.rows).toEqual(["x", "y"]);
    expect(m.cols).toEqual(["x", "y"]);
    // Not the same index: db is row 1 and column 0.
    const n = matrixModel(config(), result(["r", "c", "v"], [["app", "db", 1], ["db", "domain", 1]]));
    expect([n.rows.indexOf("db"), n.cols.indexOf("db")]).toEqual([1, 0]);
  });

  test("a NULL never overwrites a value, and a cell with only NULLs is not drawn", () => {
    const m = matrixModel(config(), result(["r", "c", "v"], [["a", "x", "pass"], ["a", "x", null], ["a", "y", null], ["b", "x", 2], ["b", "x", null]]));
    expect(m.cells.map((c) => [c.row, c.col, c.value, c.text])).toEqual([["a", "x", "pass", "pass"], ["b", "x", 2, "2"]]);
  });

  test("a number is a finite decimal: a JSON number or text that is one after trimming; nan, inf and 0x10 are text", () => {
    const m = matrixModel(config(), result(["r", "c", "v"], [["a", "x", " 2.5 "], ["a", "x", "1e1"], ["b", "x", "nan"], ["c", "x", "inf"], ["d", "x", "0x10"], ["e", "x", "Infinity"]]));
    expect(m.cells.map((c) => [c.row, c.value])).toEqual([["a", 12.5], ["b", "nan"], ["c", "inf"], ["d", "0x10"], ["e", "Infinity"]]);
  });

  test("a sum reads as other numbers do, not as a float's long tail", () => {
    const m = matrixModel(config(), result(["r", "c", "v"], [["a", "x", 0.1], ["a", "x", 0.2]]));
    expect(m.cells[0]!.text).toBe("0.3");
  });

  test("a number colours on the sequential scale, text by series colours; a label is the cell text", () => {
    const n = matrixModel(config({ label: "l" }), result(["r", "c", "v", "l"], [["a", "x", 0, "none"], ["a", "y", 100, "all"]]));
    expect(n.scale.kind).toBe("numeric");
    expect(n.cells.map((c) => [c.text, n.scale.of(c.value)])).toEqual([["none", "var(--chart-seq-1)"], ["all", "var(--chart-seq-5)"]]);
    const t = matrixModel(config(), result(["r", "c", "v"], [["t1", "run1", "pass"], ["t1", "run2", "fail"], ["t2", "run1", "pass"]]));
    expect(t.scale.kind).toBe("series");
    expect(t.cells.map((c) => t.scale.of(c.value))).toEqual(["var(--chart-1)", "var(--chart-2)", "var(--chart-1)"]);
  });

  test("a cell keeps its row of the result, for a pick", () => {
    const m = matrixModel(config(), result(["r", "c", "v"], [["a", "x", 1], ["a", "x", 2]]));
    expect(m.cells[0]!.source).toEqual(["a", "x", 2]);
  });

  test("past the limit it keeps the rows and columns with the largest totals, in first-seen order", () => {
    const rows = Array.from({ length: 41 }, (_, i) => [`r${i + 1}`, "c", i + 1]);
    const m = matrixModel(config(), result(["r", "c", "v"], rows));
    expect(m.rows.length).toBe(40);
    expect(m.rows[0]).toBe("r2");
    expect(m.rows).not.toContain("r1");
    expect(m.left).toEqual({ rows: 1, cols: 0 });
    expect(matrixLeftOut(m.left)).toBe(
      "Left out (the 40 rows and 40 columns with the largest totals are drawn): 1 row. Aggregate in SQL (GROUP BY) to fit.",
    );
  });

  test("a smaller limit applies to columns too", () => {
    const rows = [["a", "x", 1], ["a", "y", 5], ["a", "z", 3]];
    const m = matrixModel(config(), result(["r", "c", "v"], rows), 2);
    expect(m.cols).toEqual(["y", "z"]);
    expect(m.left).toEqual({ rows: 0, cols: 1 });
  });

  test("a square matrix has the union of its keys on both axes, in first-seen order", () => {
    const m = matrixModel(config({ square: true }), result(["r", "c", "v"], [["app", "db", 3], ["db", "domain", 2], ["db", "db", 1]]));
    expect(m.square).toBe(true);
    expect(m.rows).toEqual(["app", "db", "domain"]);
    expect(m.cols).toEqual(["app", "db", "domain"]);
    expect(m.cells.map((c) => [c.row, c.col])).toEqual([["app", "db"], ["db", "db"], ["db", "domain"]]);
    expect(m.left).toEqual({ rows: 0, cols: 0 });
  });

  test("a square matrix limits the union by each key's total as a row and as a column", () => {
    const rows = Array.from({ length: 40 }, (_, i) => [`k${i + 1}`, "k41", i + 1]);
    const m = matrixModel(config({ square: true }), result(["r", "c", "v"], rows));
    expect(m.rows.length).toBe(40);
    expect(m.rows).toEqual(m.cols);
    expect(m.rows).not.toContain("k1");
    expect(m.rows).toContain("k41");
    expect(m.cells.every((c) => c.row !== "k1")).toBe(true);
    expect(m.left).toEqual({ rows: 1, cols: 1 });
    expect(matrixLeftOut(m.left, true)).toBe(
      "Left out (the 40 keys with the largest totals are drawn on both axes): 1 key. Aggregate in SQL (GROUP BY) to fit.",
    );
  });
});

describe("matrixCellWidth", () => {
  const base = { cols: 40, labelW: 100, overhang: 60, textW: 40, min: 18 };
  test("an unmeasured width (0) keeps the text-derived width", () => {
    expect(matrixCellWidth({ ...base, available: 0 })).toEqual({ cellW: 40, showText: true });
  });
  test("a roomy page never grows a cell past its text", () => {
    expect(matrixCellWidth({ ...base, available: 5000 })).toEqual({ cellW: 40, showText: true });
  });
  test("a narrow page shrinks cells so label + cells + overhang fit, and drops the numbers", () => {
    // (1000 - 100 - 60) / 40 = 21
    expect(matrixCellWidth({ ...base, available: 1000 })).toEqual({ cellW: 21, showText: false });
  });
  test("never below the minimum (the scroller scrolls then)", () => {
    expect(matrixCellWidth({ ...base, available: 300 })).toEqual({ cellW: 18, showText: false });
  });
  test("a minimum wider than the text keeps the text width", () => {
    expect(matrixCellWidth({ ...base, textW: 10, available: 300 })).toEqual({ cellW: 10, showText: true });
  });
});
