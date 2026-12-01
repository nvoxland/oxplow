/**
 * `spans` viz: rows as spans of time in lanes. The layout is pure data
 * (here, tested on its own); `SpansViz.tsx` draws it.
 */
import type { SqlCell, SqlQueryResult, VizConfig } from "../tauri-bridge/generated/bindings.js";
import { formatCell } from "./vizModel.js";
import { toneColor } from "./vizIcons.js";

/** One span as drawn: where it sits and what it shows. */
export interface SpanMark {
  label: string;
  start: number;
  /** null: a moment (no end, or one still open), drawn as a marker. */
  end: number | null;
  /** Index into `lanes`. */
  lane: number;
  /** How many parents it is under. */
  depth: number;
  /** The track of its lane it is drawn on (0 at the top). */
  track: number;
  color: string;
  uri: string | null;
  row: SqlCell[];
}

export interface SpanLayout {
  lanes: { name: string; tracks: number }[];
  /** In start order. */
  marks: SpanMark[];
  /** The time the spans cover (epoch ms). */
  from: number;
  to: number;
  /** Rows with no start: not drawn. */
  unplaced: number;
  /** Spans past the cap: not drawn. */
  left: number;
  /** The series colours `tone` gave, by value (tone keywords aren't listed). */
  legend: { label: string; color: string }[];
}

/** The most spans drawn; past it the shallow ones are kept (turns before
 *  their calls), then the earliest. Zoomed, it counts the window's spans. */
export const MAX_SPANS = 1000;

/** A time cell as epoch ms: a number of ms, or text a date parses. SQLite's
 *  own `YYYY-MM-DD HH:MM:SS` (no zone) is UTC, as the agent's text reads it. */
export function spanTime(v: SqlCell | undefined): number | null {
  if (typeof v === "number") return v;
  if (typeof v !== "string" || v.trim() === "") return null;
  let t = v.trim();
  if (/^\d{4}-\d{2}-\d{2}[ T]\d{2}:\d{2}(:\d{2}(\.\d+)?)?$/.test(t)) t = `${t.replace(" ", "T")}Z`;
  const ms = Date.parse(t);
  return Number.isNaN(ms) ? null : ms;
}

function values(result: SqlQueryResult, column: string | null | undefined): SqlCell[] | null {
  if (!column) return null;
  const at = result.columns.indexOf(column);
  return at === -1 ? null : result.rows.map((r) => r[at] ?? null);
}

const text = (v: SqlCell | undefined): string | null => (v === null || v === undefined || v === "" ? null : String(v));

/** Lay out the result's rows (those over `window`, when zoomed): lanes in
 *  the order their first span starts, each span placed right after its
 *  parent on the first track of its lane (below the parent's) where it
 *  overlaps no span already placed. */
export function spanLayout(
  viz: VizConfig,
  result: SqlQueryResult,
  cap = MAX_SPANS,
  window: { from: number; to: number } | null = null,
): SpanLayout {
  const s = viz.spans;
  const starts = values(result, s?.start);
  const labels = values(result, s?.label);
  const empty: SpanLayout = { lanes: [], marks: [], from: 0, to: 0, unplaced: 0, left: 0, legend: [] };
  if (!starts || !labels) return empty;
  const [ends, lanes, ids, parents, tones, uris] = [s?.end, s?.lane, s?.id, s?.parent, s?.tone, s?.uri].map((c) => values(result, c));

  type Raw = { i: number; start: number; end: number | null; lane: string; id: string | null; parent: string | null };
  let raws: Raw[] = [];
  let unplaced = 0;
  result.rows.forEach((_, i) => {
    const start = spanTime(starts[i]);
    if (start === null) {
      unplaced++;
      return;
    }
    const end = spanTime(ends?.[i]);
    raws.push({
      i,
      start,
      end: end !== null && end >= start ? end : null,
      lane: text(lanes?.[i]) ?? "",
      id: text(ids?.[i]),
      parent: text(parents?.[i]),
    });
  });
  raws.sort((a, b) => a.start - b.start || a.i - b.i);
  if (window) raws = raws.filter((r) => (r.end ?? r.start) >= window.from && r.start <= window.to);

  // How deep a span is: its parent chain within its lane (a cycle stops).
  const allById = new Map(raws.filter((r) => r.id !== null).map((r) => [r.id!, r]));
  const depthOf = (r: Raw): number => {
    let depth = 0;
    const seen = new Set<Raw>([r]);
    for (let p = r.parent ? allById.get(r.parent) : undefined; p && p.lane === r.lane && !seen.has(p); p = p.parent ? allById.get(p.parent) : undefined) {
      seen.add(p);
      depth++;
    }
    return depth;
  };
  const depths = new Map(raws.map((r) => [r, depthOf(r)]));
  // Past the cap, the deepest go first: a long request keeps its turns,
  // subagents and test runs and loses calls, never a whole late lane.
  const left = Math.max(0, raws.length - cap);
  if (left > 0) {
    const kept = new Set([...raws].sort((a, b) => depths.get(a)! - depths.get(b)! || a.start - b.start || a.i - b.i).slice(0, cap));
    raws = raws.filter((r) => kept.has(r));
  }
  const byId = new Map(raws.filter((r) => r.id !== null).map((r) => [r.id!, r]));

  const laneNames: string[] = [];
  for (const r of raws) if (!laneNames.includes(r.lane)) laneNames.push(r.lane);

  // Series colours by first appearance; tone keywords keep their tone.
  const series = new Map<string, string>();
  const colorOf = (i: number): string => {
    const v = text(tones?.[i]);
    if (v === null) return "var(--accent)";
    const tone = toneColor(v);
    if (tone) return tone;
    if (!series.has(v)) series.set(v, `var(--chart-${(series.size % 8) + 1})`);
    return series.get(v)!;
  };

  const placed = new Map<Raw, { depth: number; track: number }>();
  const tracksByLane = laneNames.map(() => [] as [number, number][][]);
  // Each root, then its subtree, so a child sits right under its own
  // parent even when parents run side by side; a span left in a cycle
  // (no root above it) comes last.
  const parentOf = (r: Raw) => {
    const p = r.parent ? byId.get(r.parent) : undefined;
    return p && p.lane === r.lane ? p : undefined;
  };
  const children = new Map<Raw, Raw[]>();
  for (const r of raws) {
    const p = parentOf(r);
    if (p) children.set(p, [...(children.get(p) ?? []), r]);
  }
  const order: { r: Raw; depth: number }[] = [];
  const visited = new Set<Raw>();
  const visit = (r: Raw) => {
    if (visited.has(r)) return;
    visited.add(r);
    order.push({ r, depth: depths.get(r)! });
    for (const c of children.get(r) ?? []) visit(c);
  };
  for (const r of raws) if (!parentOf(r)) visit(r);
  for (const r of raws) visit(r);
  for (const { r, depth } of order) {
    const lane = laneNames.indexOf(r.lane);
    const tracks = tracksByLane[lane]!;
    const parent = parentOf(r);
    const under = parent ? placed.get(parent) : undefined;
    // A moment takes a sliver of the axis, so two at once don't overlap.
    const [a, b] = [r.start, r.end ?? r.start];
    let track = under ? under.track + 1 : 0;
    while (tracks[track]?.some(([x, y]) => a < Math.max(y, x + 1) && x < Math.max(b, a + 1))) track++;
    (tracks[track] ??= []).push([a, b]);
    placed.set(r, { depth, track });
  }

  const marks: SpanMark[] = raws.map((r) => ({
    label: formatCell(labels[r.i] ?? null),
    start: r.start,
    end: r.end,
    lane: laneNames.indexOf(r.lane),
    depth: placed.get(r)!.depth,
    track: placed.get(r)!.track,
    color: colorOf(r.i),
    uri: text(uris?.[r.i]),
    row: result.rows[r.i]!,
  }));
  const from = Math.min(...marks.map((m) => m.start));
  const to = Math.max(...marks.map((m) => m.end ?? m.start));
  return {
    lanes: laneNames.map((name, i) => ({ name, tracks: Math.max(1, tracksByLane[i]!.length) })),
    marks,
    from: marks.length ? from : 0,
    to: marks.length ? to : 0,
    unplaced,
    left,
    legend: [...series.entries()].map(([label, color]) => ({ label, color })),
  };
}

/** How long `ms` is, as a person says it: `450ms`, `2s`, `2m 30s`, `1h 5m`. */
export function spanLength(ms: number): string {
  const s = Math.floor(Math.max(0, ms) / 1000);
  if (ms < 1000) return `${Math.max(0, Math.round(ms))}ms`;
  if (s < 60) return `${s}s`;
  if (s < 3600) return s % 60 === 0 ? `${s / 60}m` : `${Math.floor(s / 60)}m ${s % 60}s`;
  const m = Math.floor((s % 3600) / 60);
  return m === 0 ? `${Math.floor(s / 3600)}h` : `${Math.floor(s / 3600)}h ${m}m`;
}
