/**
 * `graph` viz: rows as the edges of a graph, laid out in layers by dagre
 * (what depends on what sits above it). Pure data, tested on its own;
 * `GraphViz.tsx` draws it.
 */
import dagre from "@dagrejs/dagre";

import type { SqlCell, SqlQueryResult, VizConfig } from "../tauri-bridge/generated/bindings.js";

export interface GraphNode {
  id: string;
  group: string | null;
  /** Its centre and size, in layout units. */
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface GraphEdge {
  source: string;
  target: string;
  label: string | null;
  /** The rows' weights added up (each row 1 with no weight column). */
  weight: number;
  /** Its certainty isn't `exact`: drawn dashed, read as approximate. */
  approximate: boolean;
  /** The line's points. */
  points: { x: number; y: number }[];
}

export interface GraphLayout {
  nodes: GraphNode[];
  edges: GraphEdge[];
  groups: { id: string; x: number; y: number; width: number; height: number }[];
  width: number;
  height: number;
  /** Nodes past the cap, not drawn. */
  left: number;
}

/** The most nodes drawn; past it the most connected are kept. */
export const MAX_NODES = 50;

const NODE_H = 26;
const text = (v: SqlCell | undefined): string | null => (v === null || v === undefined || v === "" ? null : String(v));

/** The rows as a graph, laid out: one node per distinct end, one edge per
 *  (source, target) with its rows' weights added up. */
export function graphLayout(viz: VizConfig, result: SqlQueryResult, cap = MAX_NODES): GraphLayout {
  const g = viz.graph;
  const at = (name: string | null | undefined) => (name ? result.columns.indexOf(name) : -1);
  const [source, target, label, weight, certainty, sourceGroup, targetGroup] = [g?.source, g?.target, g?.label, g?.weight, g?.certainty, g?.source_group, g?.target_group].map(at);
  const empty: GraphLayout = { nodes: [], edges: [], groups: [], width: 0, height: 0, left: 0 };
  if (source! < 0 || target! < 0) return empty;

  const groups = new Map<string, string | null>();
  const edges = new Map<string, Omit<GraphEdge, "points">>();
  for (const row of result.rows) {
    const s = text(row[source!]);
    const t = text(row[target!]);
    if (s === null || t === null) continue;
    if (!groups.has(s) || groups.get(s) === null) groups.set(s, sourceGroup! >= 0 ? text(row[sourceGroup!]) : null);
    if (!groups.has(t) || groups.get(t) === null) groups.set(t, targetGroup! >= 0 ? text(row[targetGroup!]) : null);
    const key = `${s}\u0000${t}`;
    const w = weight! >= 0 ? Number(row[weight!] ?? 1) || 1 : 1;
    const known = edges.get(key);
    const approximate = certainty! >= 0 && text(row[certainty!]) !== "exact";
    if (known) {
      known.weight += w;
      known.approximate = known.approximate && approximate;
    } else edges.set(key, { source: s, target: t, label: label! >= 0 ? text(row[label!]) : null, weight: w, approximate });
  }

  // Past the cap, the most connected nodes stay.
  const degree = new Map<string, number>();
  for (const e of edges.values()) {
    degree.set(e.source, (degree.get(e.source) ?? 0) + 1);
    degree.set(e.target, (degree.get(e.target) ?? 0) + 1);
  }
  const all = [...groups.keys()];
  const kept = new Set([...all].sort((a, b) => (degree.get(b) ?? 0) - (degree.get(a) ?? 0) || a.localeCompare(b)).slice(0, cap));
  const shown = [...edges.values()].filter((e) => kept.has(e.source) && kept.has(e.target));

  const layout = new dagre.graphlib.Graph({ compound: true, multigraph: false });
  layout.setGraph({ rankdir: "TB", nodesep: 24, ranksep: 48, marginx: 12, marginy: 12 });
  layout.setDefaultEdgeLabel(() => ({}));
  const clusters = new Set<string>();
  for (const id of kept) {
    layout.setNode(id, { width: Math.max(60, id.length * 7 + 16), height: NODE_H });
    const group = groups.get(id) ?? null;
    if (group !== null) {
      const cluster = `group:${group}`;
      if (!clusters.has(cluster)) {
        clusters.add(cluster);
        layout.setNode(cluster, { label: group });
      }
      layout.setParent(id, cluster);
    }
  }
  for (const e of shown) layout.setEdge(e.source, e.target);
  dagre.layout(layout);

  const nodes: GraphNode[] = [...kept].map((id) => {
    const n = layout.node(id);
    return { id, group: groups.get(id) ?? null, x: n.x, y: n.y, width: n.width, height: n.height };
  });
  const out: GraphEdge[] = shown.map((e) => ({ ...e, points: (layout.edge(e.source, e.target)?.points ?? []).map((p: { x: number; y: number }) => ({ x: p.x, y: p.y })) }));
  const groupBoxes = [...clusters].map((c) => {
    const n = layout.node(c);
    return { id: c.slice("group:".length), x: n.x, y: n.y, width: n.width, height: n.height };
  });
  const graph = layout.graph();
  return { nodes, edges: out, groups: groupBoxes, width: graph.width ?? 0, height: graph.height ?? 0, left: all.length - kept.size };
}

/** The nodes one edge from `id`, and it. */
export function neighbours(layout: GraphLayout, id: string): Set<string> {
  const out = new Set([id]);
  for (const e of layout.edges) {
    if (e.source === id) out.add(e.target);
    if (e.target === id) out.add(e.source);
  }
  return out;
}
