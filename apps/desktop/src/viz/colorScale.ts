/**
 * The colour scale shared by the vizes that colour by a value
 * (`hierarchy.color`, `matrix.value`): numbers on a sequential scale of
 * of up to five quantile steps (each holds about the same number of
 * values, so skewed data keeps its differences), text as series colours. Pure data; `ScaleLegend.tsx` draws
 * its legend.
 */
import type { SqlCell } from "../tauri-bridge/generated/bindings.js";
import { formatCell } from "./vizModel.js";

const SEQ_STEPS = 5;
/** A legend number: whole numbers whole, others to one decimal (none from
 *  10 up) plus `extra` more digits, which the legend adds until its steps
 *  read differently. */
const fmt = (v: number, extra = 0) => (Number.isInteger(v) ? String(v) : v.toFixed((Math.abs(v) < 10 ? 1 : 0) + extra));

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

/** A scale over `values`. When any is a number the scale is sequential in
 *  quantile steps (edges from the sorted values, so whole numbers stay whole;
 *  a tied value fills one step and the rest is split again, so distinct
 *  values keep distinct steps up to five; the legend gives each step's real
 *  range, the top one open: `120 and up`); else any text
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
    const n = sorted.length;
    // Quantile steps: step i ends at the value that closes its share of what
    // is left. A step takes every value equal to its end, so a tied value
    // (80 ones) fills one step and the rest is split again among the steps
    // still to come: distinct values get distinct steps, up to five.
    const uppers: number[] = [];
    let from = 0;
    let left = Math.min(SEQ_STEPS, new Set(sorted).size);
    while (left > 1) {
      const distinct = new Set(sorted.slice(from)).size;
      left = Math.min(left, distinct);
      if (left <= 1) break;
      const upper = sorted[from + Math.ceil((n - from) / left) - 1]!;
      if (upper >= sorted[n - 1]!) break;
      uppers.push(upper);
      while (from < n && sorted[from]! <= upper) from++;
      left--;
    }
    const steps = uppers.length + 1;
    const bin = (v: number) => {
      const at = uppers.findIndex((u) => v <= u);
      return at < 0 ? steps - 1 : at;
    };
    // Few steps spread over the scale, low to high.
    const tone = (b: number) => `var(--chart-seq-${steps === 1 ? SEQ_STEPS : Math.round((b / (steps - 1)) * (SEQ_STEPS - 1)) + 1})`;
    // Each step's real range: its smallest and largest value; the top one is open.
    const range = (i: number) => {
      const inStep = sorted.filter((v) => bin(v) === i);
      return [inStep[0]!, inStep[inStep.length - 1]!] as const;
    };
    const label = (i: number, extra: number) => {
      const [lo, hi] = range(i);
      if (lo === hi) return fmt(lo, extra);
      return i === steps - 1 ? `${fmt(lo, extra)} and up` : `${fmt(lo, extra)} – ${fmt(hi, extra)}`;
    };
    // Digits enough that no two steps read the same and no range is "0.1 – 0.1".
    const labels = (extra: number) => Array.from({ length: steps }, (_, i) => label(i, extra));
    let extra = 0;
    while (extra < 6 && (new Set(labels(extra)).size < steps || labels(extra).some((l, i) => range(i)[0] !== range(i)[1] && /^(.+) – \1$/.test(l)))) extra++;
    const legendLabels = labels(extra);
    return withLabels(
      "numeric",
      (v) => {
        const x = num(v);
        return x === null ? tone(0) : tone(bin(x));
      },
      Array.from({ length: steps }, (_, i) => ({ label: legendLabels[i]!, color: tone(i) })),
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
