/**
 * `pager` viz: the links to the pages of a long result — Back, the page
 * numbers (the page shown marked, a gap where numbers are left out) and
 * Next. Each sets the page's `type: page` param, which the page's loaders
 * read as `:<param>_limit` / `:<param>_offset`; a change is an entry of
 * its own, so Back in the tab returns to the page before. Nothing shows
 * for one page.
 */
import type { SqlCell } from "../tauri-bridge/generated/bindings.js";
import { usePendingStep } from "./usePendingStep.js";
import { pagerItems, type pagerState } from "./vizModel.js";

export function PagerViz({
  state,
  onSetParam,
}: {
  state: NonNullable<ReturnType<typeof pagerState>>;
  onSetParam?(name: string, value: SqlCell): void;
}) {
  const { param, at, pages } = state;
  const asked = usePendingStep(at);
  if (pages <= 1) return null;
  const go = (n: number) => {
    if (n !== at && n >= 1 && n <= pages) {
      asked.ask(n);
      onSetParam?.(param, String(n));
    }
  };
  // Next and Back go on from the page last asked for, as the page may not
  // have answered yet.
  const step = (by: number) => {
    const n = asked.current() + by;
    if (n >= 1 && n <= pages) {
      asked.ask(n);
      onSetParam?.(param, String(n));
    }
  };
  // Past the last page (the result shrank), Back goes to the last.
  const back = Math.min(asked.current() - 1, pages);
  return (
    <nav data-testid="viz-pager" aria-label="Pages" className="ox-pager" style={navStyle}>
      <button type="button" data-testid="viz-pager-back" disabled={back < 1} onClick={() => (asked.current() > pages ? go(back) : step(-1))} style={stepStyle}>
        ‹ Back
      </button>
      {pagerItems(at, pages).map((item, i) =>
        item === "gap" ? (
          <span key={`gap-${i}`} data-testid="viz-pager-gap" aria-hidden style={gapStyle}>
            …
          </span>
        ) : (
          <button
            type="button"
            key={item}
            data-testid={`viz-pager-page-${item}`}
            aria-current={item === at ? "page" : undefined}
            onClick={() => go(item)}
            style={item === at ? currentStyle : numberStyle}
          >
            {item}
          </button>
        ),
      )}
      <button type="button" data-testid="viz-pager-next" disabled={asked.current() >= pages} onClick={() => step(1)} style={stepStyle}>
        Next ›
      </button>
    </nav>
  );
}

const navStyle = { display: "flex", flexWrap: "wrap", alignItems: "center", justifyContent: "center", gap: 4, padding: "12px 0" } as const;
const baseButton = {
  border: "none",
  background: "transparent",
  color: "var(--accent)",
  font: "inherit",
  padding: "2px 8px",
  borderRadius: 4,
  cursor: "pointer",
} as const;
const stepStyle = baseButton;
const numberStyle = { ...baseButton, minWidth: 28 } as const;
const currentStyle = { ...numberStyle, color: "var(--text-primary)", background: "var(--accent-soft-bg)", fontWeight: 600, cursor: "default" } as const;
const gapStyle = { color: "var(--text-muted)", padding: "0 4px" } as const;
