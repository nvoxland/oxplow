import { useEffect, useState } from "react";

import {
  isRemote,
  onRemoteConnectionState,
  refusedToken,
  remoteBaseUrl,
  type RemoteConnectionState,
} from "../tauri-bridge/transport.js";

/// What the banner shows. `hidden` while the connection is healthy;
/// `down` while the WS is dropped (transport keeps retrying with
/// backoff); `restored` once it comes back. On recovery the transport
/// auto-resyncs the client stores (see `onRemoteReconnect` in
/// transport.ts), so `restored` is just a brief non-blocking
/// confirmation — no reload prompt, and it auto-dismisses. The
/// daemon-side work (agents, watchers) ran through the gap either
/// way. `refused` when the daemon refused this window's token:
/// not a drop, so sticky — only reconnecting with the right token helps.
/// `removed` when the window is on another computer's host and its owner
/// removed this Mac there: sticky too, until this Mac connects again.
/// `ended` when the host said it is ending (the app that runs it quit): the
/// page keeps trying, slowly, until it starts again.
/// `closed` when other devices were turned off on the computer that runs it
/// (or their address changed): the page keeps trying, slowly.
export type BannerState = "hidden" | "down" | "restored" | "refused" | "removed" | "ended" | "closed";

/// How long the "reconnected" confirmation lingers before it
/// auto-dismisses (ms). Non-blocking — purely informational.
export const RESTORED_AUTO_DISMISS_MS = 4000;

/// Pure transition: drop → down; recovery after a drop → restored
/// (sticky until dismissed); an "up" with no preceding drop (the
/// initial connect) stays hidden.
export function nextBannerState(prev: BannerState, event: RemoteConnectionState): BannerState {
  if (prev === "refused" || prev === "removed") return prev;
  if (event === "refused" || event === "removed") return event;
  if (event === "ended" || event === "closed") return event;
  if (event === "down") return prev === "ended" || prev === "closed" ? prev : "down";
  return prev === "down" || prev === "ended" || prev === "closed" ? "restored" : prev;
}

/// Top-of-window strip shown only in remote mode. Mounted once in App.
export function RemoteConnectionBanner() {
  const [state, setState] = useState<BannerState>("hidden");

  useEffect(() => {
    if (!isRemote()) return;
    const unsubscribe = onRemoteConnectionState((event) => {
      setState((prev) => nextBannerState(prev, event));
    });
    // A token refused before this mounted (the first calls) fired its
    // one event already: start from it.
    const refused = refusedToken();
    if (refused !== null) setState(refused);
    return unsubscribe;
  }, []);

  // The "reconnected" confirmation is informational only — auto-dismiss
  // it after a few seconds so it doesn't linger over the UI.
  useEffect(() => {
    if (state !== "restored") return;
    const t = setTimeout(() => setState("hidden"), RESTORED_AUTO_DISMISS_MS);
    return () => clearTimeout(t);
  }, [state]);

  if (!isRemote() || state === "hidden") return null;

  if (state === "refused") {
    return (
      <div data-testid="remote-banner-refused" style={{ ...stripStyle, ...downStyle }}>
        <span>
          This window's token was refused at {remoteBaseUrl()}. Close it and open the project
          again.
        </span>
      </div>
    );
  }

  if (state === "removed") {
    return (
      <div data-testid="remote-banner-removed" style={{ ...stripStyle, ...downStyle }}>
        <span>
          This Mac was removed on the computer that runs this project ({remoteBaseUrl()}). Connect to
          that computer again from the launcher, then open the project.
        </span>
      </div>
    );
  }

  if (state === "ended") {
    return (
      <div data-testid="remote-banner-ended" style={{ ...stripStyle, ...downStyle }}>
        <span>
          Oxplow was quit on the computer that runs it, so its projects stopped. This page connects
          again when Oxplow starts there.
        </span>
      </div>
    );
  }

  if (state === "closed") {
    return (
      <div data-testid="remote-banner-closed" style={{ ...stripStyle, ...downStyle }}>
        <span>
          Other devices were turned off on the computer that runs Oxplow, or its address changed.
          This page connects again when they are turned back on there.
        </span>
      </div>
    );
  }

  if (state === "down") {
    return (
      <div data-testid="remote-banner-down" style={{ ...stripStyle, ...downStyle }}>
        <span>
          Connection lost ({remoteBaseUrl()}) — reconnecting… Agent work keeps running where Oxplow
          runs.
        </span>
      </div>
    );
  }

  return (
    <div data-testid="remote-banner-restored" style={{ ...stripStyle, ...restoredStyle }}>
      <span>Connection restored — state resynced.</span>
      <button
        type="button"
        data-testid="remote-banner-dismiss"
        onClick={() => setState("hidden")}
        style={buttonStyle}
      >
        Dismiss
      </button>
    </div>
  );
}

const stripStyle: React.CSSProperties = {
  position: "fixed",
  top: 0,
  left: 0,
  right: 0,
  zIndex: 1000,
  display: "flex",
  alignItems: "center",
  justifyContent: "center",
  gap: 12,
  padding: "6px 12px",
  fontSize: "var(--text-xs)",
};

const downStyle: React.CSSProperties = {
  background: "var(--severity-critical)",
  color: "var(--accent-on-accent)",
};

const restoredStyle: React.CSSProperties = {
  background: "var(--accent)",
  color: "var(--accent-on-accent)",
};

const buttonStyle: React.CSSProperties = {
  padding: "2px 10px",
  background: "var(--banner-control-bg)",
  color: "inherit",
  border: "1px solid var(--banner-control-border)",
  borderRadius: 4,
  cursor: "pointer",
  fontSize: "var(--text-xs)",
};
