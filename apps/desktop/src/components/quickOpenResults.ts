import { commandUri, keyOf } from "../uri/uri.js";
import type { SearchHit } from "../api.js";
import type { TabRef } from "../tabs/tabState.js";
import type { MenuPlace } from "../tauri-bridge/generated/bindings.js";
import { refFromTabId } from "../tabs/pageRefs.js";
import type { PageCategory, PageDirectoryEntry } from "./RailHud/sections.js";

/// A runnable menu command flattened for the launcher. Mirrors the
/// shape the retired CommandPalette used: `searchKey = "group label"`.
export interface CommandEntry {
  id: string;
  group: string;
  label: string;
  shortcut?: string;
  run: () => void;
  searchKey: string;
  /** Its shortcut runs it while typing in a field too. */
  whileTyping?: boolean;
  /** Where the menu bar shows it. */
  menu?: MenuPlace | null;
  /** It can run now; one that can't is greyed in a menu, left out of
   *  search. Unsaid, it can. */
  enabled?: boolean;
}

/// The groups a search shows, in this order: the pages that match, the
/// actions (commands) that can run now, the files whose name matches,
/// then the first few of every other kind (and files by their contents).
export type SearchGroup = "Pages" | "Actions" | "Files" | "Search";

/// How many rows each group shows.
export const GROUP_LIMITS: Record<SearchGroup, number> = { Pages: 5, Actions: 5, Files: 5, Search: 8 };

/// How many hits each group's search asks for: more than it shows, as
/// some are left out here (a command that can't run now, most are; a
/// file Files already shows, or one found only by its contents).
export const GROUP_FETCH: Record<SearchGroup, number> = { Pages: 10, Actions: 100, Files: 30, Search: 9 };

/// The tier of a match in the body alone (`search_rank::BODY`): a file
/// that matched only there is not a Files row.
const BODY_TIER = 5;

/// What each group's search found, best first: `files` is every file
/// (by name, and by contents after them), `other` every kind but pages,
/// commands and files.
export interface GroupHits {
  pages: SearchHit[];
  commands: SearchHit[];
  files: SearchHit[];
  other: SearchHit[];
}

/// A row while searching carries its group and its hit's tier.
type InGroup = { group: SearchGroup; tier: number };

export type QuickOpenResult =
  | ({ kind: "page"; entry: PageDirectoryEntry } & Partial<InGroup>)
  | ({ kind: "command"; entry: CommandEntry } & InGroup)
  /** A file of the current stream, by its path (and where its contents
   *  matched, when they did). */
  | ({ kind: "file"; path: string; snippet: string } & InGroup)
  | ({ kind: "hit"; hit: SearchHit } & InGroup)
  /** Opens the Search page: every result for the query, a page at a time. */
  | { kind: "more"; query: string; group: "Search" };

/// The commands search offers: those that can run now — one that can't
/// (nothing for it to act on) is left out rather than advertised. Every
/// command the bus offers a person is a search command, on the menu bar
/// or not; pages aren't commands — they're the launcher's page rows.
export function searchableCommands(entries: CommandEntry[]): CommandEntry[] {
  return entries.filter((e) => e.enabled !== false);
}

/// Build the ordered launcher result list — what the one search shows.
/// Empty query = launcher mode (pages only, in their fixed
/// category-grouped order). With a query, the groups in their fixed order
/// (`SearchGroup`), each the first few of its own search's hits in the
/// backend's order (`search_rank`), then a "More results" row: Pages (a
/// hit is the directory's page, its badge and ref), Actions (a command
/// hit runs the offer it names, left out when nothing here offers it or it
/// can't run now), Files (by name: a file found only by its contents is
/// Search's), Search (every other kind, and files by their contents).
export function buildQuickOpenResults(input: {
  query: string;
  /** The page directory; null while the extensions load — then nothing
   *  shows, so a quick Enter can't take a hit over the page it names. */
  pages: PageDirectoryEntry[] | null;
  commands: CommandEntry[];
  hits: GroupHits;
}): QuickOpenResult[] {
  if (input.pages === null) return [];
  if (!input.query.trim()) {
    return input.pages.map((entry) => ({ kind: "page" as const, entry }));
  }
  const pages = new Map(input.pages.map((entry) => [entry.ref.id, entry]));
  const commands = new Map(searchableCommands(input.commands).map((entry) => [commandUri(entry.id), entry]));
  const asFile = (hit: SearchHit, group: SearchGroup): QuickOpenResult => {
    const path = keyOf(hit.uri);
    // A Files row is a name: what the file says is Search's to show.
    const snippet = group === "Files" ? "" : hit.snippet;
    return path ? { kind: "file", path, snippet, group, tier: hit.tier } : { kind: "hit", hit, group, tier: hit.tier };
  };
  const take = (rows: QuickOpenResult[], group: SearchGroup) => rows.slice(0, GROUP_LIMITS[group]);

  const pageRows = take(
    input.hits.pages.map((hit): QuickOpenResult => {
      const entry = pages.get(hit.uri);
      return entry ? { kind: "page", entry, group: "Pages", tier: hit.tier } : { kind: "hit", hit, group: "Pages", tier: hit.tier };
    }),
    "Pages",
  );
  const actionRows = take(
    input.hits.commands.flatMap((hit): QuickOpenResult[] => {
      const entry = commands.get(hit.uri);
      return entry ? [{ kind: "command", entry, group: "Actions", tier: hit.tier }] : [];
    }),
    "Actions",
  );
  const fileRows = input.hits.files
    .filter((hit) => hit.tier < BODY_TIER)
    .slice(0, GROUP_LIMITS.Files)
    .map((hit) => asFile(hit, "Files"));
  // Every other kind, and the files found only by their contents, by
  // tier (a stable sort keeps the backend's order inside one).
  const searchRows = take(
    [
      ...input.hits.other.map((hit): QuickOpenResult => ({ kind: "hit", hit, group: "Search", tier: hit.tier })),
      ...input.hits.files.filter((hit) => hit.tier >= BODY_TIER).map((hit) => asFile(hit, "Search")),
    ].sort((a, b) => ("tier" in a ? a.tier : 0) - ("tier" in b ? b.tier : 0)),
    "Search",
  );
  const rows = [...pageRows, ...actionRows, ...fileRows, ...searchRows];
  return rows.length === 0 ? [] : [...rows, { kind: "more", query: input.query.trim(), group: "Search" }];
}

/// Where the cursor starts on a fresh search: the row of the best tier
/// (an exact name beats a word inside one), the first in group order on a
/// tie, so Enter takes the best match whichever group holds it.
export function firstPick(rows: readonly LauncherNavRow[]): number {
  let best = 0;
  let bestTier = Number.POSITIVE_INFINITY;
  rows.forEach((row, i) => {
    const tier = "tier" in row && typeof row.tier === "number" ? row.tier : Number.POSITIVE_INFINITY;
    if (tier < bestTier) {
      best = i;
      bestTier = tier;
    }
  });
  return best;
}

/// The launcher's collapsible sections: the static page categories plus
/// the synthetic "Recent" section (recently visited pages), which isn't a
/// member of the static pages directory.
export type LauncherSection = PageCategory | "Recent";

/// A page-openable launcher row. `PageDirectoryEntry` is a superset (it
/// also carries a static `category`); recent-visit rows supply just these
/// fields, so the launcher tree accepts either.
export interface LauncherPageEntry {
  id: string;
  label: string;
  ref: TabRef;
  badge?: number;
}

/// A row in the empty-query launcher's collapsible "start menu" tree:
/// either a section header (toggles its section) or a page beneath an
/// expanded section. Pure of React so the keyboard/render contract is
/// unit-testable.
export type LauncherRow =
  | { kind: "category"; category: LauncherSection; expanded: boolean }
  | { kind: "page"; entry: LauncherPageEntry };

/// Map recent page-visit rows into launcher entries. Ids are `recent:`-
/// prefixed so they never collide with a static directory page's id (both
/// can be visible when Recent + a category are expanded). Visit rows don't
/// persist the ref payload, so `refFromTabId` rebuilds an openable ref from
/// the id (a bare `{id,kind}` would leave file/knowledge/task pages unopenable).
/// Label falls back to the ref id when the stored visit label is empty.
export function buildRecentEntries(
  visits: Array<{ refId: string; label: string }>,
): LauncherPageEntry[] {
  return visits.flatMap((v) => {
    const ref = refFromTabId(v.refId);
    return ref ? [{ id: `recent:${v.refId}`, label: v.label.trim() || v.refId, ref }] : [];
  });
}

/// Assemble the launcher tree. The `recent` entries lead as a "Recent"
/// section (only when non-empty), then the (already category-grouped) page
/// directory: categories in first-seen order, aligned with
/// `PAGE_CATEGORY_ORDER`. Only the `open` section's page rows are emitted;
/// every other section renders just its header.
export function buildLauncherTree(
  recent: LauncherPageEntry[],
  pages: PageDirectoryEntry[],
  open: LauncherSection | null,
): LauncherRow[] {
  const rows: LauncherRow[] = [];
  if (recent.length > 0) {
    rows.push({ kind: "category", category: "Recent", expanded: open === "Recent" });
    if (open === "Recent") {
      for (const entry of recent) rows.push({ kind: "page", entry });
    }
  }
  let current: PageCategory | null = null;
  for (const entry of pages) {
    if (entry.category !== current) {
      current = entry.category;
      rows.push({ kind: "category", category: current, expanded: open === current });
    }
    if (open === entry.category) {
      rows.push({ kind: "page", entry });
    }
  }
  return rows;
}

/// The section open after `section`'s header is toggled: one section is
/// open at a time, so opening one closes the one that was open; toggling
/// the open one closes it.
export function toggleSection(open: LauncherSection | null, section: LauncherSection): LauncherSection | null {
  return open === section ? null : section;
}

/// A navigable launcher row: the collapsible section tree (launcher mode)
/// or the ranked results (search mode). One array drives both the
/// keyboard cursor and the render.
export type LauncherNavRow = LauncherRow | QuickOpenResult;

/// Index of the next/previous "section boundary" for Tab / Shift+Tab
/// traversal. In launcher mode (any `category` rows present) a boundary
/// is a category header, so Tab hops header-to-header. In search mode a
/// boundary is the first row of a new group (Pages → Actions → Files →
/// Search). Clamps to the last/first row when there's no further section.
/// Pure so it's unit-testable.
const groupOf = (row: LauncherNavRow): string => ("group" in row && row.group ? row.group : row.kind);

export function nextSectionIndex(rows: LauncherNavRow[], current: number, dir: 1 | -1): number {
  if (rows.length === 0) return 0;
  const hasCategories = rows.some((r) => r.kind === "category");
  const isBoundary = (i: number): boolean =>
    hasCategories ? rows[i]!.kind === "category" : i === 0 || groupOf(rows[i]!) !== groupOf(rows[i - 1]!);
  for (let i = current + dir; i >= 0 && i < rows.length; i += dir) {
    if (isBoundary(i)) return i;
  }
  return dir > 0 ? rows.length - 1 : 0;
}
