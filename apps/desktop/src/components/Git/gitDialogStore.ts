/// Which of Git ▸'s dialogs is open (`gitMenu.ts`): Compare with… for a
/// file, Rollback… over the stream's changes. Opened from any menu
/// (a tree row, the terminal, a link), drawn once by `GitDialogs` in the
/// window's tab area, while the window shows the stream it was opened in.
import { useSyncExternalStore } from "react";

export type GitDialog = { stream: string } & (
  | { kind: "compare"; path: string }
  | { kind: "rollback"; paths: string[]; checked: string[] }
);

let open: GitDialog | null = null;
const listeners = new Set<() => void>();

function set(next: GitDialog | null): void {
  open = next;
  for (const l of listeners) l();
}

export const openCompareWith = (stream: string, path: string): void => set({ stream, kind: "compare", path });
export const openRollback = (stream: string, paths: string[], checked: string[]): void => set({ stream, kind: "rollback", paths, checked });
export const closeGitDialog = (): void => set(null);

/** The open dialog, re-rendering when it changes. */
export function useGitDialog(): GitDialog | null {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => open,
  );
}
