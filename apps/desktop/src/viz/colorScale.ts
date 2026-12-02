/**
 * The colour scale shared by the vizes that colour by a value
 * (`hierarchy.color`, `matrix.value`): numbers on a sequential scale of
 * five steps, text as series colours. Pure data; `ScaleLegend.tsx` draws
 * its legend.
 */
import type { SqlCell } from "../tauri-bridge/generated/bindings.js";
import { formatCell } from "./vizModel.js";

const SEQ_STEPS = 5;
const fmt = (v: number) => (Number.isInteger(v) ? String(v) : v.toFixed(Math.abs(v) < 10 ? 1 : 0));

export const text = (v: SqlCell | undefined): string | null => (v === null || v === undefined || v === "" ? null : String(v));
const DECIMAL = /^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?$/;
/** A number: a finite JSON number, or text that is a finite decimal number
 *  once trimmed (`" 2.5 "`, `"1e3"`; not `nan`, `inf` or `0x10`). The
 *  agent's text form (`viz_text.rs` `number`) reads numbers the same way. */
export const num = (v: SqlCell | undefined): number | null => {
  if (typeof v === "number") return Number.isFinite(v) ? v : null;
  if (typeof v === "string" && DECIMAL.test(v.trim()) && Number.isFinite(Number(v))) return Number(v);
  return null;
};

export interface LegendEntry {
  label: string;
  color: string;
}

/** How values are coloured: a fill for each value, the text drawn on it,
 *  and the legend that reads the fills. `kind` is what the values were:
 *  numbers, text (series colours), or neither. */
export interface ColorScale {
  kind: "numeric" | "series" | "none";
  of(value: SqlCell | undefined): string;
  labelOf(value: SqlCell | undefined): string;
  legend: LegendEntry[];
}

/** The steps of `--chart-seq-*` bright enough that a label on them is dark. */
const LIGHT_STEPS = new Set(["var(--chart-seq-4)", "var(--chart-seq-5)"]);

/** A scale over `values`. When any is a number the scale is sequential
 *  (whole numbers in whole steps; with enough values the top is the 95th
 *  percentile, so one outlier doesn't wash the rest out); else any text
 *  takes a series colour each, in the order given, so a value keeps its
 *  colour wherever it is drawn. */
export function colorScale(values: readonly SqlCell[]): ColorScale {
  const withLabels = (kind: ColorScale["kind"], of: ColorScale["of"], legend: LegendEntry[]): ColorScale => ({
    kind,
    of,
    labelOf: (v) => (LIGHT_STEPS.has(of(v)) ? "var(--chart-label-on-light)" : "var(--chart-label)"),
    legend,
  });
  const numbers = values.map(num).filter((v): v is number => v !== null);
  if (numbers.length > 0) {
    const sorted = [...numbers].sort((x, y) => x - y);
    const lo = sorted[0]!;
    const p95 = sorted[Math.floor(0.95 * (sorted.length - 1))]!;
    const clamped = sorted.length >= 20 && p95 < sorted[sorted.length - 1]!;
    const hi = clamped ? p95 : sorted[sorted.length - 1]!;
    const whole = sorted.every(Number.isInteger);
    // Whole numbers step by whole numbers: 100 and 101 are two steps of one.
    const step = whole ? Math.max(1, Math.ceil((hi - lo + 1) / SEQ_STEPS)) : (hi - lo) / SEQ_STEPS || 1;
    const steps = whole ? Math.min(SEQ_STEPS, Math.ceil((hi - lo + 1) / step)) : SEQ_STEPS;
    const bin = (v: number) => Math.min(steps - 1, Math.max(0, Math.floor((v - lo) / step)));
    // Few steps spread over the scale, low to high.
    const tone = (b: number) => `var(--chart-seq-${steps === 1 ? SEQ_STEPS : Math.round((b / (steps - 1)) * (SEQ_STEPS - 1)) + 1})`;
    const label = (i: number) => {
      const from = lo + i * step;
      if (clamped && i === steps - 1) return `${fmt(from)} and up`;
      if (!whole) return `${fmt(from)} – ${fmt(from + step)}`;
      const to = Math.min(from + step - 1, hi);
      return to === from ? fmt(from) : `${fmt(from)} – ${fmt(to)}`;
    };
    return withLabels(
      "numeric",
      (v) => {
        const n = num(v);
        return n === null ? tone(0) : tone(bin(n));
      },
      Array.from({ length: steps }, (_, i) => ({ label: label(i), color: tone(i) })),
    );
  }
  const series = new Map<string, string>();
  const seriesOf = (key: string) => {
    if (!series.has(key)) series.set(key, `var(--chart-${(series.size % 8) + 1})`);
    return series.get(key)!;
  };
  for (const v of values) if (text(v) !== null) seriesOf(formatCell(v ?? null));
  if (series.size > 0) {
    return withLabels(
      "series",
      (v) => (text(v) === null ? "var(--surface-card)" : seriesOf(formatCell(v ?? null))),
      [...series.entries()].map(([label, color]) => ({ label, color })),
    );
  }
  return withLabels("none", () => "var(--surface-card)", []);
}
