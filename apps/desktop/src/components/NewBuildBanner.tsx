import { useEffect, useState, useSyncExternalStore } from "react";

import type { BufferStore } from "../editor/buffers.js";
import { setNewBuildHandler } from "../tauri-bridge/transport.js";

/// The app that serves this page has a new version, so the page loads again.
/// Unsaved edits live only in the page: while a file has some, a strip says
/// so and the person reloads when they are ready.
export function NewBuildBanner({
  buffers,
  reload = () => window.location.reload(),
}: {
  buffers: Pick<BufferStore, "unsaved" | "subscribe">;
  reload?: () => void;
}) {
  const [waiting, setWaiting] = useState(false);
  const unsaved = useSyncExternalStore(buffers.subscribe, buffers.unsaved);

  useEffect(() => {
    setNewBuildHandler(() => {
      if (buffers.unsaved() === 0) reload();
      else setWaiting(true);
    });
    return () => setNewBuildHandler(null);
  }, [buffers, reload]);

  if (!waiting) return null;
  return (
    <div data-testid="new-build-banner" style={stripStyle}>
      <span>
        Oxplow was updated.{" "}
        {unsaved === 0
          ? "Reload this page to use the new version."
          : `${unsaved === 1 ? "1 file has" : `${unsaved} files have`} unsaved edits, which a reload drops: save them first.`}
      </span>
      <button type="button" data-testid="new-build-reload" onClick={reload} style={buttonStyle}>
        Reload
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
