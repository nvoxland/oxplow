/**
 * The right-click menu of a link, one builder for every surface that draws
 * a link to an oxplow ref, a file or a web URL (`RouteLink`, a markdown
 * link): in the fixed order of `.context/usability.md` "Per-row actions",
 * Open, Open in new tab, Add to Context (the link's target), Open In ▸
 * (`openIn.ts`), Copy link, then the commands about the target
 * (`withLinkOffers`: Git ▸, the extensions' groups, asked as the menu opens).
 * Monaco and the terminal keep their own menus.
 */
import { copyText } from "../clipboard.js";
import { addToContext } from "../contextBasket.js";
import { offersForRef } from "../components/refCommands.js";
import type { CommandEntry } from "../components/quickOpenResults.js";
import type { MenuItem } from "../menu.js";
import { openInForRef, withLinkOffers } from "../openIn.js";

/** Open, Open in new tab and Add to Context for `ref`: what every link's
 *  menu starts with. `open` is null where nothing opens in a tab. */
export function linkHeadItems(ref: string, open: ((newTab: boolean) => void) | null): MenuItem[] {
  return [
    ...(open
      ? [
          { id: "open", label: "Open", enabled: true, run: () => open(false) },
          { id: "open-new", label: "Open in new tab", enabled: true, run: () => open(true) },
        ]
      : []),
    { id: "add-to-context", label: "Add to Context", enabled: true, icon: "at-sign", run: () => void addToContext({ uri: ref }) },
  ];
}

/** A link to `ref`'s menu items, before the daemon's commands. */
export function linkMenuItems(ref: string, open: ((newTab: boolean) => void) | null): MenuItem[] {
  const elsewhere = openInForRef(ref);
  return [
    ...linkHeadItems(ref, open),
    ...(elsewhere ? [elsewhere] : []),
    { id: "copy-link", label: "Copy link", enabled: true, run: () => void copyText(ref) },
  ];
}

/** The menu of a link to what its row is about (a page's row whose links
 *  name one thing): the link's Open, Open in new tab and Copy link, then
 *  the row's whole menu (Add to Context, the page's row actions, Open In ▸,
 *  Git ▸, the commands about it), so the name of a file on the Files page
 *  offers Rename and Delete as well as Show History. */
export async function rowLinkMenu(ref: string, open: ((newTab: boolean) => void) | null, row: MenuItem[] | Promise<MenuItem[]>): Promise<MenuItem[]> {
  return [
    ...linkHeadItems(ref, open).filter((i) => i.id !== "add-to-context"),
    { id: "copy-link", label: "Copy link", enabled: true, run: () => void copyText(ref) },
    ...(await row),
  ];
}

/** `linkMenuItems` as the menu opens, with the commands about `ref` (their
 *  `ui.about`) the daemon says apply to it now. */
export function linkMenuAtOpen(
  ref: string,
  open: ((newTab: boolean) => void) | null,
  offers: (ref: string) => Promise<CommandEntry[]> = offersForRef,
): Promise<MenuItem[]> {
  return withLinkOffers(linkMenuItems(ref, open), ref, offers);
}
