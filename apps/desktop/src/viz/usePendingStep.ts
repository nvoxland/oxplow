import { useRef } from "react";

/** A step (or page) set by a param answers only after the page re-runs. A
 *  press made before then goes on from the step the last press asked for,
 *  not from the one still shown: `current()` is that step, `ask(next)` notes
 *  one asked for. It is forgotten once the shown step changes. */
export function usePendingStep(shown: number): { current(): number; ask(next: number): void } {
  const pending = useRef<{ from: number; to: number } | null>(null);
  if (pending.current && pending.current.from !== shown) pending.current = null;
  return {
    // Read when pressed: a press made before a render sees the one before it.
    current: () => (pending.current && pending.current.from === shown ? pending.current.to : shown),
    ask(next) {
      pending.current = next === shown ? null : { from: shown, to: next };
    },
  };
}
