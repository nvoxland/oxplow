/// One browser keeps one window per project (`.context/remote-daemon.md`
/// "One window per device"), and the newest page load takes it over. So a
/// tab asks first: the tab that holds the project answers on a channel the
/// browser's tabs share, with what taking over would lose.
import { getDevice } from "../device.js";
import { remoteBaseUrl } from "../tauri-bridge/transport.js";

/** As much of a `BroadcastChannel` as this needs. */
export interface TabChannel {
  onmessage: ((event: MessageEvent<unknown>) => void) | null;
  postMessage(data: unknown): void;
  close(): void;
}

/** The tab that holds the project: how many of its files have unsaved edits. */
export interface OtherTab {
  unsaved: number;
}

/** How long a new tab waits for the one that holds the project. Most loads
 *  have no other tab and wait all of it. */
const ANSWER_MS = 200;

/** This project's channel between this browser's tabs; null where the
 *  browser has none. */
function projectChannel(): TabChannel | null {
  if (typeof BroadcastChannel === "undefined") return null;
  return new BroadcastChannel(`oxplow:${getDevice().id}:${remoteBaseUrl() ?? ""}`);
}

/** Answer the tabs that ask, until the returned stop. `held` says what this
 *  tab holds; null once another took over, and then nobody answers. */
export function answerOtherTabs(held: () => OtherTab | null, open: () => TabChannel | null = projectChannel): () => void {
  const channel = open();
  if (!channel) return () => {};
  channel.onmessage = ({ data }) => {
    const mine = data === "ask" ? held() : null;
    if (mine) channel.postMessage(mine);
  };
  return () => channel.close();
}

/** The tab that holds this project, or null when none answers in `ms`. */
export function askOtherTab(open: () => TabChannel | null = projectChannel, ms: number = ANSWER_MS): Promise<OtherTab | null> {
  const channel = open();
  if (!channel) return Promise.resolve(null);
  return new Promise((resolve) => {
    const done = (other: OtherTab | null) => {
      clearTimeout(timer);
      channel.close();
      resolve(other);
    };
    const timer = setTimeout(() => done(null), ms);
    channel.onmessage = ({ data }) => {
      // Another tab's question arrives here too.
      const unsaved = (data as Partial<OtherTab> | null)?.unsaved;
      if (typeof unsaved === "number") done({ unsaved });
    };
    channel.postMessage("ask");
  });
}

/** Whether to ask the person before taking the project from `other`. A tab
 *  they loaded again (Use it here, the browser's reload) is the one they
 *  want, so it asks only when the other would lose edits. */
export function mustAsk(other: OtherTab | null, reloaded: boolean): other is OtherTab {
  return other !== null && (!reloaded || other.unsaved > 0);
}

/** Whether this page load is a reload of its tab. */
export function wasReloaded(): boolean {
  const [load] = performance.getEntriesByType("navigation") as PerformanceNavigationTiming[];
  return load?.type === "reload";
}

/** "1 file has unsaved edits", "3 files have unsaved edits". */
export function unsavedFiles(count: number): string {
  return count === 1 ? "1 file has unsaved edits" : `${count} files have unsaved edits`;
}
