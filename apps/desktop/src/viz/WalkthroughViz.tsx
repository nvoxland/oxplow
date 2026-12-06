/**
 * `walkthrough` viz: a guided walk through code, one step at a time. The
 * step list sits beside the step in view: its title, its text (Markdown)
 * and the code its anchor names, as the reader's stream has it now (the
 * loader's `anchors:` resolved it: `anchor_path`, `anchor_from`,
 * `anchor_to`, `anchor_state`). A step whose code changed since it was
 * written, or is gone, says so. Previous, Next and the arrow keys move;
 * with `walkthrough.step` the step is that param, so a link or a reload
 * opens it. The view itself holds focus, so the arrow keys work after a
 * click on any of its buttons (WebKit focuses no clicked button).
 */
import { usePendingStep } from "./usePendingStep.js";
import { useRef, useState } from "react";

import { Markdown } from "../components/Markdown/Markdown.js";
import type { TabRef } from "../tabs/tabState.js";
import type { SqlCell, VizRun } from "../tauri-bridge/generated/bindings.js";
import { CodeViz } from "./CodeViz.js";
import { formatCell } from "./vizModel.js";

export interface WalkStep {
  title: string;
  body: string | null;
  path: string | null;
  from: number | null;
  to: number | null;
  state: string | null;
  row: SqlCell[];
}

/** The steps, in row order. */
export function walkSteps(run: VizRun): WalkStep[] {
  const cols = run.result.columns;
  const at = (name: string | null | undefined) => (name ? cols.indexOf(name) : -1);
  const w = run.config.walkthrough;
  const [title, body, path, from, to, state] = [w?.title, w?.body, "anchor_path", "anchor_from", "anchor_to", "anchor_state"].map(at);
  const text = (r: SqlCell[], i: number) => (i < 0 || r[i] === null || r[i] === undefined || r[i] === "" ? null : formatCell(r[i]!));
  const num = (r: SqlCell[], i: number) => (i < 0 || typeof r[i] !== "number" ? null : (r[i] as number));
  return run.result.rows.map((r) => ({
    title: text(r, title!) ?? "",
    body: text(r, body!),
    path: text(r, path!),
    from: num(r, from!),
    to: num(r, to!),
    state: text(r, state!),
    row: r,
  }));
}

/** What a step's anchor state says to the reader, when it says anything. */
const STATE_TEXT: Record<string, { text: string; tone: string }> = {
  changed: { text: "This code changed since this step was written: check the text against it.", tone: "var(--status-waiting)" },
  missing: { text: "The code this step points at isn't in this stream.", tone: "var(--severity-critical)" },
  pin_gone: { text: "The version this step was written against is gone, so a change can't be told.", tone: "var(--text-muted)" },
  invalid: { text: "This step's anchor isn't a symbol or a file range, so it shows no code.", tone: "var(--severity-critical)" },
};

export function WalkthroughViz({
  run,
  streamId,
  onSetParam,
  onOpenPage,
  isPage,
}: {
  run: VizRun;
  streamId: string | null;
  onSetParam?(name: string, value: SqlCell): void;
  onOpenPage?(ref: TabRef): void;
  isPage: boolean;
}) {
  const steps = walkSteps(run);
  const param = run.config.walkthrough?.step ?? null;
  const [local, setLocal] = useState(0);
  const box = useRef<HTMLDivElement | null>(null);
  const held = param ? Number(run.params[param] ?? 0) : local;
  const at = Number.isFinite(held) ? Math.max(0, Math.min(steps.length - 1, Math.floor(held))) : 0;
  // Only a step set by a param answers late (after the page re-runs).
  const asked = usePendingStep(at);
  const go = (i: number) => {
    const now = param && onSetParam ? asked.current() : at;
    // The view keeps focus, so the arrows go on working after a click.
    if (!box.current?.contains(document.activeElement) || document.activeElement instanceof HTMLButtonElement) box.current?.focus();
    const next = Math.max(0, Math.min(steps.length - 1, i));
    if (next === now) return;
    if (param && onSetParam) {
      asked.ask(next);
      onSetParam(param, String(next));
    } else setLocal(next);
  };
  const step = steps[at];
  if (!step) return <div data-testid="viz-walkthrough" />;
  const said = step.state ? STATE_TEXT[step.state] : undefined;
  const lines = step.from !== null && step.to !== null ? `${step.from}-${step.to}` : null;

  return (
    <div
      ref={box}
      data-testid="viz-walkthrough"
      tabIndex={-1}
      aria-label="Walkthrough"
      onKeyDown={(e) => {
        if (e.defaultPrevented || e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement) return;
        if (e.key === "ArrowRight" || e.key === "ArrowDown") {
          e.preventDefault();
          go((param && onSetParam ? asked.current() : at) + 1);
        } else if (e.key === "ArrowLeft" || e.key === "ArrowUp") {
          e.preventDefault();
          go((param && onSetParam ? asked.current() : at) - 1);
        }
      }}
      style={{ display: "grid", gridTemplateColumns: "minmax(140px, 200px) 1fr", gap: 16, alignItems: "start", outline: "none" }}
    >
      <ol aria-label="Steps" style={{ listStyle: "none", margin: 0, padding: 0, fontSize: "var(--text-sm)" }}>
        {steps.map((s, i) => (
          <li key={i}>
            <button
              type="button"
              data-testid="viz-walkthrough-step"
              aria-current={i === at ? "step" : undefined}
              onClick={() => go(i)}
              style={{
                display: "block",
                width: "100%",
                textAlign: "left",
                background: i === at ? "var(--accent-soft-bg)" : "none",
                border: "none",
                borderLeft: `2px solid ${i === at ? "var(--accent)" : "var(--border-subtle)"}`,
                padding: "4px 8px",
                color: i === at ? "var(--text-primary)" : "var(--text-secondary)",
                font: "inherit",
                cursor: "pointer",
              }}
            >
              {s.title}
            </button>
          </li>
        ))}
      </ol>
      <div style={{ minWidth: 0 }}>
        <div style={{ display: "flex", alignItems: "center", gap: 8, marginBottom: 6 }}>
          <span data-testid="viz-walkthrough-where" style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
            Step {at + 1} of {steps.length}
            {step.path ? ` · ${step.path}${lines ? `:${lines}` : ""}` : ""}
          </span>
          <span style={{ marginLeft: "auto", display: "flex", gap: 4 }}>
            <button type="button" className="ox-button ox-button-small" onClick={() => go((param && onSetParam ? asked.current() : at) - 1)} disabled={at === 0}>
              Previous
            </button>
            <button type="button" className="ox-button ox-button-small" onClick={() => go((param && onSetParam ? asked.current() : at) + 1)} disabled={at === steps.length - 1}>
              Next
            </button>
          </span>
        </div>
        <h3 data-testid="viz-walkthrough-title" style={{ margin: "0 0 6px", fontSize: "var(--text-md)" }}>
          {step.title}
        </h3>
        {said ? (
          <div data-testid="viz-walkthrough-state" role="note" style={{ fontSize: "var(--text-xs)", color: said.tone, marginBottom: 6 }}>
            {said.text}
          </div>
        ) : null}
        {step.body ? (
          <div data-testid="viz-walkthrough-body" style={{ marginBottom: 8 }}>
            <Markdown value={step.body} />
          </div>
        ) : null}
        {step.path && step.state !== "missing" ? (
          <div data-testid="viz-walkthrough-code" data-path={step.path} data-lines={lines ?? undefined}>
            <CodeViz
              key={`${step.path}:${lines}`}
              rows={[{ path: step.path, filesystem: null, revision: null, lines: step.from !== null && step.to !== null ? { start: step.from, end: step.to } : null, row: step.row }]}
              streamId={streamId}
              sync={false}
              onOpenPage={onOpenPage}
              isPage={isPage}
            />
          </div>
        ) : null}
      </div>
    </div>
  );
}
