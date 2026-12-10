/**
 * Generic daily bar chart for analytics pages. Each row is one bucket
 * (`label` is the x-axis key, e.g. a `YYYY-MM-DD` day; `value` the bar
 * height). Extracted from the old Go To `DailyChart` so both Page
 * Analytics (visits/day) and Token Analytics (tokens/day) share it.
 * With `marks`, each bar is a control that picks its row.
 */
import { type ChartMarks, allMarks, isControl, markCursor, markProps, marksListProps, tabStop } from "../charts/chartMarks.js";

/** Category labels shown at most; past that every k-th shows (the bar's
 *  tooltip names the rest). Clipped labels beat rotated ones: they stay
 *  horizontal, and the full text is in the title. */
const MAX_LABELS = 12;
const DATE_LABEL = /^\d{4}-\d{2}(-\d{2})?([T ]|$)/;
/** A time axis (days): the first and last label say the range. A row says
 *  so itself (`time`, read from the raw value: a formatted timestamp no
 *  longer looks like a date); without it, an ISO date label is one. */
const isTimeAxis = (rows: DailyBarRow[]) => rows.every((r) => r.time ?? DATE_LABEL.test(r.label));

/** What the bars' labels share, up to the last separator: it is the same
 *  on every bar, so it only fills the room the part that tells them apart
 *  needs (`oxplow-foundation`, `oxplow-python`). Empty when nothing is shared. */
function sharedPrefix(labels: string[]): string {
  if (labels.length < 2) return "";
  let at = 0;
  while (at < labels[0]!.length && labels.every((l) => l[at] === labels[0]![at])) at++;
  const cut = labels[0]!.slice(0, at).search(/[-_/. ][^-_/. ]*$/);
  const prefix = cut < 0 ? "" : labels[0]!.slice(0, cut + 1);
  return labels.every((l) => l.length > prefix.length) ? prefix : "";
}

export interface DailyBarRow {
  label: string;
  value: number;
  /** The x values are times (a date axis). */
  time?: boolean;
}

export function DailyBarChart({
  rows,
  emptyHint = "No data in range.",
  formatValue = (v) => String(v),
  summary,
  marks,
}: {
  rows: DailyBarRow[];
  /** Each bar picks its row (index into `rows`). */
  marks?: ChartMarks;
  emptyHint?: string;
  /** Formats the total / peak figures + per-bar tooltip value. */
  formatValue?(value: number): string;
  /** Optional caption override; defaults to "<total> total · peak <peak>". */
  summary?: string;
}) {
  if (rows.length === 0) {
    return (
      <div style={{ color: "var(--text-muted)", fontSize: "var(--text-sm)", fontStyle: "italic" }}>
        {emptyHint}
      </div>
    );
  }
  const max = Math.max(1, ...rows.map((r) => r.value));
  const drawn = allMarks(rows.length);
  const stop = marks ? tabStop(marks, drawn) : -1;
  const step = Math.max(1, Math.ceil(rows.length / MAX_LABELS));
  const prefix = sharedPrefix(rows.map((r) => r.label));
  const total = rows.reduce((sum, r) => sum + r.value, 0);
  return (
    <div
      style={{
        background: "var(--surface-card)",
        border: "1px solid var(--border-subtle)",
        borderRadius: 6,
        padding: "12px 14px",
      }}
    >
      <div style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)", marginBottom: 8 }}>
        {summary ?? `${formatValue(total)} total · peak ${formatValue(max)}`}
      </div>
      <div style={{ display: "flex", alignItems: "flex-end", gap: 2, height: 80 }} {...(marks ? marksListProps(marks, drawn, "Bars") : {})}>
        {rows.map((r, i) => {
          const selected = marks?.selected(i) ?? false;
          return (
            <div
              key={`${r.label}-${i}`}
              data-testid="viz-bar-mark"
              title={`${r.label}: ${formatValue(r.value)}`}
              className={marks && isControl(marks, i) ? ["ox-clickable", selected ? "ox-selected" : ""].filter(Boolean).join(" ") : undefined}
              {...(marks ? markProps(marks, i, stop) : {})}
              style={{
                cursor: marks ? markCursor(marks, i) : undefined,
                flex: 1,
                minWidth: 4,
                height: `${Math.max(2, (r.value / max) * 100)}%`,
                background: "var(--accent-fg, #58a6ff)",
                borderRadius: "2px 2px 0 0",
                opacity: selected ? 1 : 0.85,
                outline: selected ? "2px solid var(--text-primary)" : undefined,
                outlineOffset: selected ? 1 : undefined,
              }}
            />
          );
        })}
      </div>
      {isTimeAxis(rows) ? (
        <div style={{ display: "flex", justifyContent: "space-between", marginTop: 4, fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
          <span>{rows[0]?.label}</span>
          <span>{rows[rows.length - 1]?.label}</span>
        </div>
      ) : (
        // Each shown label spans the `step` bars it stands for.
        <div style={{ display: "grid", gridTemplateColumns: `repeat(${rows.length}, minmax(4px, 1fr))`, gap: 2, marginTop: 4, fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
          {rows.map((r, i) =>
            i % step === 0 ? (
              <span
                key={`${r.label}-${i}`}
                data-testid="viz-bar-label"
                title={r.label}
                style={{ gridColumn: `${i + 1} / span ${Math.min(step, rows.length - i)}`, minWidth: 0, textAlign: "center", overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}
              >
                {r.label.slice(prefix.length)}
              </span>
            ) : null,
          )}
        </div>
      )}
    </div>
  );
}
