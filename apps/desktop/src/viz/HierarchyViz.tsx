/**
 * `treemap` and `flame` vizes over the `hierarchy` block. A node with
 * children drills in (the breadcrumbs, and Escape, go back out); a leaf
 * picks its row when a column selects, else follows the viz's link. A node
 * that is a row has that row's menu. The marks are one listbox and tab stop. A flame graph has a search that
 * dims what doesn't match.
 */
import { useEffect, useRef, useState } from "react";

import { type ChartMarks, type MarkMenu, markCursor, markProps, marksListProps, tabStop } from "../components/charts/chartMarks.js";
import { squarify } from "../components/charts/squarify.js";
import { formatMetricValue } from "../components/format.js";
import type { SqlCell, VizRun } from "../tauri-bridge/generated/bindings.js";
import { type HTree, hierarchyColors, hierarchyTree, pathTo } from "./hierarchy.js";
import { ScaleLegend } from "./ScaleLegend.js";
import { formatCell } from "./vizModel.js";

const W = 800;
/** A breadcrumb: a link-coloured button with no button chrome. */
const CRUMB = { background: "none", border: "none", padding: 0, font: "inherit" } as const;
const TREEMAP_H = 320;
const ROW_H = 20;
const MAX_LEVELS = 16;

/** What a leaf does, and whether its row is the picked one. */
export interface LeafAct {
  act(row: SqlCell[]): void;
  selected(row: SqlCell[]): boolean;
  /** A leaf does something (picks or opens): it's a control. */
  live: boolean;
  /** The row's menu. */
  menu(row: SqlCell[]): MarkMenu;
}

export function HierarchyViz({ run, leaf, kind }: { run: VizRun; leaf: LeafAct; kind: "treemap" | "flame" }) {
  const tree = hierarchyTree(run.config, run.result);
  const colors = hierarchyColors(tree);
  // The node drilled into, by its key: the rows may come back in another
  // order. One that is gone, or a leaf, shows everything again.
  const [focusKey, setFocusKey] = useState<string | null>(null);
  const found = focusKey === null ? -1 : tree.nodes.findIndex((n) => n.key === focusKey);
  const at = found >= 0 && tree.nodes[found]!.children.length > 0 ? found : null;
  const setFocus = (n: number | null) => setFocusKey(n === null ? null : tree.nodes[n]!.key);
  const [query, setQuery] = useState("");
  const box = useRef<HTMLDivElement | null>(null);

  // After a drill the tile that had focus is gone: focus goes to the new
  // level's tab stop, when the keyboard was in the view.
  const wasInside = useRef(false);
  useEffect(() => {
    if (!wasInside.current) return;
    wasInside.current = false;
    box.current?.querySelector<SVGElement>('[role="option"][tabindex="0"]')?.focus();
  }, [focusKey]);
  const drill = (n: number | null) => {
    wasInside.current = !!box.current?.contains(document.activeElement);
    setFocus(n);
  };

  const colorName = run.config.hierarchy?.color ?? null;
  const hint = (n: number) => {
    const node = tree.nodes[n]!;
    const share = tree.total > 0 ? ` (${Math.round((node.size / tree.total) * 100)}%)` : "";
    const color = colorName && node.color !== null ? ` · ${colorName} ${formatCell(node.color)}` : "";
    return `${pathTo(tree, n).map((p) => tree.nodes[p]!.label).join(" / ")}: ${formatMetricValue(node.size)}${share}${color}`;
  };
  // A node with children drills in; a leaf does what the viz says.
  const act = (n: number) => {
    const node = tree.nodes[n]!;
    if (node.children.length > 0) drill(n);
    else if (node.row) leaf.act(node.row);
  };
  const live = (n: number) => tree.nodes[n]!.children.length > 0 || (leaf.live && tree.nodes[n]!.row !== null);

  if (tree.nodes.length === 0) return <div data-testid={`viz-${kind}`} />;
  return (
    <div
      ref={box}
      data-testid={`viz-${kind}`}
      // Escape in the view goes back out a level: only here, and only when
      // nothing nearer handled it (usability.md "Escape").
      onKeyDown={(e) => {
        if (e.key !== "Escape" || e.defaultPrevented || at === null || e.target instanceof HTMLInputElement) return;
        e.preventDefault();
        drill(tree.nodes[at]!.parent);
      }}
    >
      <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap", marginBottom: 4, fontSize: "var(--text-xs)" }}>
        <nav aria-label="Level" data-testid="viz-hierarchy-crumbs" style={{ display: "flex", gap: 4, alignItems: "center", flexWrap: "wrap" }}>
          <button type="button" className="ox-link" style={CRUMB} onClick={() => drill(null)} disabled={at === null}>
            All
          </button>
          {(at === null ? [] : pathTo(tree, at)).map((n) => (
            <span key={n}>
              {" › "}
              <button type="button" className="ox-link" style={CRUMB} onClick={() => drill(n)} disabled={n === at}>
                {tree.nodes[n]!.label}
              </button>
            </span>
          ))}
        </nav>
        {kind === "flame" ? (
          <input
            type="search"
            aria-label="Find"
            placeholder="Find"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              // Clearing Find uses the key; with nothing to clear it goes on.
              if (e.key === "Escape" && query !== "") {
                e.preventDefault();
                setQuery("");
              }
            }}
            style={{ marginLeft: "auto", fontSize: "var(--text-xs)" }}
          />
        ) : null}
      </div>
      {kind === "treemap" ? (
        <Treemap tree={tree} at={at} color={colors.of} label={colors.labelOf} hint={hint} act={act} live={live} leaf={leaf} />
      ) : (
        <Flame tree={tree} at={at} color={colors.of} label={colors.labelOf} hint={hint} act={act} live={live} leaf={leaf} query={query.trim().toLowerCase()} />
      )}
      <ScaleLegend legend={colors.legend} name={colorName} />
    </div>
  );
}

interface ViewProps {
  tree: HTree;
  at: number | null;
  color(n: number): string;
  /** The text colour on a node's fill. */
  label(n: number): string;
  hint(n: number): string;
  act(n: number): void;
  live(n: number): boolean;
  leaf: LeafAct;
}

/** The marks drawn (node indexes, in drawing order) as one list. */
function marksOf(drawn: number[], { tree, act, leaf, live }: ViewProps) {
  const all = drawn.map((_, i) => i);
  const marks: ChartMarks = {
    pick: (i) => act(drawn[i]!),
    selected: (i) => {
      const row = tree.nodes[drawn[i]!]!.row;
      return row !== null && tree.nodes[drawn[i]!]!.children.length === 0 && leaf.selected(row);
    },
    live: (i) => live(drawn[i]!),
    menu: (i) => {
      const row = tree.nodes[drawn[i]!]!.row;
      return row === null ? null : leaf.menu(row);
    },
  };
  return { marks, all, stop: tabStop(marks, all) };
}

/** Squarified tiles: the level in view, each with children drawn inside
 *  it one level down when there is room. */
function Treemap(props: ViewProps) {
  const { tree, at, color, label, hint } = props;
  const level = at === null ? tree.roots : tree.nodes[at]!.children;
  const outer = squarify(
    level.filter((n) => tree.nodes[n]!.size > 0).map((n) => ({ value: tree.nodes[n]!.size, payload: n })),
    0,
    0,
    W,
    TREEMAP_H,
  );
  type Tile = { n: number; x: number; y: number; w: number; h: number; header: boolean };
  const tiles: Tile[] = [];
  for (const o of outer) {
    const kids = tree.nodes[o.payload]!.children.filter((c) => tree.nodes[c]!.size > 0);
    if (kids.length > 0 && o.w > 60 && o.h > 40) {
      tiles.push({ n: o.payload, x: o.x, y: o.y, w: o.w, h: o.h, header: true });
      for (const t of squarify(kids.map((c) => ({ value: tree.nodes[c]!.size, payload: c })), o.x + 2, o.y + 16, o.w - 4, o.h - 18)) {
        tiles.push({ n: t.payload, x: t.x, y: t.y, w: t.w, h: t.h, header: false });
      }
    } else tiles.push({ n: o.payload, x: o.x, y: o.y, w: o.w, h: o.h, header: false });
  }
  const drawn = tiles.map((t) => t.n);
  const { marks, all, stop } = marksOf(drawn, props);
  return (
    <svg viewBox={`0 0 ${W} ${TREEMAP_H}`} style={{ display: "block", width: "100%", maxWidth: W }} {...marksListProps(marks, all, "Tiles")}>
      {tiles.map((t, i) => {
        const selected = marks.selected(i);
        const control = { ...markProps(marks, i, stop), style: { cursor: markCursor(marks, i) } };
        return (
          <g key={`${t.n}-${i}`} data-testid="viz-treemap-tile" data-drills={tree.nodes[t.n]!.children.length > 0 || undefined} {...control}>
            <title>{hint(t.n)}</title>
            <rect
              x={t.x}
              y={t.y}
              width={t.w}
              height={t.h}
              fill={t.header ? "var(--surface-card)" : color(t.n)}
              stroke={selected ? "var(--text-primary)" : "var(--surface-app)"}
              strokeWidth={selected ? 2 : 1}
              opacity={t.header ? 1 : 0.9}
            />
            {(t.header || (t.w > 40 && t.h > 16)) ? (
              <text x={t.x + 4} y={t.y + 12} fontSize={11} fill={t.header ? "var(--text-secondary)" : label(t.n)} pointerEvents="none">
                {clip(tree.nodes[t.n]!.label, t.w)}
              </text>
            ) : null}
          </g>
        );
      })}
    </svg>
  );
}

/** An icicle: the level in view across the full width, each node's
 *  children under it as wide as their share. */
function Flame(props: ViewProps & { query: string }) {
  const { tree, at, color, label, hint, query } = props;
  const base = at === null ? tree.total : tree.nodes[at]!.size;
  type Bar = { n: number; x: number; y: number; w: number };
  const bars: Bar[] = [];
  const lay = (level: number[], x0: number, depth: number) => {
    if (depth >= MAX_LEVELS || base <= 0) return;
    let x = x0;
    for (const n of level) {
      const w = (tree.nodes[n]!.size / base) * W;
      if (w >= 0.5) {
        bars.push({ n, x, y: depth * ROW_H, w });
        lay(tree.nodes[n]!.children, x, depth + 1);
      }
      x += w;
    }
  };
  lay(at === null ? tree.roots : [at], 0, 0);
  const h = (Math.max(0, ...bars.map((b) => b.y)) + ROW_H) || ROW_H;
  const drawn = bars.map((b) => b.n);
  const { marks, all, stop } = marksOf(drawn, props);
  const matches = (n: number) => query === "" || tree.nodes[n]!.label.toLowerCase().includes(query);
  return (
    <svg viewBox={`0 0 ${W} ${h}`} style={{ display: "block", width: "100%", maxWidth: W }} {...marksListProps(marks, all, "Levels")}>
      {bars.map((b, i) => {
        const selected = marks.selected(i);
        const control = { ...markProps(marks, i, stop), style: { cursor: markCursor(marks, i) } };
        return (
          <g key={`${b.n}-${i}`} data-testid="viz-flame-bar" data-match={query !== "" && matches(b.n) ? "true" : undefined} {...control}>
            <title>{hint(b.n)}</title>
            <rect
              x={b.x + 0.5}
              y={b.y + 1}
              width={Math.max(0.5, b.w - 1)}
              height={ROW_H - 2}
              rx={2}
              fill={color(b.n)}
              opacity={matches(b.n) ? 0.9 : 0.25}
              stroke={selected ? "var(--text-primary)" : undefined}
              strokeWidth={selected ? 2 : undefined}
            />
            {b.w > 30 ? (
              <text x={b.x + 4} y={b.y + 14} fontSize={11} fill={label(b.n)} pointerEvents="none">
                {clip(tree.nodes[b.n]!.label, b.w)}
              </text>
            ) : null}
          </g>
        );
      })}
    </svg>
  );
}

/** `text` cut to fit `width` px at about 6.5 px a character. */
function clip(text: string, width: number): string {
  const fits = Math.floor((width - 8) / 6.5);
  return text.length <= fits ? text : fits <= 1 ? "" : `${text.slice(0, fits - 1)}…`;
}
