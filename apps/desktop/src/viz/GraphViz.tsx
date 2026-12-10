/**
 * `graph` viz: the rows as a layered graph. A node click focuses it (its
 * neighbours stay, the rest dims; Show all, or Escape in the view, undoes
 * it) and, with `graph.select`, sets that param to the node; an edge that
 * isn't `exact` is dashed. The nodes are one listbox and tab stop. Past
 * its cap the most connected nodes are drawn and the rest are counted.
 */
import { useEffect, useMemo, useState } from "react";

import { type ChartMarks, markProps, marksListProps, tabStop } from "../components/charts/chartMarks.js";
import type { SqlCell, VizRun } from "../tauri-bridge/generated/bindings.js";
import type { PickedRow } from "../pages/railGroups.js";
import { graphLayout, neighbours } from "./graph.js";

/** A group's cluster colour: a series colour per group, faint. */
const groupColor = (i: number) => `var(--chart-${(i % 8) + 1})`;

export function GraphViz({ run, onSetParam }: { run: VizRun; onSetParam?(name: string, value: SqlCell, row?: PickedRow): void }) {
  // Laying out is the cost: once per result, not per render.
  const layout = useMemo(() => graphLayout(run.config, run.result), [run.config, run.result]);
  const select = run.config.graph?.select ?? null;
  const held = select ? run.params[select] : null;
  // A pick that names no drawn node (past the cap, a stale link) focuses
  // nothing.
  const picked = typeof held === "string" && layout.nodes.some((n) => n.id === held) ? held : null;
  // The focus dims what isn't next to it. It follows the param: a pick, Back
  // or a link that names a node focuses it; Show all and Escape let go of
  // the dimming and leave the pick.
  const [focus, setFocus] = useState<string | null>(picked);
  useEffect(() => setFocus(picked), [picked]);
  const near = focus ? neighbours(layout, focus) : null;
  // Top to bottom, left to right: the order the arrow keys walk.
  const order = useMemo(() => layout.nodes.map((n, i) => ({ n, i })).sort((a, b) => a.n.y - b.n.y || a.n.x - b.n.x).map(({ i }) => i), [layout]);

  const marks: ChartMarks = {
    pick: (i) => {
      const id = layout.nodes[i]!.id;
      setFocus(id);
      if (select && onSetParam) onSetParam(select, id, { value: id, facts: [{ label: "Node", text: id }] });
    },
    selected: (i) => layout.nodes[i]!.id === (select ? picked : focus),
  };
  const stop = tabStop(marks, order);
  const maxWeight = Math.max(1, ...layout.edges.map((e) => e.weight));
  const groupIndex = new Map(layout.groups.map((g, i) => [g.id, i]));

  if (layout.nodes.length === 0) return <div data-testid="viz-graph" />;
  return (
    <div
      data-testid="viz-graph"
      onKeyDown={(e) => {
        if (e.key === "Escape" && focus !== null && !e.defaultPrevented && !(e.target instanceof HTMLInputElement)) {
          e.preventDefault();
          setFocus(null);
        }
      }}
    >
      {focus !== null ? (
        <button type="button" className="ox-button ox-button-small" onClick={() => setFocus(null)} style={{ marginBottom: 4 }}>
          Show all
        </button>
      ) : null}
      {/* At its natural size, so every label reads; a big graph scrolls. */}
      <div style={{ overflow: "auto", maxHeight: 640, maxWidth: "100%" }}>
      <svg
        width={layout.width}
        height={layout.height}
        viewBox={`0 0 ${layout.width} ${layout.height}`}
        style={{ display: "block" }}
        {...marksListProps(marks, order, "Nodes")}
      >
        <defs>
          <marker id="viz-graph-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
            <path d="M 0 0 L 10 5 L 0 10 z" fill="var(--text-muted)" />
          </marker>
        </defs>
        {layout.groups.map((g) => (
          <g key={g.id}>
            <rect
              x={g.x - g.width / 2}
              y={g.y - g.height / 2}
              width={g.width}
              height={g.height}
              rx={6}
              fill={groupColor(groupIndex.get(g.id) ?? 0)}
              opacity={0.08}
              stroke={groupColor(groupIndex.get(g.id) ?? 0)}
            />
            <text x={g.x - g.width / 2 + 6} y={g.y - g.height / 2 + 12} fontSize={10} fill="var(--text-muted)">
              {g.id}
            </text>
          </g>
        ))}
        {layout.edges.map((e, i) => {
          const d = e.points.map((p, j) => `${j === 0 ? "M" : "L"}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(" ");
          const dim = near !== null && !(e.source === focus || e.target === focus);
          const mid = e.points[Math.floor(e.points.length / 2)];
          return [
            <path
              key={i}
              data-testid="viz-graph-edge"
              d={d}
              fill="none"
              stroke="var(--text-muted)"
              strokeWidth={1 + (2 * e.weight) / maxWeight}
              strokeDasharray={e.approximate ? "4 3" : undefined}
              opacity={dim ? 0.15 : 0.8}
              markerEnd="url(#viz-graph-arrow)"
            >
              <title>{`${e.source} → ${e.target}${e.label ? ` (${e.label})` : ""}${e.approximate ? " — approximate" : ""}`}</title>
            </path>,
            e.label && mid ? (
              <text key={`l${i}`} x={mid.x + 4} y={mid.y - 2} fontSize={10} fill="var(--text-muted)" opacity={dim ? 0.2 : 1} pointerEvents="none">
                {e.label}
              </text>
            ) : null,
          ];
        })}
        {order.map((i) => {
          const n = layout.nodes[i]!;
          const dim = near !== null && !near.has(n.id);
          const selected = marks.selected(i);
          return (
            <g
              key={n.id}
              data-testid="viz-graph-node"
              data-node={n.id}
              data-dim={dim ? "true" : undefined}
              {...markProps(marks, i, stop)}
              style={{ cursor: "pointer" }}
              opacity={dim ? 0.3 : 1}
            >
              <title>{n.id}</title>
              <rect
                x={n.x - n.width / 2}
                y={n.y - n.height / 2}
                width={n.width}
                height={n.height}
                rx={4}
                fill="var(--surface-card)"
                stroke={selected ? "var(--accent)" : "var(--border-strong)"}
                strokeWidth={selected ? 2 : 1}
              />
              <text x={n.x} y={n.y + 4} fontSize={11} textAnchor="middle" fill="var(--text-primary)" pointerEvents="none">
                {n.id}
              </text>
            </g>
          );
        })}
      </svg>
      </div>
      {layout.left > 0 ? (
        <div data-testid="viz-graph-note" style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 4 }}>
          {layout.left} less connected nodes are left out; filter the rows to see them.
        </div>
      ) : null}
    </div>
  );
}
