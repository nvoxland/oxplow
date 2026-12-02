/**
 * `treemap` and `flame` vizes: the rows as a tree of sized nodes (the
 * `hierarchy` block) and the colour of each node. Pure data, tested on its
 * own; `HierarchyViz.tsx` draws it. The agent's text form builds the same
 * tree (`viz_text.rs` `hierarchy_nodes`).
 */
import type { SqlCell, SqlQueryResult, VizConfig } from "../tauri-bridge/generated/bindings.js";
import { colorScale, num, text } from "./colorScale.js";

export interface HNode {
  /** What it is across runs (its path, else its id): a drill keeps it when
   *  the rows come back in another order. */
  key: string;
  label: string;
  /** Its size: the larger of its own and its children's sum. */
  size: number;
  /** Its colour value: a leaf's own; a folder's numeric one is its leaves'
   *  size-weighted mean; null when it has none. */
  color: SqlCell;
  /** Largest first. */
  children: number[];
  parent: number | null;
  /** The row it is (null for a folder a path implies). */
  row: SqlCell[] | null;
}

export interface HTree {
  nodes: HNode[];
  /** Largest first. */
  roots: number[];
  total: number;
}

function values(result: SqlQueryResult, column: string | null | undefined): SqlCell[] | null {
  if (!column) return null;
  const at = result.columns.indexOf(column);
  return at === -1 ? null : result.rows.map((r) => r[at] ?? null);
}

/** The rows as a tree: over `path` every folder is a node; over `id` a
 *  parent missing from the result, or one that would make a cycle, leaves
 *  its child a root. */
export function hierarchyTree(viz: VizConfig, result: SqlQueryResult): HTree {
  const h = viz.hierarchy;
  const sizes = values(result, h?.size);
  const nodes: HNode[] = [];
  const roots: number[] = [];
  if (!sizes) return { nodes, roots, total: 0 };
  const [paths, ids, parents, labels, colors] = [h?.path, h?.id, h?.parent, h?.label, h?.color].map((c) => values(result, c));
  const own: number[] = [];
  const add = (node: Omit<HNode, "size" | "children">, ownSize: number) => {
    nodes.push({ ...node, size: 0, children: [] });
    own.push(ownSize);
    return nodes.length - 1;
  };

  if (paths) {
    const byPath = new Map<string, number>();
    result.rows.forEach((row, i) => {
      const p = text(paths[i]);
      if (!p) return;
      const parts = p.split("/").filter(Boolean);
      let up: number | null = null;
      parts.forEach((part, depth) => {
        const key = parts.slice(0, depth + 1).join("/");
        let at = byPath.get(key);
        if (at === undefined) {
          at = add({ key, label: part, color: null, parent: up, row: null }, 0);
          byPath.set(key, at);
          if (up === null) roots.push(at);
          else nodes[up]!.children.push(at);
        }
        up = at;
      });
      if (up === null) return;
      const leaf = nodes[up]!;
      own[up]! += Math.max(0, num(sizes[i]) ?? 0);
      leaf.label = text(labels?.[i]) ?? leaf.label;
      leaf.color = colors?.[i] ?? null;
      leaf.row = row;
    });
  } else if (ids) {
    const byId = new Map<string, number>();
    const ups: (string | null)[] = [];
    result.rows.forEach((row, i) => {
      const id = text(ids[i]);
      if (id === null) return;
      byId.set(id, add({ key: id, label: text(labels?.[i]) ?? id, color: colors?.[i] ?? null, parent: null, row }, Math.max(0, num(sizes[i]) ?? 0)));
      ups.push(text(parents?.[i]));
    });
    // Whether `to` is `from` or under it: hanging `from` under `to` loops.
    const reaches = (from: number, to: number): boolean => from === to || nodes[from]!.children.some((c) => reaches(c, to));
    ups.forEach((up, at) => {
      const p = up === null ? undefined : byId.get(up);
      if (p !== undefined && !reaches(at, p)) {
        nodes[p]!.children.push(at);
        nodes[at]!.parent = p;
      } else roots.push(at);
    });
  }

  // Sizes bottom-up: the larger of a node's own and its children's sum.
  const sizeOf = (at: number): number => {
    const node = nodes[at]!;
    const kids = node.children.reduce((sum, c) => sum + sizeOf(c), 0);
    node.size = Math.max(own[at]!, kids);
    return node.size;
  };
  const total = roots.reduce((sum, r) => sum + sizeOf(r), 0);
  // A folder's numeric colour: its leaves' size-weighted mean.
  const meanOf = (at: number): { weight: number; sum: number } => {
    const node = nodes[at]!;
    if (node.children.length === 0) {
      const v = num(node.color);
      return v === null ? { weight: 0, sum: 0 } : { weight: node.size, sum: v * node.size };
    }
    const parts = node.children.map(meanOf);
    const weight = parts.reduce((s, p) => s + p.weight, 0);
    const sum = parts.reduce((s, p) => s + p.sum, 0);
    if (node.color === null && weight > 0) node.color = sum / weight;
    return { weight, sum };
  };
  roots.forEach(meanOf);
  const bySize = (a: number, b: number) => nodes[b]!.size - nodes[a]!.size;
  for (const node of nodes) node.children.sort(bySize);
  roots.sort(bySize);
  return { nodes, roots, total };
}

/** The nodes above `at`, outermost first, then `at`. */
export function pathTo(tree: HTree, at: number): number[] {
  const out: number[] = [];
  for (let n: number | null = at; n !== null; n = tree.nodes[n]!.parent) out.unshift(n);
  return out;
}

/** How a tree is coloured: each node's fill and the text drawn on it, and
 *  the legend that reads the fills. */
export interface HColors {
  of(at: number): string;
  labelOf(at: number): string;
  legend: { label: string; color: string }[];
}

/** Each node's fill, and the legend that reads it: the shared scale
 *  (`colorScale.ts`) over the leaves' colour values, given up front, the
 *  largest leaves first, so a value keeps its colour at every level; no
 *  colour column: a series colour per top-level node, shared by everything
 *  under it, and one colour for a flat tree. */
export function hierarchyColors(tree: HTree): HColors {
  const leaves = tree.nodes.filter((n) => n.children.length === 0);
  const scale = colorScale([...leaves].sort((a, b) => b.size - a.size).map((n) => n.color));
  if (scale.kind !== "none") {
    return { of: (at) => scale.of(tree.nodes[at]?.color), labelOf: (at) => scale.labelOf(tree.nodes[at]?.color), legend: scale.legend };
  }
  const withLabels = (of: (at: number) => string): HColors => ({
    of,
    labelOf: () => "var(--chart-label)",
    legend: [],
  });
  // A flat tree: one colour, sizes alone carry the meaning.
  if (tree.nodes.every((n) => n.children.length === 0)) return withLabels(() => "var(--chart-1)");
  const series = new Map<string, string>();
  const seriesOf = (key: string) => {
    if (!series.has(key)) series.set(key, `var(--chart-${(series.size % 8) + 1})`);
    return series.get(key)!;
  };
  const top = (at: number) => pathTo(tree, at)[0]!;
  tree.roots.forEach((r) => seriesOf(String(r)));
  return withLabels((at) => seriesOf(String(top(at))));
}
