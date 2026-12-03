/// The page nav bar's ☰ menu, as data: everything a page can be acted on
/// with that isn't how it is navigated, in a fixed order — oxplow's own
/// first (Add to Context, then the standard actions, in their order, then See also, the page's related pages, then Open In ▸), then the page's
/// and its extensions' own sorted by label (an action, a command about the
/// page's resource — all at the top level, the command's `ui.group` is its
/// palette heading and its row menu's grouping, not a submenu here — or a
/// submenu an action's `submenu` names), then View as, then the panels (Backlinks, Outbound, Pin to Dashboard) it opens
/// under the button. The primary and prominent actions are buttons in the
/// bar instead. A section with nothing in it is left out, and so is the
/// menu.
import type { PageAction } from "../kit/actions.js";
import type { MenuItem } from "../menu.js";
import type { CommandEntry } from "../components/quickOpenResults.js";

/// "View as": the pages that render the shown URI, when there's more
/// than one, and which of them draws it now. Picking one writes the URI's
/// view (`#oxplow.renderer=<extension>/<page>`), so the same URI stays in
/// the tab and Back returns to how it was shown.
export interface OpenWithProps {
  /** The renderers, by name (`<extension>/<page>`), with their titles. */
  options: Array<{ name: string; title: string }>;
  /** The one drawing the page now. */
  current: string;
  pick(name: string): void;
}

/** What the ☰ opens under itself rather than as a menu. */
export type PagePanel = "backlinks" | "outbound" | "pin";

export interface PageMenuSource {
  actions?: readonly PageAction[];
  /** The commands about the page's resource (those the daemon says apply
   *  to it now). */
  commands?: Array<Pick<CommandEntry, "id" | "label" | "run" | "enabled">>;
  openWith?: OpenWithProps;
  /** Add to Context: the page goes in the thread's basket. With a reason,
   *  not now. */
  context?: { add(): void; disabledReason?: string | null };
  /** How many pages link here / this page links to. */
  backlinks?: number;
  outbound?: number;
  /** The page's "See also" links, and how one opens. */
  seeAlso?: { links: ReadonlyArray<{ title: string; uri: string; description?: string | null }>; open(uri: string): void };
  /** Open In ▸ for the page's file, directory or web URL (`openIn.ts`). */
  openIn?: MenuItem | null;
  /** Open in Files for the page's working-copy file or folder (`openIn.ts`). */
  files?: MenuItem | null;
  /** Git ▸ for the page's file or folder (`gitMenu.ts`). */
  git?: MenuItem | null;
  /** The page can be pinned; with a reason, not now. */
  pin?: { disabledReason?: string | null };
  openPanel(panel: PagePanel): void;
}

/** The actions that stay buttons in the bar: the primary one and the
 *  prominent ones. */
export function barActions(actions: readonly PageAction[] | undefined): PageAction[] {
  return (actions ?? []).filter((a) => a.primary || a.prominent);
}

const separator = (id: string): MenuItem => ({ id, label: "", enabled: false, separator: true });

/** By label, as a person reads them: case and accents aside. */
const byLabel = (a: { label: string }, b: { label: string }) => a.label.localeCompare(b.label, undefined, { sensitivity: "base" });

export function pageMenuItems(source: PageMenuSource): MenuItem[] {
  const sections: MenuItem[][] = [];
  const inMenu = (source.actions ?? []).filter((a) => !a.primary && !a.prominent);
  const item = (a: PageAction): MenuItem => ({
    id: `action-${a.id}`,
    label: a.busy ? `${a.label}…` : a.label,
    enabled: !a.disabled && !a.busy,
    icon: a.icon,
    run: a.run,
  });

  // oxplow's own: Add to Context, then the standard actions, always here and in
  // their own order, so they are in the same spot on every page.
  const standard: MenuItem[] = [];
  if (source.context) {
    const why = source.context.disabledReason;
    standard.push({
      id: "page-add-to-context",
      label: why ? `Add to Context (${why})` : "Add to Context",
      enabled: !why,
      icon: "at-sign",
      run: source.context.add,
    });
  }
  standard.push(...inMenu.filter((a) => a.standard).map(item));
  // Related pages, beside About this page.
  const seeAlso = source.seeAlso;
  if (seeAlso && seeAlso.links.length > 0) {
    standard.push({
      id: "page-see-also",
      label: "See also",
      enabled: true,
      submenu: seeAlso.links.map((l, i) => ({
        id: `page-see-also-${i}`,
        label: l.title,
        enabled: true,
        hint: l.description ?? undefined,
        run: () => seeAlso.open(l.uri),
      })),
    });
  }
  if (source.openIn) standard.push(source.openIn);
  if (source.files) standard.push(source.files);
  if (source.git) standard.push(source.git);
  sections.push(standard);

  // The page's and its extensions' own, sorted by label: an action or a
  // command about the page's resource alone, or a submenu (by its name) of
  // the actions that share an explicit `submenu`.
  const loose: MenuItem[] = [];
  const submenus = new Map<string, MenuItem[]>();
  const into = (name: string, entry: MenuItem) => {
    const list = submenus.get(name);
    if (list) list.push(entry);
    else submenus.set(name, [entry]);
  };
  for (const a of inMenu.filter((x) => !x.standard)) {
    if (a.submenu) into(a.submenu, item(a));
    else loose.push(item(a));
  }
  for (const e of source.commands ?? []) {
    loose.push({ id: `ref-command-${e.id}`, label: e.label, enabled: e.enabled ?? true, run: e.run });
  }
  sections.push(
    [
      ...loose,
      ...[...submenus].map(([name, entries]) => ({
        id: `page-submenu-${name}`,
        label: name,
        enabled: true,
        submenu: entries.sort(byLabel),
      })),
    ].sort(byLabel),
  );

  const openWith = source.openWith;
  sections.push(
    openWith && openWith.options.length > 1
      ? [
          {
            id: "page-open-with",
            label: "View as",
            enabled: true,
            submenu: openWith.options.map((o) => ({
              id: `page-open-with-${o.name}`,
              label: o.title,
              enabled: true,
              checked: o.name === openWith.current,
              run: () => openWith.pick(o.name),
            })),
          },
        ]
      : [],
  );

  const panels: MenuItem[] = [];
  if (source.backlinks !== undefined) {
    panels.push({
      id: "page-backlinks",
      label: `Backlinks (${source.backlinks})…`,
      enabled: source.backlinks > 0,
      run: () => source.openPanel("backlinks"),
    });
  }
  if (source.outbound !== undefined) {
    panels.push({
      id: "page-outbound",
      label: `Outbound (${source.outbound})…`,
      enabled: source.outbound > 0,
      run: () => source.openPanel("outbound"),
    });
  }
  if (source.pin) {
    const why = source.pin.disabledReason;
    panels.push({
      id: "page-pin",
      label: why ? `Pin to Dashboard… (${why})` : "Pin to Dashboard…",
      enabled: !why,
      run: () => source.openPanel("pin"),
    });
  }
  sections.push(panels);

  return sections
    .filter((s) => s.length > 0)
    .flatMap((s, i) => (i === 0 ? s : [separator(`page-menu-separator-${i}`), ...s]));
}
