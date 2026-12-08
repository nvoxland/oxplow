import { useCallback, useEffect, useRef, useState } from "react";

import { closeWindow, setupProject } from "../api.js";
import { logUi } from "../logger.js";
import {
  ProjectScreen,
  ScreenError,
  screenActionsStyle,
  screenButtonProps,
  screenPrimaryButtonProps,
  screenTextStyle,
} from "./ProjectScreen.js";

/// First-run confirmation shown when a directory without an
/// `.oxplow/project.yaml` is opened (see the setup launch mode in
/// `.context/architecture.md`). It is the folder as the opening window shows
/// a project (`ProjectScreen`), with the question in place of the progress:
/// Create Project initializes the project and opens it (its opening
/// window comes next, in this window's place); Cancel closes this window.
/// Enter submits, Escape cancels.
export function ProjectSetup({ dir }: { dir: string }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const createRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    createRef.current?.focus();
  }, []);

  const handleCreate = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      await setupProject(dir);
      // setupProject opens the project and closes this window; nothing to do.
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e);
      setError(message);
      setBusy(false);
      logUi("warn", "project setup failed", { dir, error: message });
    }
  }, [dir]);

  const handleCancel = useCallback(() => {
    void closeWindow();
  }, []);

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape") handleCancel();
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [handleCancel]);

  return (
    <ProjectScreen testId="project-setup" dir={dir}>
      <form
        style={formStyle}
        onSubmit={(e) => {
          e.preventDefault();
          void handleCreate();
        }}
      >
        <p style={{ ...screenTextStyle, marginTop: 24, color: "var(--text-primary)" }}>
          This folder isn’t an oxplow project yet. Create one here?
        </p>
        <p style={hintStyle}>
          This adds a <code style={codeStyle}>.oxplow</code> folder to it for the project’s shared settings and
          extensions. Its other data stays in oxplow’s own folder, not in your project.
        </p>

        {error ? <ScreenError testId="project-setup-error" title="Couldn’t create the project" reason={error} /> : null}

        <div style={screenActionsStyle}>
          <button
            type="button"
            data-testid="project-setup-cancel"
            onClick={handleCancel}
            disabled={busy}
            {...screenButtonProps}
          >
            Cancel
          </button>
          <button
            ref={createRef}
            type="submit"
            data-testid="project-setup-create"
            disabled={busy}
            {...screenPrimaryButtonProps}
          >
            {busy ? "Creating…" : "Create Project"}
          </button>
        </div>
      </form>
    </ProjectScreen>
  );
}

const formStyle: React.CSSProperties = {
  alignSelf: "stretch",
  display: "flex",
  flexDirection: "column",
  alignItems: "center",
  margin: 0,
};

const hintStyle: React.CSSProperties = {
  ...screenTextStyle,
  marginTop: 6,
  fontSize: "var(--text-xs)",
  color: "var(--text-muted)",
};

const codeStyle: React.CSSProperties = {
  fontFamily: "var(--font-mono)",
  color: "var(--text-secondary)",
};
