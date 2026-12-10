import type { KeyboardEvent, MouseEvent, ReactNode } from "react";
import { useCallback, useState } from "react";

import type { MenuItem } from "../menu.js";
import { recordOpError } from "../opErrors.js";
import { ContextMenu } from "./ContextMenu.js";

/**
 * Right-click affordance for per-row actions — the replacement for the
 * visible `⋯` kebab button the IA redesign once used. It opens the shared
 * {@link ContextMenu} popover with the same `MenuItem[]` payload the kebab
 * carried; we've committed back to right-click (see `.context/usability.md`)
 * so rows reclaim the kebab's horizontal space.
 *
 * Two shapes, one popover:
 *  - {@link useContextMenu} — call once in a list/parent that renders rows in
 *    a `.map()` (where a per-row hook can't run). Each row does
 *    `onContextMenu={(e) => open(e, items)}`; render `{menu}` once.
 *  - {@link useRowContextMenu} — bind the items up front when the row is its
 *    own component; spread `onContextMenu`/`onKeyDown` and render `{menu}`.
 *
 * The OS-native menu is already cancelled globally by
 * `installContextMenuSuppressor`; these handlers also cancel it locally so
 * the same code works in a plain browser (where suppression is just
 * `preventDefault` on `contextmenu` — standard DOM, no Tauri dependency).
 *
 * Keyboard parity: the key handler opens the same menu on the Menu key or
 * Shift+F10 for the focused row, anchored at its bounding rect, so
 * keyboard-first users never need the mouse.
 */
/** A menu's items, or the promise of them: a row whose menu needs the
 *  daemon's answer (a ref's commands, `refCommands.ts`) opens once it
 *  has it, where the person pointed. */
export type MenuItems = MenuItem[] | Promise<MenuItem[]>;

export function useContextMenu(): {
  open(event: MouseEvent, items: MenuItems, header?: string): void;
  /** Open at a point — for a menu asked for from elsewhere, whose own
   *  right-click already cancelled the native menu. */
  openAt(pos: { x: number; y: number }, items: MenuItems, header?: string): void;
  openForKey(event: KeyboardEvent, items: MenuItems, header?: string): void;
  /** The handlers that open `items`' menu on a right-click and from the
   *  keyboard, for an element to spread; built when asked for. */
  handlers(items: () => MenuItems, header?: string): { onContextMenu(event: MouseEvent): void; onKeyDown(event: KeyboardEvent): void };
  menu: ReactNode;
} {
  const [state, setState] = useState<{ pos: { x: number; y: number }; items: MenuItem[]; header?: string } | null>(null);

  const show = useCallback((pos: { x: number; y: number }, items: MenuItems, header?: string) => {
    if (Array.isArray(items)) {
      if (items.length > 0) setState({ pos, items, header });
      return;
    }
    items.then(
      (list) => {
        if (list.length > 0) setState({ pos, items: list, header });
      },
      (e: unknown) => recordOpError({ label: "Open menu", message: e instanceof Error ? e.message : String(e) }),
    );
  }, []);

  const open = useCallback(
    (event: MouseEvent, items: MenuItems, header?: string) => {
      // Always cancel the native menu on a surface that owns its own actions,
      // even when there are none to show, so the OS menu never leaks here.
      event.preventDefault();
      event.stopPropagation();
      show({ x: event.clientX, y: event.clientY }, items, header);
    },
    [show],
  );

  const openAt = show;

  const openForKey = useCallback(
    (event: KeyboardEvent, items: MenuItems, header?: string) => {
      const isMenuKey = event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey);
      if (!isMenuKey || (Array.isArray(items) && items.length === 0)) return;
      event.preventDefault();
      event.stopPropagation();
      // Anchor under the focused row, left-aligned to it.
      const rect = event.currentTarget.getBoundingClientRect();
      show({ x: rect.left, y: rect.bottom + 2 }, items, header);
    },
    [show],
  );

  const menu = state ? (
    <ContextMenu items={state.items} header={state.header} position={state.pos} onClose={() => setState(null)} />
  ) : null;

  const handlers = useCallback(
    (items: () => MenuItems, header?: string) => ({
      onContextMenu: (event: MouseEvent) => open(event, items(), header),
      onKeyDown: (event: KeyboardEvent) => {
        // Items are built for the key that opens the menu, not for every key.
        if (event.key === "ContextMenu" || event.key === "F10") openForKey(event, items(), header);
      },
    }),
    [open, openForKey],
  );

  return { open, openAt, openForKey, handlers, menu };
}

/**
 * Items-bound convenience wrapper around {@link useContextMenu} for rows that
 * are their own component.
 *
 * Usage:
 *   const { onContextMenu, onKeyDown, menu } = useRowContextMenu(items);
 *   return <div onContextMenu={onContextMenu} onKeyDown={onKeyDown}>… {menu}</div>;
 *
 * `header` titles the menu when the row doesn't show what it acts on. A
 * function builds the items when the menu is asked for, so what they say
 * is current (and they may be a promise).
 */
export function useRowContextMenu(items: MenuItem[] | (() => MenuItems), header?: string): {
  onContextMenu(event: MouseEvent): void;
  onKeyDown(event: KeyboardEvent): void;
  /** Open the same menu at a point: a ☰ beside the row (`MoreButton`). */
  openAt(pos: { x: number; y: number }): void;
  menu: ReactNode;
} {
  const { open, openForKey, openAt: openAtPoint, menu } = useContextMenu();
  const onContextMenu = useCallback(
    (event: MouseEvent) => open(event, typeof items === "function" ? items() : items, header),
    [open, items, header],
  );
  const onKeyDown = useCallback(
    (event: KeyboardEvent) => {
      const isMenuKey = event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey);
      if (isMenuKey) openForKey(event, typeof items === "function" ? items() : items, header);
    },
    [openForKey, items, header],
  );
  const openAt = useCallback(
    (pos: { x: number; y: number }) => openAtPoint(pos, typeof items === "function" ? items() : items, header),
    [openAtPoint, items, header],
  );
  return { onContextMenu, onKeyDown, openAt, menu };
}
