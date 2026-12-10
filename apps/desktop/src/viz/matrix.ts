/**
 * `matrix` viz: rows as the cells of a grid (`matrix.row` by `matrix.column`),
 * each coloured by its value. Pure data, tested on its own; `MatrixViz.tsx`
 * draws it. The agent's text form does the same aggregation and keeps the
 * same limit (`viz_text.rs` `matrix`).
 */
import type { SqlCell, SqlQueryResult, VizConfig } from "../tauri-bridge/generated/bindings.js";
import { type ColorScale, colorScale, num, text } from "./colorScale.js";
import { formatMetricValue } from "../components/format.js";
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
  /** Rows and columns past the limit, not drawn (a square matrix: the keys
   *  past it, counted on both). */
  left: { rows: number; cols: number };
  /** The rows and the columns are the same keys in the same order. */
  square: boolean;
}

const EMPTY: MatrixModel = { rows: [], cols: [], cells: [], scale: colorScale([]), left: { rows: 0, cols: 0 }, square: false };

function at(result: SqlQueryResult, column: string | null | undefined): number {
  return column ? result.columns.indexOf(column) : -1;
}

/** The rows as a grid (`square`: the same keys on both axes, the union of
 *  rows and columns): a repeated (row, column) adds up its numbers; the
 *  order is first seen, one sequence for both axes (a name that is a row and
 *  a column keeps its order relative to the others on both, not the same
 *  index); a NULL never overwrites a value; past `limit` the rows and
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
    const n = num(v);
    if (n !== null) cell.sum = (cell.sum ?? 0) + n;
    else if (text(v) !== null) cell.text = v;
    const label = li >= 0 ? text(r[li]) : null;
    if (label !== null) cell.label = label;
    cell.source = r;
    cells.set(key, cell);
  }
  // A cell with nothing but NULLs (or empty text) is not a cell: not drawn,
  // not weighed. Its row and column stay.
  for (const [k, c] of cells) if (c.sum === null && c.text === null) cells.delete(k);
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
  const square = m?.square === true;
  // A square matrix has one set of keys: every row and column key, each
  // weighed by what it has as a row and as a column.
  const keepSquare = () => {
    const keys = new Set([...rowKeys, ...colKeys]);
    const totals = new Map<string, number>([...keys].map((k) => [k, 0]));
    for (const c of cells.values()) {
      const w = c.sum ?? 1;
      totals.set(c.row, totals.get(c.row)! + w);
      totals.set(c.col, totals.get(c.col)! + w);
    }
    const all = [...keys].sort((a, b) => seen.get(a)! - seen.get(b)!);
    const top = new Set([...all].sort((a, b) => totals.get(b)! - totals.get(a)! || seen.get(a)! - seen.get(b)!).slice(0, limit));
    return { kept: all.filter((k) => top.has(k)), left: all.length - top.size };
  };
  const rows = square ? keepSquare() : keep(rowKeys, "row");
  const cols = square ? rows : keep(colKeys, "col");
  const rowAt = new Map(rows.kept.map((k, i) => [k, i]));
  const colAt = new Map(cols.kept.map((k, i) => [k, i]));
  const drawn = [...cells.values()]
    .filter((c) => rowAt.has(c.row) && colAt.has(c.col))
    .sort((a, b) => rowAt.get(a.row)! - rowAt.get(b.row)! || colAt.get(a.col)! - colAt.get(b.col)!)
    .map((c): MatrixCell => {
      const value: SqlCell = c.sum ?? c.text;
      return { row: c.row, col: c.col, value, text: c.label ?? (c.sum !== null ? formatMetricValue(c.sum) : formatCell(c.text)), source: c.source };
    });
  return {
    rows: rows.kept,
    cols: cols.kept,
    cells: drawn,
    scale: colorScale(drawn.map((c) => c.value)),
    left: { rows: rows.left, cols: cols.left },
    square,
  };
}

/** What a matrix says of what it left out, or null when it left none. The
 *  agent's text says the same (`viz_text.rs`). */
export function matrixLeftOut(left: MatrixModel["left"], square = false): string | null {
  const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;
  if (square) {
    return left.rows > 0
      ? `Left out (the ${MATRIX_LIMIT} keys with the largest totals are drawn on both axes): ${plural(left.rows, "key")}. Aggregate in SQL (GROUP BY) to fit.`
      : null;
  }
  const parts = [left.rows > 0 ? plural(left.rows, "row") : null, left.cols > 0 ? plural(left.cols, "column") : null].filter((p) => p !== null);
  if (parts.length === 0) return null;
  return `Left out (the ${MATRIX_LIMIT} rows and ${MATRIX_LIMIT} columns with the largest totals are drawn): ${parts.join(" and ")}. Aggregate in SQL (GROUP BY) to fit.`;
}

/** The cell the arrow key `key` moves to from cell `from` (an index of
 *  `model.cells`): left and right along its row, up and down along its
 *  column, to the nearest drawn cell that `takes` focus (empty places are
 *  skipped); null when there is none that way or `key` isn't an arrow. */
export function matrixStep(model: MatrixModel, from: number, key: string, takes: (cell: number) => boolean = () => true): number | null {
  const at = (c: MatrixCell) => ({ r: model.rows.indexOf(c.row), c: model.cols.indexOf(c.col) });
  const here = at(model.cells[from]!);
  const [along, delta] = (
    { ArrowLeft: ["row", -1], ArrowRight: ["row", 1], ArrowUp: ["col", -1], ArrowDown: ["col", 1] } as Record<string, ["row" | "col", number]>
  )[key] ?? [null, 0];
  if (along === null) return null;
  let best: number | null = null;
  let bestGap = Infinity;
  model.cells.forEach((cell, i) => {
    const p = at(cell);
    const [same, gap] = along === "row" ? [p.r === here.r, (p.c - here.c) * delta] : [p.c === here.c, (p.r - here.r) * delta];
    if (same && gap > 0 && gap < bestGap && takes(i)) [best, bestGap] = [i, gap];
  });
  return best;
}

/** The width of one cell: the text-derived `textW` when the page has room
 *  (or is not measured, `available` 0), else what makes the label column,
 *  the cells and the header's slanted overhang fit `available`, never below
 *  `min`. `showText` is false when the cell is narrower than its text (the
 *  colour, the title and the legend carry the value then). */
export function matrixCellWidth(p: { available: number; cols: number; labelW: number; overhang: number; textW: number; min: number }): {
  cellW: number;
  showText: boolean;
} {
  const fit = p.available > 0 ? Math.floor((p.available - p.labelW - p.overhang) / Math.max(1, p.cols)) : p.textW;
  const cellW = Math.min(p.textW, Math.max(Math.min(p.min, p.textW), fit));
  return { cellW, showText: cellW >= p.textW };
}
