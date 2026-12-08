import type React from "react";
import type { ReactNode } from "react";

import appIcon from "../../src-tauri/icons/128x128.png";

/// The last part of a folder's path: the name a project goes by.
export function projectName(dir: string): string {
  return dir.replace(/\/+$/, "").split("/").pop() || dir;
}

/// The look of a window that is about one project and nothing else yet:
/// the opening window (`OpeningProject`) and the create-project
/// confirmation (`ProjectSetup`). The app's mark, the folder's name and
/// its path, centred on the app surface, then what the screen has to say.
/// No card: the window is on its way to being the project, not a dialog
/// over one.
///
/// These windows have no title bar of their own (the shell hides it), so
/// the empty space drags the window; Tauri drags only from the elements
/// that carry `data-tauri-drag-region`, so the controls stay clickable.
export function ProjectScreen({ testId, dir, children }: { testId: string; dir: string; children: ReactNode }) {
  return (
    <div data-testid={testId} data-tauri-drag-region style={rootStyle}>
      <div data-tauri-drag-region className="oxplow-screen-in" style={columnStyle}>
        <img
          data-testid="project-screen-mark"
          src={appIcon}
          width={64}
          height={64}
          alt=""
          draggable={false}
          style={markStyle}
        />
        <h1 data-testid="project-screen-name" style={nameStyle}>
          {projectName(dir)}
        </h1>
        <code data-testid="project-screen-path" title={dir} style={pathStyle}>
          {dir}
        </code>
        {children}
      </div>
    </div>
  );
}

/// What went wrong, where the screen's progress or question was: said
/// once in words, then the reason as the shell gave it (selectable, so it
/// can be copied into a report).
export function ScreenError({ testId, title, reason }: { testId: string; title?: string; reason: string }) {
  return (
    <div data-testid={testId} role="alert" style={errorStyle}>
      {title ? <div style={errorTitleStyle}>{title}</div> : null}
      <div style={errorReasonStyle}>{reason}</div>
    </div>
  );
}

const rootStyle: React.CSSProperties = {
  height: "100vh",
  display: "flex",
  flexDirection: "column",
  alignItems: "center",
  // A little above the middle: the optical centre of a tall window.
  justifyContent: "center",
  paddingBottom: "8vh",
  boxSizing: "border-box",
  background: "var(--surface-app)",
  color: "var(--text-primary)",
  fontSize: "var(--text-sm)",
  userSelect: "none",
  WebkitUserSelect: "none",
  cursor: "default",
};

const columnStyle: React.CSSProperties = {
  width: 420,
  maxWidth: "86vw",
  display: "flex",
  flexDirection: "column",
  alignItems: "center",
  textAlign: "center",
};

const markStyle: React.CSSProperties = {
  display: "block",
  // The icon's artwork is a rounded tile with a clear margin around it, so
  // the shadow follows the tile (a box-shadow would follow the square).
  filter: "drop-shadow(var(--shadow-raised))",
  pointerEvents: "none",
};

const nameStyle: React.CSSProperties = {
  margin: "18px 0 0",
  fontSize: 24,
  lineHeight: 1.2,
  letterSpacing: "-0.01em",
  fontWeight: "var(--weight-bold)" as unknown as number,
  maxWidth: "100%",
  overflowWrap: "anywhere",
};

const pathStyle: React.CSSProperties = {
  display: "block",
  margin: "6px 0 0",
  fontFamily: "var(--font-mono)",
  fontSize: "var(--text-xs)",
  lineHeight: 1.5,
  color: "var(--text-muted)",
  maxWidth: "100%",
  overflowWrap: "anywhere",
};

/// Under the path: the screen's one line of prose (a status, a question).
export const screenTextStyle: React.CSSProperties = {
  margin: 0,
  color: "var(--text-secondary)",
  lineHeight: 1.5,
};

/// The screen's buttons, in a row under everything else.
export const screenActionsStyle: React.CSSProperties = {
  display: "flex",
  justifyContent: "center",
  gap: 8,
  marginTop: 28,
};

const screenButtonStyle: React.CSSProperties = {
  minWidth: 88,
  padding: "7px 16px",
  borderRadius: "var(--radius-md)",
  cursor: "pointer",
  fontSize: "var(--text-sm)",
  fontWeight: "var(--weight-medium)" as unknown as number,
};

/// Colours and hover come from the class (`oxplow-screen-button`,
/// `index.html`): an inline style can't say hover.
export const screenButtonProps = {
  className: "oxplow-screen-button",
  style: screenButtonStyle,
} as const;

export const screenPrimaryButtonProps = {
  className: "oxplow-screen-button oxplow-screen-button-primary",
  style: screenButtonStyle,
} as const;

const errorStyle: React.CSSProperties = {
  alignSelf: "stretch",
  marginTop: 24,
  padding: "12px 14px",
  textAlign: "left",
  background: "var(--surface-card)",
  border: "1px solid var(--border-subtle)",
  borderLeft: "3px solid var(--severity-critical)",
  borderRadius: "var(--radius-md)",
  userSelect: "text",
  WebkitUserSelect: "text",
  cursor: "auto",
};

const errorTitleStyle: React.CSSProperties = {
  fontWeight: "var(--weight-medium)" as unknown as number,
  color: "var(--text-primary)",
  marginBottom: 4,
};

const errorReasonStyle: React.CSSProperties = {
  color: "var(--text-secondary)",
  fontSize: "var(--text-xs)",
  lineHeight: 1.5,
  whiteSpace: "pre-wrap",
  overflowWrap: "anywhere",
  maxHeight: "30vh",
  overflowY: "auto",
};
