/**
 * `matrix` viz: rows by columns as a grid, each filled cell coloured by its
 * value (the shared scale, with its legend). A cell click picks its row, or
 * follows the viz's link (the same `LeafAct` a treemap leaf has). The cells
 * are one listbox and tab stop; nothing animates.
 */
import { type KeyboardEvent, useMemo } from "react";

import { type ChartMarks, markProps, marksListProps, tabStop } from "../components/charts/chartMarks.js";
import type { VizRun } from "../tauri-bridge/generated/bindings.js";
import type { LeafAct } from "./HierarchyViz.js";
import { ScaleLegend } from "./ScaleLegend.js";
import { matrixLeftOut, matrixModel, matrixStep } from "./matrix.js";

const CELL_W = 56;
const CELL_H = 26;
const FONT = 11;
const CHAR = 6.5;
const MAX_LABEL = 200;
const MAX_HEAD = 150;

const clip = (s: string, width: number) => {
  const room = Math.max(1, Math.floor(width / CHAR));
  return s.length <= room ? s : `${s.slice(0, Math.max(1, room - 1))}…`;
};

export function MatrixViz({ run, leaf }: { run: VizRun; leaf: LeafAct }) {
  const model = useMemo(() => matrixModel(run.config, run.result), [run.config, run.result]);
  const { rows, cols, cells, scale } = model;
  const marks: ChartMarks = {
    pick: (i) => leaf.act(cells[i]!.source),
    selected: (i) => leaf.selected(cells[i]!.source),
  };
  const stop = leaf.live ? tabStop(marks, cells.map((_, i) => i)) : -1;
  if (cells.length === 0) return <div data-testid="viz-matrix" />;

  const labelW = Math.min(MAX_LABEL, Math.max(...rows.map((r) => r.length)) * CHAR + 12);
  const headH = Math.min(MAX_HEAD, Math.max(...cols.map((c) => c.length)) * CHAR * 0.71 + 12);
  const width = labelW + cols.length * CELL_W + Math.min(MAX_HEAD, headH) * 0.7;
  const height = headH + rows.length * CELL_H;
  const x = (c: number) => labelW + c * CELL_W;
  const y = (r: number) => headH + r * CELL_H;
  const rowAt = new Map(rows.map((r, i) => [r, i]));
  const colAt = new Map(cols.map((c, i) => [c, i]));
  const filled = new Set(cells.map((c) => `${rowAt.get(c.row)}:${colAt.get(c.col)}`));
  const note = matrixLeftOut(model.left);
  const name = run.config.matrix?.value ?? null;

  return (
    <div data-testid="viz-matrix">
      <div style={{ overflow: "auto", maxHeight: 640, maxWidth: "100%" }}>
        <svg width={width} height={height} viewBox={`0 0 ${width} ${height}`} style={{ display: "block" }} {...(leaf.live ? marksListProps("Cells") : { role: "img", "aria-label": "Matrix" })}>
          {cols.map((c, i) => (
            <text
              key={`c${c}`}
              x={x(i) + CELL_W / 2}
              y={headH - 6}
              fontSize={FONT}
              fill="var(--text-secondary)"
              transform={`rotate(-45 ${x(i) + CELL_W / 2} ${headH - 6})`}
            >
              <title>{c}</title>
              {clip(c, headH / 0.71)}
            </text>
          ))}
          {rows.map((r, i) => (
            <text key={`r${r}`} x={labelW - 6} y={y(i) + CELL_H / 2 + 4} fontSize={FONT} textAnchor="end" fill="var(--text-secondary)">
              <title>{r}</title>
              {clip(r, labelW - 10)}
            </text>
          ))}
          {rows.flatMap((_, ri) =>
            cols.map((_c, ci) =>
              filled.has(`${ri}:${ci}`) ? null : (
                <rect key={`e${ri}:${ci}`} x={x(ci) + 1} y={y(ri) + 1} width={CELL_W - 2} height={CELL_H - 2} fill="var(--surface-card)" opacity={0.5} />
              ),
            ),
          )}
          {cells.map((c, i) => {
            const selected = leaf.live && marks.selected(i);
            const cx = x(colAt.get(c.col)!);
            const cy = y(rowAt.get(c.row)!);
            const base = markProps(marks, i, stop);
            // The grid's arrows: along the row, along the column; Home, End,
            // Enter and Space are a mark's own.
            const onKeyDown = (e: KeyboardEvent<Element>) => {
              const next = e.key.startsWith("Arrow") ? matrixStep(model, i, e.key) : undefined;
              if (next === undefined) return base.onKeyDown(e);
              e.preventDefault();
              if (next !== null) e.currentTarget.closest('[role="listbox"]')?.querySelectorAll<SVGElement>('[role="option"]')[next]?.focus();
            };
            const control = leaf.live ? { ...base, onKeyDown, style: { cursor: "pointer" } } : {};
            return (
              <g key={`${c.row}\u0000${c.col}`} data-testid="viz-matrix-cell" data-row={c.row} data-col={c.col} {...control}>
                <title>{`${c.row} × ${c.col}: ${c.text}`}</title>
                <rect
                  x={cx + 1}
                  y={cy + 1}
                  width={CELL_W - 2}
                  height={CELL_H - 2}
                  fill={scale.of(c.value)}
                  stroke={selected ? "var(--text-primary)" : "var(--surface-app)"}
                  strokeWidth={selected ? 2 : 1}
                />
                <text x={cx + CELL_W / 2} y={cy + CELL_H / 2 + 4} fontSize={FONT} textAnchor="middle" fill={scale.labelOf(c.value)} pointerEvents="none">
                  {clip(c.text, CELL_W - 6)}
                </text>
              </g>
            );
          })}
        </svg>
      </div>
      <ScaleLegend legend={scale.legend} name={name} />
      {note ? (
        <div data-testid="viz-matrix-note" style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 4 }}>
          {note}
        </div>
      ) : null}
    </div>
  );
}
