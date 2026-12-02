import { describe, expect, test } from "bun:test";

import type { VizConfig } from "../tauri-bridge/generated/bindings.js";
import { matrixModel, matrixLeftOut } from "./matrix.js";

const config = (m: Partial<NonNullable<VizConfig["matrix"]>> = {}) =>
  ({ matrix: { row: "r", column: "c", value: "v", label: null, ...m } }) as VizConfig;
const result = (columns: string[], rows: (string | number | null)[][]) => ({ columns, rows, truncated: false });

describe("matrixModel", () => {
  test("a repeated (row, column) adds up; a key that is a row and a column keeps one position", () => {
    const m = matrixModel(config(), result(["r", "c", "v"], [["app", "db", 3], ["app", "domain", 1], ["db", "domain", 2], ["app", "db", 4]]));
    expect(m.rows).toEqual(["app", "db"]);
    expect(m.cols).toEqual(["db", "domain"]);
    expect(m.cells.map((c) => [c.row, c.col, c.value, c.text])).toEqual([
      ["app", "db", 7, "7"],
      ["app", "domain", 1, "1"],
      ["db", "domain", 2, "2"],
    ]);
    // db is the second key seen on both axes.
    expect(m.cols.indexOf("db")).toBeLessThan(m.cols.indexOf("domain"));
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
});
