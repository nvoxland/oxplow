/// Which nodes of a page get an Expand button (`.context/usability.md`
/// "A section can fill the tab"): one function, over the run, mirroring
/// how `PageTree` draws a node as a titled `Section`.
import { nodeById } from "../viz/nodeRun.js";
import type { Node, PageRun, RunNode } from "../tauri-bridge/generated/bindings.js";
import { viewFills } from "./railHas.js";

/** A section's `title_from`: that column of its loader's first row. */
export function titleFromRow(run: PageRun, def: Node | undefined): string | null {
  if (def?.kind !== "viz" || !def.titleFrom || def.from === null) return null;
  const result = run.loaders[def.from]?.result;
  const column = result?.columns.indexOf(def.titleFrom) ?? -1;
  const value = column >= 0 ? result?.rows[0]?.[column] : null;
  return typeof value === "string" ? value : null;
}

/** A node's section title, whether its heading is drawn or not: its
 *  `title_from` row, its `title`, or (a page a slot mounted, an embed with
 *  no title, a node the page no longer has) its own page's title. The one
 *  rule `PageTree`, Expand and the rail's section count share. */
export function nodeTitle(run: PageRun, at: RunNode): string | null {
  const def = nodeById(run.page, at.id);
  return titleFromRow(run, def) || def?.title || (def?.kind === "embed" || !def ? (at.embed?.page.title ?? null) : null);
}

/** The heading a node draws as a section, or null: none, or not drawn
 *  (`hide_title`). */
export function sectionTitle(run: PageRun, at: RunNode): string | null {
  const def = nodeById(run.page, at.id);
  const title = nodeTitle(run, at);
  const hidden = def ? def.hideTitle || (def.kind === "embed" && !def.title) : false;
  return title && !hidden ? title : null;
}

/** The (prefixed) ids of the nodes that offer Expand: titled sections, top
 *  level and nested, of a reading-width page that has more than one and
 *  whose body is not a node that fills (a file, a terminal) or one
 *  component. Not on a full-width page: Expand gives a section width, and
 *  there it has it already. Not a tile's: a grid gives its tiles their
 *  width. */
export function expandableSections(run: PageRun): ReadonlySet<string> {
  const out = new Set<string>();
  if (run.page.layout === "full" || viewFills(run) || run.page.view.kind === "component") return out;
  const walk = (r: PageRun, at: RunNode, placement: "bare" | "section" | "tile", prefix: string) => {
    const id = `${prefix}${at.id}`;
    const def = nodeById(r.page, at.id);
    if (placement === "section" && sectionTitle(r, at)) out.add(id);
    if (at.replacedBy && def?.replaceable && at.embed) {
      walk(at.embed, at.embed.tree, "bare", `${id}/`);
      return;
    }
    const kids = def?.kind === "stack" || def?.kind === "slot" ? "section" : def?.kind === "grid" ? "tile" : "bare";
    for (const c of at.children) walk(r, c, placement === "tile" || kids === "tile" ? "tile" : kids, prefix);
    if (def?.kind === "embed" && at.embed) walk(at.embed, at.embed.tree, placement === "tile" ? "tile" : "bare", `${id}/`);
  };
  walk(run, run.tree, "bare", "");
  return out.size >= 2 ? out : new Set();
}

/** Whether node `target` (prefixed) is `at` or below it, through children
 *  and embeds: what keeps the nodes around an expanded one drawn. */
export function subtreeHas(run: PageRun, at: RunNode, prefix: string, target: string): boolean {
  const id = `${prefix}${at.id}`;
  if (id === target) return true;
  if (at.children.some((c) => subtreeHas(run, c, prefix, target))) return true;
  return at.embed ? subtreeHas(at.embed, at.embed.tree, `${id}/`, target) : false;
}
