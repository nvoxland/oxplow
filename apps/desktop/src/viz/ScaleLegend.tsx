/** The legend of a `ColorScale`: a swatch and a label per step or series. */
import type { LegendEntry } from "./colorScale.js";

export function ScaleLegend({ legend, name }: { legend: LegendEntry[]; name?: string | null }) {
  if (legend.length === 0) return null;
  return (
    <div
      data-testid="viz-legend"
      style={{ display: "flex", gap: 12, flexWrap: "wrap", fontSize: "var(--text-xs)", color: "var(--text-secondary)", marginTop: 4 }}
    >
      {name ? <span>{name}:</span> : null}
      {legend.map((l) => (
        <span key={l.label}>
          <span style={{ display: "inline-block", width: 10, height: 10, background: l.color, marginRight: 4 }} />
          {l.label}
        </span>
      ))}
    </div>
  );
}
