import { useCallback, useEffect, useState } from "react";

import { answerOpening, closeWindow, openingStatus } from "../api.js";
import type { OpeningAnswer, OpeningQuestion } from "../tauri-bridge/generated/bindings.js";

/// What each answer is called, by the kind of question.
const ANSWER_LABELS: Record<OpeningQuestion["kind"], Record<OpeningAnswer, string>> = {
  takeOver: { keep: "Take over", fresh: "Start fresh" },
  otherProject: { keep: "Keep its state", fresh: "Start fresh" },
};

/// A project's opening window (`windows.rs` `KIND_OPENING`): shown at once
/// while the project's daemon starts, so opening a project is never a few
/// seconds of nothing. The project's own window takes its place when the
/// daemon is ready. It asks the shell whether the start failed (an answer
/// waits there, so none is missed) and then says why, with Close. Cancel
/// or Escape while it starts closes it, which lets the project go.
///
/// Before the start, the shell may have a question for the person (a moved
/// checkout taking over its old state; another project at a reused path).
/// It shows here with its two answers; Enter gives the recommended one,
/// which has the focus, and Escape cancels the open.
export function OpeningProject({ dir, pollMs = 500 }: { dir: string; pollMs?: number }) {
  const [failure, setFailure] = useState<string | null>(null);
  const [question, setQuestion] = useState<OpeningQuestion | null>(null);
  const name = dir.replace(/\/+$/, "").split("/").pop() || dir;

  useEffect(() => {
    if (failure !== null || question !== null) return;
    let live = true;
    const timer = setInterval(() => {
      void openingStatus()
        .then((status) => {
          if (!live) return;
          if (status.failure) setFailure(status.failure);
          else if (status.question) setQuestion(status.question);
        })
        .catch(() => {});
    }, pollMs);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [failure, question, pollMs]);

  const close = useCallback(() => void closeWindow(), []);
  const answer = useCallback((given: OpeningAnswer) => {
    setQuestion(null);
    void answerOpening(given).catch((e: unknown) => setFailure(e instanceof Error ? e.message : String(e)));
  }, []);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") close();
      else if (e.key === "Enter" && question !== null) {
        e.preventDefault();
        answer(question.recommended);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [close, answer, question]);

  return (
    <div data-testid="opening-project" style={rootStyle}>
      <div style={cardStyle}>
        <h1 data-testid="opening-project-name" style={titleStyle}>
          {name}
        </h1>
        <code style={pathStyle}>{dir}</code>
        {question !== null ? (
          <div data-testid="opening-project-question">
            <p style={bodyStyle}>{question.text}</p>
            <div style={actionsStyle}>
              {(["fresh", "keep"] as const).map((given) => (
                <button
                  key={given}
                  type="button"
                  data-testid={`opening-project-${given}`}
                  autoFocus={given === question.recommended}
                  onClick={() => answer(given)}
                  style={given === question.recommended ? primaryButtonStyle : buttonStyle}
                >
                  {ANSWER_LABELS[question.kind][given]}
                </button>
              ))}
            </div>
          </div>
        ) : failure === null ? (
          <p style={bodyStyle}>Starting…</p>
        ) : (
          <div data-testid="opening-project-error" style={errorStyle}>
            Couldn’t open the project: {failure}
          </div>
        )}
        <div style={actionsStyle}>
          <button type="button" data-testid="opening-project-close" onClick={close} style={buttonStyle}>
            {failure === null ? "Cancel" : "Close"}
          </button>
        </div>
      </div>
    </div>
  );
}

const rootStyle: React.CSSProperties = {
  height: "100vh",
  display: "flex",
  alignItems: "center",
  justifyContent: "center",
  background: "var(--surface-app)",
  color: "var(--text-primary)",
  fontSize: "var(--text-sm)",
};

const cardStyle: React.CSSProperties = {
  width: 480,
  maxWidth: "90vw",
  background: "var(--surface-card)",
  border: "1px solid var(--border-subtle)",
  borderRadius: 10,
  padding: 28,
  boxSizing: "border-box",
};

const titleStyle: React.CSSProperties = {
  margin: "0 0 12px",
  fontSize: 18,
  fontWeight: "var(--weight-bold)" as unknown as number,
};

const bodyStyle: React.CSSProperties = {
  margin: "8px 0",
  color: "var(--text-secondary)",
  lineHeight: 1.5,
};

const pathStyle: React.CSSProperties = {
  display: "block",
  fontFamily: "var(--font-mono)",
  fontSize: "var(--text-xs)",
  color: "var(--text-secondary)",
  wordBreak: "break-all",
  margin: "0 0 8px",
};

const actionsStyle: React.CSSProperties = {
  display: "flex",
  justifyContent: "flex-end",
  gap: 8,
  marginTop: 20,
};

const buttonStyle: React.CSSProperties = {
  padding: "8px 16px",
  borderRadius: 6,
  cursor: "pointer",
  fontSize: "var(--text-sm)",
  background: "transparent",
  color: "var(--text-secondary)",
  border: "1px solid var(--border-subtle)",
};

const primaryButtonStyle: React.CSSProperties = {
  ...buttonStyle,
  background: "var(--accent)",
  color: "var(--accent-on-accent)",
  border: "1px solid var(--accent)",
};

const errorStyle: React.CSSProperties = {
  color: "var(--severity-critical)",
  border: "1px solid var(--severity-critical)",
  borderRadius: 6,
  padding: "8px 12px",
  marginTop: 12,
  fontSize: "var(--text-xs)",
};
