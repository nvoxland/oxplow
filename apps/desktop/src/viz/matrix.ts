/**
 * `matrix` viz: rows as the cells of a grid (`matrix.row` by `matrix.column`),
 * each coloured by its value. Pure data, tested on its own; `MatrixViz.tsx`
 * draws it. The agent's text form does the same aggregation and keeps the
 * same limit (`viz_text.rs` `matrix`).
 */
import type { SqlCell, SqlQueryResult, VizConfig } from "../tauri-bridge/generated/bindings.js";
import { type ColorScale, colorScale, num, text } from "./colorScale.js";
import { formatCell } from "./vizModel.js";

/** The most rows, and the most columns, a matrix draws. */
export const MATRIX_LIMIT = 40;

export interface MatrixCell {
  row: string;
  col: string;
  /** The numbers of its rows added up, else its text. */
  value: SqlCell;
  /** What the cell says: the label, else the value. */
  text: string;
  /** The result row it came from (the last, for a repeated cell): what a
   *  pick selects. */
  source: SqlCell[];
}

export interface MatrixModel {
  rows: string[];
  cols: string[];
  /** Row by row, then column by column: the order the arrow keys walk. */
  cells: MatrixCell[];
  scale: ColorScale;
  /** Rows and columns past the limit, not drawn. */
  left: { rows: number; cols: number };
}

const EMPTY: MatrixModel = { rows: [], cols: [], cells: [], scale: colorScale([]), left: { rows: 0, cols: 0 } };

function at(result: SqlQueryResult, column: string | null | undefined): number {
  return column ? result.columns.indexOf(column) : -1;
}

/** The rows as a grid: a repeated (row, column) adds up its numbers; the
 *  order is first seen, one sequence for both axes, so a key that is a row
 *  and a column sits at the same place on both; past `limit` the rows and
 *  columns with the largest totals stay. */
export function matrixModel(viz: VizConfig, result: SqlQueryResult, limit = MATRIX_LIMIT): MatrixModel {
  const m = viz.matrix;
  const [ri, ci, vi] = [at(result, m?.row), at(result, m?.column), at(result, m?.value)];
  if (ri < 0 || ci < 0 || vi < 0) return EMPTY;
  const li = at(result, m?.label);
  const seen = new Map<string, number>();
  const see = (k: string) => {
    if (!seen.has(k)) seen.set(k, seen.size);
  };
  const cells = new Map<string, { row: string; col: string; sum: number | null; text: SqlCell; label: string | null; source: SqlCell[] }>();
  const rowKeys = new Set<string>();
  const colKeys = new Set<string>();
  for (const r of result.rows) {
    const row = text(r[ri]);
    const col = text(r[ci]);
    if (row === null || col === null) continue;
    see(row);
    see(col);
    rowKeys.add(row);
    colKeys.add(col);
    const key = JSON.stringify([row, col]);
    const cell = cells.get(key) ?? { row, col, sum: null, text: null, label: null, source: r };
    const v = r[vi] ?? null;
    const n = typeof v === "number" || (typeof v === "string" && num(v) !== null) ? num(v) : null;
    if (n !== null) cell.sum = (cell.sum ?? 0) + n;
    else if (text(v) !== null) cell.text = v;
    const label = li >= 0 ? text(r[li]) : null;
    if (label !== null) cell.label = label;
    cell.source = r;
    cells.set(key, cell);
  }
  // A cell weighs its number, else 1.
  const weigh = (keys: Set<string>, side: "row" | "col") => {
    const totals = new Map<string, number>([...keys].map((k) => [k, 0]));
    for (const c of cells.values()) totals.set(c[side], totals.get(c[side])! + (c.sum ?? 1));
    return totals;
  };
  const keep = (keys: Set<string>, side: "row" | "col") => {
    const totals = weigh(keys, side);
    const all = [...keys].sort((a, b) => seen.get(a)! - seen.get(b)!);
    // Largest first; a tie keeps the one seen first.
    const top = [...all].sort((a, b) => totals.get(b)! - totals.get(a)! || seen.get(a)! - seen.get(b)!).slice(0, limit);
    const kept = new Set(top);
    return { kept: all.filter((k) => kept.has(k)), left: all.length - kept.size };
  };
  const rows = keep(rowKeys, "row");
  const cols = keep(colKeys, "col");
  const rowAt = new Map(rows.kept.map((k, i) => [k, i]));
  const colAt = new Map(cols.kept.map((k, i) => [k, i]));
  const drawn = [...cells.values()]
    .filter((c) => rowAt.has(c.row) && colAt.has(c.col))
    .sort((a, b) => rowAt.get(a.row)! - rowAt.get(b.row)! || colAt.get(a.col)! - colAt.get(b.col)!)
    .map((c): MatrixCell => {
      const value: SqlCell = c.sum ?? c.text;
      return { row: c.row, col: c.col, value, text: c.label ?? (c.sum !== null ? formatCell(c.sum) : formatCell(c.text)), source: c.source };
    });
  return {
    rows: rows.kept,
    cols: cols.kept,
    cells: drawn,
    scale: colorScale(drawn.map((c) => c.value)),
    left: { rows: rows.left, cols: cols.left },
  };
}

/** What a matrix says of what it left out, or null when it left none. The
 *  agent's text says the same (`viz_text.rs`). */
export function matrixLeftOut(left: MatrixModel["left"]): string | null {
  const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;
  const parts = [left.rows > 0 ? plural(left.rows, "row") : null, left.cols > 0 ? plural(left.cols, "column") : null].filter((p) => p !== null);
  if (parts.length === 0) return null;
  return `Left out (the ${MATRIX_LIMIT} rows and ${MATRIX_LIMIT} columns with the largest totals are drawn): ${parts.join(" and ")}. Aggregate in SQL (GROUP BY) to fit.`;
}
