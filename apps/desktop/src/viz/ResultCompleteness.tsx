/// A small line above a viz result when it shows only the first rows, a
/// loader left some input out, or a collector feeding it hasn't kept up
/// (`completeness`). Not a modal: the
/// rows are still useful, so this only says what they aren't.
import type { SqlQueryResult } from "../tauri-bridge/generated/bindings.js";
import { completeness } from "./completeness.js";

export function ResultCompleteness({ result }: { result: SqlQueryResult }) {
  const { rows, coverage, notes } = completeness(result);
  if (rows === null && coverage.length === 0 && notes.length === 0) return null;
  return (
    <div data-testid="viz-completeness" style={{ fontSize: "var(--text-xs)", margin: "0 0 6px" }}>
      {rows ? (
        <div data-testid="viz-truncated" style={{ color: "var(--text-muted)" }}>
          {rows}
        </div>
      ) : null}
      {notes.map((line) => (
        <div key={line} data-testid="viz-note" style={{ color: "var(--text-muted)" }}>
          {line}
        </div>
      ))}
      {coverage.map((line) => (
        <div key={line} data-testid="viz-coverage" style={{ color: "var(--status-waiting)" }}>
          {line}
        </div>
      ))}
    </div>
  );
}
