/**
 * `matrix` viz: rows by columns as a grid, each filled cell coloured by its
 * value (the shared scale, with its legend). A cell click picks its row, or
 * follows the viz's link (the same `LeafAct` a treemap leaf has, its row's
 * menu too). The cells
 * are one listbox and tab stop; nothing animates.
 */
import { type KeyboardEvent, useId, useLayoutEffect, useMemo, useRef, useState } from "react";

import { type ChartMarks, allMarks, isControl, markCursor, markProps, marksListProps, tabStop } from "../components/charts/chartMarks.js";
import type { VizRun } from "../tauri-bridge/generated/bindings.js";
import type { LeafAct } from "./HierarchyViz.js";
import { ScaleLegend } from "./ScaleLegend.js";
import { matrixCellWidth, matrixLeftOut, matrixModel, matrixStep } from "./matrix.js";

const MIN_CELL_W = 18;
/** A cell never grows past this: its text is clipped (the full text is in its title). */
const MAX_CELL_W = 160;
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
  const hatch = `matrix-hatch-${useId().replace(/:/g, "")}`;
  const marks: ChartMarks = {
    pick: (i) => leaf.act(cells[i]!.source),
    selected: (i) => leaf.live && leaf.selected(cells[i]!.source),
    live: () => leaf.live,
    menu: (i) => leaf.menu(cells[i]!.source),
  };
  // The sticky labels sit on whatever surface the page draws the matrix
  // on (the page, a card, a tile): the first opaque background above it.
  const scroller = useRef<HTMLDivElement>(null);
  const [surface, setSurface] = useState("var(--surface-app)");
  useLayoutEffect(() => {
    for (let el = scroller.current?.parentElement; el; el = el.parentElement) {
      const bg = getComputedStyle(el).backgroundColor;
      if (bg && bg !== "transparent" && !/^rgba\(.*,\s*0\)$/.test(bg)) return setSurface(bg);
    }
  }, []);
  // The width the scroller has; 0 until measured (and in tests, which have no layout).
  const [available, setAvailable] = useState(0);
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const measure = () => setAvailable(Math.floor(el.clientWidth));
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  const drawn = allMarks(cells.length);
  const stop = tabStop(marks, drawn);
  if (cells.length === 0) return <div data-testid="viz-matrix" />;

  // Cells are as wide as the widest text drawn in one (a sensible minimum
  // keeps a comfortable target); the grid grows with its rows and scrolls
  // sideways only when it must, its row labels held at the left edge.
  const textW = Math.min(MAX_CELL_W, Math.ceil(Math.max(...cells.map((c) => c.text.length)) * CHAR + 10));
  const labelW = Math.min(MAX_LABEL, Math.max(...rows.map((r) => r.length)) * CHAR + 12);
  const headH = Math.min(MAX_HEAD, Math.max(...cols.map((c) => c.length)) * CHAR * 0.71 + 12);
  // Then shrunk to the page's width: label column + cells + the header's
  // slanted overhang fit; a cell narrower than its text draws no number.
  const { cellW, showText } = matrixCellWidth({ available, cols: cols.length, labelW, overhang: headH * 0.7, textW, min: MIN_CELL_W });
  const cellsW = cols.length * cellW;
  const headW = cellsW + headH * 0.7;
  const height = rows.length * CELL_H;
  const x = (c: number) => c * cellW;
  const y = (r: number) => r * CELL_H;
  const rowAt = new Map(rows.map((r, i) => [r, i]));
  const colAt = new Map(cols.map((c, i) => [c, i]));
  const filled = new Set(cells.map((c) => `${rowAt.get(c.row)}:${colAt.get(c.col)}`));
  const note = matrixLeftOut(model.left, model.square);
  const name = run.config.matrix?.value ?? null;
  // The diagonal of a square matrix (a key with itself) is drawn apart.
  const diagonal = (r: number, c: number) => model.square && r === c;

  return (
    <div data-testid="viz-matrix">
      <div ref={scroller} data-testid="viz-matrix-scroll" style={{ overflowX: "auto", maxWidth: "100%", scrollPaddingLeft: labelW }}>
        <div style={{ display: "grid", gridTemplateColumns: `${labelW}px ${headW}px`, width: labelW + headW }}>
          <div />
          <svg width={headW} height={headH} viewBox={`0 0 ${headW} ${headH}`} style={{ display: "block" }} aria-hidden="true">
            {cols.map((c, i) => (
              <text
                key={`c${c}`}
                x={x(i) + cellW / 2}
                y={headH - 6}
                fontSize={FONT}
                fill="var(--text-secondary)"
                transform={`rotate(-45 ${x(i) + cellW / 2} ${headH - 6})`}
              >
                <title>{c}</title>
                {clip(c, headH / 0.71)}
              </text>
            ))}
          </svg>
          <svg
            width={labelW}
            height={height}
            viewBox={`0 0 ${labelW} ${height}`}
            style={{ display: "block", position: "sticky", left: 0, zIndex: 1, background: surface }}
            aria-hidden="true"
          >
            {rows.map((r, i) => (
              <text key={`r${r}`} x={labelW - 6} y={y(i) + CELL_H / 2 + 4} fontSize={FONT} textAnchor="end" fill="var(--text-secondary)">
                <title>{r}</title>
                {clip(r, labelW - 10)}
              </text>
            ))}
          </svg>
          <svg width={cellsW} height={height} viewBox={`0 0 ${cellsW} ${height}`} style={{ display: "block" }} {...marksListProps(marks, drawn, "Cells", "Matrix")}>
            <defs>
              <pattern id={hatch} width="6" height="6" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">
                <line x1="0" y1="0" x2="0" y2="6" stroke="var(--text-muted)" strokeWidth="1" opacity="0.5" />
              </pattern>
            </defs>
            {rows.flatMap((_, ri) =>
              cols.map((_c, ci) =>
                filled.has(`${ri}:${ci}`) ? null : (
                  <rect
                    key={`e${ri}:${ci}`}
                    data-testid={diagonal(ri, ci) ? "viz-matrix-diagonal" : undefined}
                    x={x(ci) + 1}
                    y={y(ri) + 1}
                    width={cellW - 2}
                    height={CELL_H - 2}
                    fill={diagonal(ri, ci) ? `url(#${hatch})` : "var(--surface-card)"}
                    opacity={diagonal(ri, ci) ? 1 : 0.5}
                  />
                ),
              ),
            )}
            {cells.map((c, i) => {
              const selected = marks.selected(i);
              const [r, k] = [rowAt.get(c.row)!, colAt.get(c.col)!];
              const cx = x(k);
              const cy = y(r);
              const onDiagonal = diagonal(r, k);
              const base = markProps(marks, i, stop);
              // The grid's arrows: along the row, along the column; Home, End,
              // Enter and Space are a mark's own.
              const onKeyDown = (e: KeyboardEvent<Element>) => {
                const next = e.key.startsWith("Arrow") ? matrixStep(model, i, e.key, (to) => isControl(marks, to)) : undefined;
                if (next === undefined) return base.onKeyDown?.(e);
                e.preventDefault();
                if (next !== null) e.currentTarget.closest('[role="listbox"]')?.querySelectorAll<SVGElement>('[data-testid="viz-matrix-cell"]')[next]?.focus();
              };
              const control = { ...base, ...(base.onKeyDown ? { onKeyDown } : {}), style: { cursor: markCursor(marks, i) } };
              return (
                <g key={`${c.row}\u0000${c.col}`} data-testid="viz-matrix-cell" data-row={c.row} data-col={c.col} data-diagonal={onDiagonal ? "true" : undefined} {...control}>
                  <title>{`${c.row} × ${c.col}: ${c.text}`}</title>
                  <rect
                    x={cx + 1}
                    y={cy + 1}
                    width={cellW - 2}
                    height={CELL_H - 2}
                    fill={scale.of(c.value)}
                    stroke={selected ? "var(--text-primary)" : onDiagonal ? "var(--text-muted)" : "var(--surface-app)"}
                    strokeWidth={selected ? 2 : onDiagonal ? 1.5 : 1}
                  />
                  {showText ? (
                    <text x={cx + cellW / 2} y={cy + CELL_H / 2 + 4} fontSize={FONT} textAnchor="middle" fill={scale.labelOf(c.value)} pointerEvents="none">
                      {clip(c.text, cellW - 6)}
                    </text>
                  ) : null}
                </g>
              );
            })}
          </svg>
        </div>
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
