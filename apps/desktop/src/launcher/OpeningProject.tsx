import { useCallback, useEffect, useRef, useState } from "react";

import { answerOpening, closeWindow, openingStatus } from "../api.js";
import type { OpeningAnswer, OpeningQuestion } from "../tauri-bridge/generated/bindings.js";
import {
  ProjectScreen,
  ScreenError,
  projectName,
  screenActionsStyle,
  screenButtonProps,
  screenTextStyle,
} from "./ProjectScreen.js";

/// What each answer is called, by the kind of question.
const ANSWER_LABELS: Record<OpeningQuestion["kind"], Record<OpeningAnswer, string>> = {
  takeOver: { keep: "Take over", fresh: "Start fresh" },
  otherProject: { keep: "Keep its state", fresh: "Start fresh" },
};

/// A project's opening window (`windows.rs` `KIND_OPENING`): shown at once
/// while the project's daemon starts, so opening a project is never a few
/// seconds of nothing. A project that was just created opens through it
/// too. The project's own window takes its place when the daemon is ready.
///
/// While it starts: the project (`ProjectScreen`), a progress bar that
/// runs, and "Starting…"; after `slowMs` it says the start is slow, so a
/// long one doesn't read as stuck (the shell gives up by itself after
/// minutes, and then says why). It asks the shell whether the start failed
/// (an answer waits there, so none is missed) and then says why, with
/// Close in focus. Cancel or Escape while it starts closes it, which lets
/// the project go.
///
/// Before the start, the shell may have a question for the person (a moved
/// checkout taking over its old state; another project at a reused path).
/// It shows here with its two answers. Either can lose or give away state,
/// so neither is a default: the focus starts on Cancel, Enter acts on the
/// focused button, and Escape cancels the open.
export function OpeningProject({
  dir,
  pollMs = 500,
  slowMs = 10_000,
}: {
  dir: string;
  pollMs?: number;
  slowMs?: number;
}) {
  const [failure, setFailure] = useState<string | null>(null);
  const [question, setQuestion] = useState<OpeningQuestion | null>(null);
  const [slow, setSlow] = useState(false);
  const name = projectName(dir);
  const closeRef = useRef<HTMLButtonElement>(null);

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

  useEffect(() => {
    const timer = setTimeout(() => setSlow(true), slowMs);
    return () => clearTimeout(timer);
  }, [slowMs]);

  // Failed: Close is all there is to do, so Enter does it.
  useEffect(() => {
    if (failure !== null) closeRef.current?.focus();
  }, [failure]);

  const close = useCallback(() => void closeWindow(), []);
  const answer = useCallback((given: OpeningAnswer) => {
    setQuestion(null);
    void answerOpening(given).catch((e: unknown) => setFailure(e instanceof Error ? e.message : String(e)));
  }, []);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") close();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [close]);

  return (
    <ProjectScreen testId="opening-project" dir={dir}>
      {question !== null ? (
        <div data-testid="opening-project-question">
          <p style={{ ...screenTextStyle, marginTop: 24 }}>{question.text}</p>
          <div style={screenActionsStyle}>
            {(["fresh", "keep"] as const).map((given) => (
              <button
                key={given}
                type="button"
                data-testid={`opening-project-${given}`}
                onClick={() => answer(given)}
                {...screenButtonProps}
              >
                {ANSWER_LABELS[question.kind][given]}
              </button>
            ))}
          </div>
        </div>
      ) : failure === null ? (
        <>
          <div role="progressbar" aria-label={`Starting ${name}`} style={trackStyle}>
            <div className="oxplow-screen-progress" style={barStyle} />
          </div>
          <p role="status" style={{ ...screenTextStyle, marginTop: 14 }}>
            Starting…
          </p>
          {slow ? (
            <p data-testid="opening-project-slow" className="oxplow-screen-in" style={slowStyle}>
              This is taking longer than usual, but it is still starting.
            </p>
          ) : null}
        </>
      ) : (
        <ScreenError testId="opening-project-error" title={`Couldn’t open ${name}`} reason={failure} />
      )}
      <div style={screenActionsStyle}>
        <button
          ref={closeRef}
          // A new question takes the focus to Cancel: no answer is a default.
          key={question === null ? "close" : "close-asking"}
          type="button"
          data-testid="opening-project-close"
          autoFocus={question !== null}
          title={failure === null ? "Stop opening this project (Esc)" : "Close this window (Esc)"}
          onClick={close}
          {...screenButtonProps}
        >
          {failure === null ? "Cancel" : "Close"}
        </button>
      </div>
    </ProjectScreen>
  );
}

const trackStyle: React.CSSProperties = {
  position: "relative",
  width: 200,
  height: 3,
  marginTop: 32,
  borderRadius: "var(--radius-pill)",
  background: "var(--border-subtle)",
  overflow: "hidden",
};

const barStyle: React.CSSProperties = {
  position: "absolute",
  inset: 0,
  width: "33%",
  borderRadius: "var(--radius-pill)",
  background: "var(--accent)",
};

const slowStyle: React.CSSProperties = {
  ...screenTextStyle,
  marginTop: 4,
  fontSize: "var(--text-xs)",
  color: "var(--text-muted)",
};
