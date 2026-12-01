// The right-click menu of a center tab, as a pure function so another shell
// (a tablet tab strip) builds the same menu. React-free: the strip passes in
// what it knows and the handlers to call.

import type { MenuItem } from "../../menu.js";
import type { WindowTab } from "../../window/windowTab.js";
import { tabsToCloseOthers, tabsToCloseRight, type ClosableTab } from "./tabClose.js";

export interface TabMenuInput {
  tab: WindowTab;
  /** The strip's open tabs in order; a pinned tab is passed as not closable. */
  bulkClosable: ClosableTab[];
  activeId: string;
  /** Without it the menu has no close entries. */
  onClose?(id: string): void;
  onActivate(id: string): void;
}

/** Close the clicked tab or a batch of its neighbors. A batch that closes
 *  the active tab selects the clicked tab. */
export function buildTabMenu({ tab, bulkClosable, activeId, onClose, onActivate }: TabMenuInput): MenuItem[] {
  if (!onClose) return [];
  // Close a batch through the single-tab close path, then, only if that swept
  // away the active tab, fall the selection back to the anchor.
  const closeMany = (ids: string[]): void => {
    if (ids.length === 0) return;
    const closingActive = ids.includes(activeId);
    for (const id of ids) onClose(id);
    if (closingActive) onActivate(tab.id);
  };
  const others = tabsToCloseOthers(bulkClosable, tab.id);
  const toRight = tabsToCloseRight(bulkClosable, tab.id);
  const items: MenuItem[] = [];
  if (tab.closable && !tab.pinned) {
    items.push({ id: "tab.close", label: "Close", enabled: true, run: () => onClose(tab.id) });
  }
  items.push({ id: "tab.close-others", label: "Close Other Tabs", enabled: others.length > 0, run: () => closeMany(others) });
  items.push({ id: "tab.close-right", label: "Close Tabs to the Right", enabled: toRight.length > 0, run: () => closeMany(toRight) });
  return items;
}
