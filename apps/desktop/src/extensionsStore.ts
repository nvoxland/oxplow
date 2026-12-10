import { useSyncExternalStore } from "react";

import { listExtensions, onRemoteReconnect, subscribeOxplowEvents, type Extension } from "./api.js";
import { recordOpError } from "./opErrors.js";
import { extensionsChanged } from "./viz/rerun.js";
import { rulesOf } from "./linkRules.js";

/**
 * The loaded extensions — the main worktree's, the same in every stream —
 * shared by every component that reads them: one `listExtensions` and one
 * event subscription, however many menus, slots and decorators are
 * mounted. The listing lives while something reads it and is dropped with
 * its last reader, so a later mount loads afresh. It reloads when the
 * extensions' definitions change (`extensionsChanged`).
 */
let value: Extension[] | null = null;
const listeners = new Set<() => void>();
/** The latest load; an older answer is dropped. */
let seq = 0;
let offEvents: (() => void) | null = null;
/** Ends when the newest load's answer is in. */
let latest: Promise<void> = Promise.resolve();

/** Ends once this load's answer is in, or a newer load's that replaced it. */
function load(): Promise<void> {
  const mine = ++seq;
  const settle = (next: Extension[]) => {
    if (mine !== seq || listeners.size === 0) return;
    value = next;
    for (const l of listeners) l();
  };
  const run: Promise<void> = listExtensions()
    .then(settle)
    .catch((e: unknown) => {
      if (mine !== seq || listeners.size === 0) return;
      recordOpError({ label: "Load extensions", message: e instanceof Error ? e.message : String(e) });
      settle(value ?? []);
    })
    .then(() => (latest === run ? undefined : latest));
  latest = run;
  return run;
}

let asked: Promise<void> | null = null;
/** Read the extensions again now; ends once every reader has the answer.
 *  Asked for several times at once (tabs drawn together), it is one load. */
export function reloadExtensions(): Promise<void> {
  if (asked) return asked;
  asked = load();
  queueMicrotask(() => {
    asked = null;
  });
  return asked;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  if (!offEvents) {
    load();
    const offChanges = subscribeOxplowEvents((event) => {
      if (extensionsChanged(event as Record<string, unknown>)) load();
    });
    // A change while the daemon was unreachable sent no event: reload on
    // reconnect.
    const offReconnect = onRemoteReconnect(load);
    offEvents = () => {
      offChanges();
      offReconnect();
    };
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) {
      offEvents?.();
      offEvents = null;
      value = null;
      seq++;
    }
  };
}

/** The extensions the app shows (`null` until the first load answers),
 *  re-rendering when they reload. */
export function useExtensions(): Extension[] | null {
  return useSyncExternalStore(subscribe, () => value);
}

/** The live extensions now, outside React (a terminal's link scan): what
 *  the window's `useExtensions` readers keep loaded; null until then. */
export function extensionsNow(): Extension[] | null {
  return value;
}

/** The enabled extensions' `links:` rules, as a JSON key (`linkRules.ts`
 *  `rulesOf`): a reader re-renders only when the rules change, not on
 *  every reload of the list. */
export function useLinkRulesKey(): string {
  return useSyncExternalStore(subscribe, () => JSON.stringify(rulesOf(value)));
}
