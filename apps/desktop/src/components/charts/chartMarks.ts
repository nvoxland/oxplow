/**
 * A chart's marks (bars, points, tiles) as one pickable list: each mark
 * picks its row, the picked one is drawn selected, and the whole chart is
 * one tab stop (the picked mark, else the first) whose arrow keys move
 * between marks, as a table's rows are (usability.md "Keyboard"). A mark
 * opens its row's menu on a right-click and, as a control, on the Menu key
 * or Shift+F10.
 */
import type { KeyboardEvent, MouseEvent } from "react";

/** A mark's row menu. */
export interface MarkMenu {
  /** It holds more than Add to Context: worth a control of its own. */
  has: boolean;
  onContextMenu(e: MouseEvent): void;
  /** Opens it for the Menu key or Shift+F10, and uses the key up. */
  onKeyDown(e: KeyboardEvent): void;
}

/** What a chart's marks do: pick one (by its index), and say which holds
 *  the selection. */
export interface ChartMarks {
  pick(index: number): void;
  selected(index: number): boolean;
  /** Whether a click on the mark does something; left out, every mark's does. */
  live?(index: number): boolean;
  /** The mark's row menu; null for a mark that is no row. */
  menu?(index: number): MarkMenu | null;
}

/** Whether mark `index` is a control: a click does something, or its menu
 *  holds more than Add to Context. */
export function isControl(marks: ChartMarks, index: number): boolean {
  return (marks.live?.(index) ?? true) || (marks.menu?.(index)?.has ?? false);
}

/** The props of the element holding the marks drawn (`drawn`, indexes): a
 *  listbox named `label` when one of them is a control, else one picture
 *  (named `picture`, `label` when left out). */
export function marksListProps(marks: ChartMarks, drawn: readonly number[], label: string, picture = label) {
  return drawn.some((i) => isControl(marks, i)) ? { role: "listbox", "aria-label": label } : { role: "img", "aria-label": picture };
}

/** The mark of those drawn (`drawn`, indexes) that takes the tab stop:
 *  the picked one, else the first that is a control; -1 with none. */
export function tabStop(marks: ChartMarks, drawn: readonly number[]): number {
  const controls = drawn.filter((i) => isControl(marks, i));
  return controls.find((i) => marks.selected(i)) ?? controls[0] ?? -1;
}

/** Mark `index`'s cursor: a pointer where a click does something. */
export const markCursor = (marks: ChartMarks, index: number) => ((marks.live?.(index) ?? true) ? "pointer" : undefined);

/** Indexes `0..count`: every mark drawn. */
export const allMarks = (count: number) => Array.from({ length: count }, (_, i) => i);

/** Move focus to the mark `delta` away (clamped) in the same list. */
function focusMark(from: Element, delta: number | "first" | "last") {
  const list = from.closest('[role="listbox"]');
  if (!list) return;
  const all = [...list.querySelectorAll<HTMLElement | SVGElement>('[role="option"]')];
  const at = all.indexOf(from as HTMLElement);
  const next = delta === "first" ? 0 : delta === "last" ? all.length - 1 : Math.max(0, Math.min(all.length - 1, at + delta));
  all[next]?.focus();
}

export interface MarkProps {
  role?: "option";
  tabIndex?: number;
  "aria-selected"?: boolean;
  onClick?(): void;
  onKeyDown?(e: KeyboardEvent): void;
  onContextMenu?(e: MouseEvent): void;
}

/** The props of mark `index`: an option of the listbox that a click,
 *  Enter or Space picks, and the arrows, Home and End leave; `stop` is the
 *  mark that takes the tab stop (`tabStop`). A mark that is no control has
 *  its right-click alone. */
export function markProps(marks: ChartMarks, index: number, stop: number): MarkProps {
  const menu = marks.menu?.(index) ?? null;
  const { onContextMenu } = menu ?? {};
  if (!isControl(marks, index)) return { onContextMenu };
  return {
    onContextMenu,
    role: "option",
    tabIndex: index === stop ? 0 : -1,
    "aria-selected": marks.selected(index),
    onClick: () => marks.pick(index),
    onKeyDown: (e: KeyboardEvent) => {
      menu?.onKeyDown(e);
      if (e.defaultPrevented) return;
      const step: Record<string, number | "first" | "last"> = {
        ArrowRight: 1,
        ArrowDown: 1,
        ArrowLeft: -1,
        ArrowUp: -1,
        Home: "first",
        End: "last",
      };
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        marks.pick(index);
      } else if (e.key in step) {
        e.preventDefault();
        focusMark(e.currentTarget, step[e.key]!);
      }
    },
  };
}
