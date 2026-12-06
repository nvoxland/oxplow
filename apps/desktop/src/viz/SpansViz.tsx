/**
 * `spans` viz: rows as spans of time on one time axis, in lanes, each
 * child under its parent. A drag across the axis zooms in (Show all
 * zooms out); with `spans.select_range`, a drag across the lanes sets that
 * `date_range` param, its window drawn shaded. A span picks its row when a
 * column selects, else opens its `uri`.
 */
import { useEffect, useId, useRef, useState } from "react";

import { type ChartMarks, markProps, marksListProps, tabStop } from "../components/charts/chartMarks.js";
import { resolveRange } from "../kit/rangePresets.js";
import type { SqlCell, VizRun } from "../tauri-bridge/generated/bindings.js";
import { MAX_SPANS, spanLayout, spanLength } from "./spans.js";

const W = 800;
const LABEL_W = 120;
const AXIS_H = 24;
const TRACK_H = 18;
const LANE_GAP = 6;
const PLOT_L = LABEL_W + 8;
const PLOT_R = W - 8;

/** A tick's text, as fine as the window needs. */
function tickText(t: number, span: number): string {
  const d = new Date(t);
  if (span < 60 * 60 * 1000) return d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit", second: "2-digit" });
  if (span < 2 * 24 * 60 * 60 * 1000) return d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  return d.toLocaleDateString(undefined, { month: "numeric", day: "numeric" });
}

export function SpansViz({
  run,
  marks,
  onOpen,
  onSelectRange,
}: {
  run: VizRun;
  /** Each span picks its row (index into the layout's marks). */
  marks?: (spans: readonly { row: SqlCell[] }[]) => ChartMarks | undefined;
  /** Open a span's `uri`. */
  onOpen(uri: string): void;
  /** Set the viz's `select_range` param to `[from, to]`. */
  onSelectRange?: (from: number, to: number) => void;
}) {
  // The zoom holds the window the rows covered when it was made: rows from
  // another window (a re-run after the range changed) draw whole again.
  const [zoomed, setZoom] = useState<{ from: number; to: number; base: string } | null>(null);
  const whole = spanLayout(run.config, run.result, MAX_SPANS, null);
  const base = `${whole.from}:${whole.to}`;
  const zoom = zoomed && zoomed.base === base ? zoomed : null;
  // Zoomed, the spans in the window are laid out again: the cap counts
  // only them, so zooming in shows what the whole view left out.
  const layout = zoom ? spanLayout(run.config, run.result, MAX_SPANS, zoom) : whole;
  // Its own clip, apart from another spans viz's on the page.
  const clip = `viz-spans-plot-${useId().replace(/:/g, "")}`;
  const svgRef = useRef<SVGSVGElement | null>(null);
  // A drag in progress, in SVG x: on the axis (zoom) or the lanes (range).
  // A drag never starts on a span, so a click on one is never a drag's end.
  const [drag, setDrag] = useState<{ on: "axis" | "lanes"; x0: number; x1: number } | null>(null);
  // Escape lets go of a drag, as it cancels anything in progress.
  useEffect(() => {
    if (!drag) return;
    // In the capture phase and used up: the layer under (a drawer) is not
    // closed by the key that let go of a drag.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      setDrag(null);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [drag]);

  // A span picks its row when a column selects; else one with a `uri`
  // opens it. Either way the spans are a list the keyboard can walk.
  const picks: ChartMarks | undefined =
    marks?.(layout.marks) ??
    (layout.marks.some((m) => m.uri)
      ? { pick: (i) => (layout.marks[i]?.uri ? onOpen(layout.marks[i]!.uri!) : undefined), selected: () => false }
      : undefined);
  const rangeParam = run.config.spans?.select_range ?? null;
  const held = rangeParam ? run.params[rangeParam] : null;
  const shade = typeof held === "string" && held !== "" ? resolveRange(held, Date.now()) : null;

  // The window drawn: the zoom, else everything (a lone moment gets a second).
  const from = zoom?.from ?? layout.from;
  const to = Math.max(zoom?.to ?? layout.to, from + 1000);
  const x = (t: number) => PLOT_L + ((t - from) / (to - from)) * (PLOT_R - PLOT_L);
  const timeAt = (sx: number) => from + ((Math.max(PLOT_L, Math.min(PLOT_R, sx)) - PLOT_L) / (PLOT_R - PLOT_L)) * (to - from);
  const toSvgX = (clientX: number) => {
    const rect = svgRef.current?.getBoundingClientRect();
    if (!rect || rect.width === 0) return PLOT_L;
    return (clientX - rect.left) * (W / rect.width);
  };

  // Where each lane starts, and the chart's height.
  const laneTop: number[] = [];
  let h = AXIS_H;
  for (const lane of layout.lanes) {
    laneTop.push(h);
    h += lane.tracks * TRACK_H + LANE_GAP;
  }

  const startDrag = (on: "axis" | "lanes") => (e: React.PointerEvent) => {
    if (on === "lanes" && !onSelectRange) return;
    (e.target as Element).setPointerCapture?.(e.pointerId);
    const sx = toSvgX(e.clientX);
    setDrag({ on, x0: sx, x1: sx });
  };
  const moveDrag = (e: React.PointerEvent) => {
    if (drag) setDrag({ ...drag, x1: toSvgX(e.clientX) });
  };
  const endDrag = () => {
    if (!drag) return;
    if (Math.abs(drag.x1 - drag.x0) > 4) {
      const [a, b] = [timeAt(Math.min(drag.x0, drag.x1)), timeAt(Math.max(drag.x0, drag.x1))];
      if (drag.on === "axis") setZoom({ from: a, to: b, base });
      else onSelectRange?.(a, b);
    }
    setDrag(null);
  };

  const ticks = Array.from({ length: 5 }, (_, i) => from + (i / 4) * (to - from));
  const shown = layout.marks.map((m, i) => ({ m, i })).filter(({ m }) => (m.end ?? m.start) >= from && m.start <= to);
  // The tab stop is a span that is drawn.
  const stop = picks ? tabStop(picks, shown.map(({ i }) => i)) : -1;
  const notes = [
    layout.unplaced === 1 ? "1 row has no start and isn't drawn." : layout.unplaced > 1 ? `${layout.unplaced} rows have no start and aren't drawn.` : null,
    layout.left > 0 ? `${layout.left} spans are left out, the deepest first; drag across the times to zoom in on them.` : null,
  ].filter((n): n is string => n !== null);

  return (
    <div data-testid="viz-spans">
      {zoom ? (
        <button type="button" className="ox-button ox-button-small" onClick={() => setZoom(null)} style={{ marginBottom: 4 }}>
          Show all
        </button>
      ) : null}
      <svg
        ref={svgRef}
        viewBox={`0 0 ${W} ${h}`}
        style={{ display: "block", width: "100%", maxWidth: W, userSelect: "none" }}
        onPointerMove={moveDrag}
        onPointerUp={endDrag}
        onPointerCancel={() => setDrag(null)}
        {...(picks ? marksListProps("Spans") : { role: "img", "aria-label": "Spans" })}
      >
        <defs>
          <clipPath id={clip}>
            <rect x={PLOT_L} y={0} width={PLOT_R - PLOT_L} height={h} />
          </clipPath>
        </defs>
        <g data-testid="viz-spans-axis" onPointerDown={startDrag("axis")} style={{ cursor: "zoom-in" }}>
          <rect x={PLOT_L} y={0} width={PLOT_R - PLOT_L} height={AXIS_H} fill="transparent" />
          {ticks.map((t, i) => (
            <g key={i}>
              <line x1={x(t)} y1={AXIS_H - 4} x2={x(t)} y2={h} stroke="var(--border-subtle)" pointerEvents="none" />
              <text
                x={x(t)}
                y={AXIS_H - 8}
                fontSize={10}
                fill="var(--text-muted)"
                textAnchor={i === 0 ? "start" : i === ticks.length - 1 ? "end" : "middle"}
              >
                {tickText(t, to - from)}
              </text>
            </g>
          ))}
        </g>
        <rect
          x={PLOT_L}
          y={AXIS_H}
          width={PLOT_R - PLOT_L}
          height={Math.max(0, h - AXIS_H)}
          fill="transparent"
          onPointerDown={startDrag("lanes")}
          style={{ cursor: onSelectRange ? "crosshair" : "default" }}
        />
        {layout.lanes.map((lane, i) => (
          <g key={i}>
            <text data-testid="viz-spans-lane" x={4} y={laneTop[i]! + TRACK_H - 5} fontSize={11} fill="var(--text-secondary)">
              {/* A long name is cut to the label column; its hover has it whole. */}
              {lane.name.length > 18 ? (
                <>
                  <title>{lane.name}</title>
                  {`${lane.name.slice(0, 17)}…`}
                </>
              ) : (
                lane.name
              )}
            </text>
            {i > 0 ? <line x1={0} y1={laneTop[i]! - LANE_GAP / 2} x2={W} y2={laneTop[i]! - LANE_GAP / 2} stroke="var(--border-subtle)" /> : null}
          </g>
        ))}
        {shade && shade.to >= from && shade.from <= to ? (
          <rect
            data-testid="viz-spans-range"
            x={x(Math.max(shade.from, from))}
            y={AXIS_H}
            width={Math.max(1, x(Math.min(shade.to, to)) - x(Math.max(shade.from, from)))}
            height={h - AXIS_H}
            fill="var(--accent)"
            opacity={0.12}
            pointerEvents="none"
          />
        ) : null}
        <g clipPath={`url(#${clip})`}>
          {shown.map(({ m, i }) => {
            const y = laneTop[m.lane]! + m.track * TRACK_H + 2;
            const selected = picks?.selected(i) ?? false;
            const hint = `${m.label} · ${new Date(m.start).toLocaleString()}${m.end === null ? "" : ` · ${spanLength(m.end - m.start)}`}`;
            const control = picks && (m.uri || marks) ? { ...markProps(picks, i, stop), style: { cursor: "pointer" } } : {};
            const stroke = selected ? "var(--text-primary)" : undefined;
            if (m.end === null) {
              const cx = x(m.start);
              const cy = y + (TRACK_H - 4) / 2;
              return (
                <g key={i} data-testid="viz-spans-mark" data-moment="true" {...control}>
                  <title>{hint}</title>
                  <path d={`M${cx},${cy - 6} L${cx + 6},${cy} L${cx},${cy + 6} L${cx - 6},${cy} Z`} fill={m.color} stroke={stroke} strokeWidth={selected ? 2 : undefined} />
                </g>
              );
            }
            const bx = x(m.start);
            const bw = Math.max(2, x(m.end) - bx);
            return (
              <g key={i} data-testid="viz-spans-mark" {...control}>
                <title>{hint}</title>
                <rect x={bx} y={y} width={bw} height={TRACK_H - 4} rx={2} fill={m.color} opacity={0.85} stroke={stroke} strokeWidth={selected ? 2 : undefined} />
                {bw > m.label.length * 6 + 8 ? (
                  <text x={bx + 4} y={y + TRACK_H - 8} fontSize={10} fill="var(--chart-label)" pointerEvents="none">
                    {m.label}
                  </text>
                ) : null}
              </g>
            );
          })}
        </g>
        {drag && Math.abs(drag.x1 - drag.x0) > 1 ? (
          <rect
            x={Math.min(drag.x0, drag.x1)}
            y={drag.on === "axis" ? 0 : AXIS_H}
            width={Math.abs(drag.x1 - drag.x0)}
            height={drag.on === "axis" ? h : h - AXIS_H}
            fill="var(--accent)"
            opacity={0.15}
            pointerEvents="none"
          />
        ) : null}
      </svg>
      {layout.legend.length > 0 ? (
        <div style={{ display: "flex", gap: 12, flexWrap: "wrap", fontSize: "var(--text-xs)", color: "var(--text-secondary)", marginTop: 4 }}>
          {layout.legend.map((l) => (
            <span key={l.label}>
              <span style={{ display: "inline-block", width: 10, height: 10, background: l.color, marginRight: 4 }} />
              {l.label}
            </span>
          ))}
        </div>
      ) : null}
      {notes.length > 0 ? (
        <div data-testid="viz-spans-note" style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 4 }}>
          {notes.join(" ")}
        </div>
      ) : null}
    </div>
  );
}
