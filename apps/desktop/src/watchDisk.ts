import { useEffect, useState } from "react";

import { onRemoteReconnect, subscribeWorkspaceEvents } from "./api.js";

/** Follow `streamId`'s worktree: a file changed on disk (debounced per
 *  path), or the daemon came back, and what changed meanwhile went unsaid. */
export function watchDisk(
  streamId: string,
  on: {
    changed(path: string): void;
    everythingChanged(): void;
  },
): () => void {
  const timers = new Map<string, ReturnType<typeof setTimeout>>();
  const offDisk = subscribeWorkspaceEvents(streamId, (event) => {
    if (event.overflow) on.everythingChanged();
    for (const path of event.paths) {
      const t = timers.get(path);
      if (t) clearTimeout(t);
      timers.set(
        path,
        setTimeout(() => {
          timers.delete(path);
          on.changed(path);
        }, 75),
      );
    }
  });
  const offReconnect = onRemoteReconnect(() => on.everythingChanged());
  return () => {
    offDisk();
    offReconnect();
    for (const t of timers.values()) clearTimeout(t);
  };
}

/** A number that goes up each time `path` may have changed in `streamId`'s
 *  worktree: what a view that shows the working file reads it again on.
 *  `path: null` watches nothing. */
export function useDiskVersion(streamId: string, path: string | null): number {
  const [version, setVersion] = useState(0);
  useEffect(() => {
    if (path === null) return;
    const bump = () => setVersion((v) => v + 1);
    return watchDisk(streamId, {
      changed: (changed) => {
        if (changed === path) bump();
      },
      everythingChanged: bump,
    });
  }, [streamId, path]);
  return version;
}
