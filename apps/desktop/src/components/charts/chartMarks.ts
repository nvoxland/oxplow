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

/** The mark that takes the tab stop: the picked one, else the first. */
function tabStop(marks: ChartMarks, count: number): number {
  for (let i = 0; i < count; i++) if (marks.selected(i)) return i;
  return 0;
}

/** Move focus to the mark `delta` away (clamped) in the same list. */
function focusMark(from: Element, delta: number | "first" | "last") {
  const list = from.closest('[role="listbox"]');
  if (!list) return;
  const all = [...list.querySelectorAll<HTMLElement | SVGElement>('[role="option"]')];
  const at = all.indexOf(from as HTMLElement);
  const next = delta === "first" ? 0 : delta === "last" ? all.length - 1 : Math.max(0, Math.min(all.length - 1, at + delta));
  all[next]?.focus();
}

/** The props of mark `index` of `count`: an option of the listbox that a
 *  click, Enter or Space picks, and the arrows, Home and End leave. */
export function markProps(marks: ChartMarks, index: number, count: number) {
  return {
    role: "option",
    tabIndex: index === tabStop(marks, count) ? 0 : -1,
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
