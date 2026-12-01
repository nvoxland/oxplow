/**
 * A chart's marks (bars, points, tiles) as one pickable list: each mark
 * picks its row, the picked one is drawn selected, and the whole chart is
 * one tab stop (the picked mark, else the first) whose arrow keys move
 * between marks, as a table's rows are (usability.md "Keyboard").
 */
import type { KeyboardEvent } from "react";

/** What a chart's marks do: pick one (by its index), and say which holds
 *  the selection. */
export interface ChartMarks {
  pick(index: number): void;
  selected(index: number): boolean;
}

/** The props of the element holding the marks: a listbox named `label`. */
export function marksListProps(label: string) {
  return { role: "listbox", "aria-label": label };
}

/** The mark of those drawn (`drawn`, indexes) that takes the tab stop:
 *  the picked one, else the first drawn. */
export function tabStop(marks: ChartMarks, drawn: readonly number[]): number {
  return drawn.find((i) => marks.selected(i)) ?? drawn[0] ?? -1;
}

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

/** The props of mark `index`: an option of the listbox that a click,
 *  Enter or Space picks, and the arrows, Home and End leave; `stop` is the
 *  mark that takes the tab stop (`tabStop`). */
export function markProps(marks: ChartMarks, index: number, stop: number) {
  return {
    role: "option",
    tabIndex: index === stop ? 0 : -1,
    "aria-selected": marks.selected(index),
    onClick: () => marks.pick(index),
    onKeyDown: (e: KeyboardEvent) => {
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
