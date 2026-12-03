import { expect, test } from "bun:test";
import { render } from "@testing-library/react";
import { DailyBarChart } from "./DailyBarChart.js";

const cats = ["project-settings", "oxplow-foundation", "oxplow-python", "oxplow-macos", "oxplow-ruby", "oxplow-rust", "oxplow-typescript"];

test("category bars each carry their own label, clipped with a full-text title", () => {
  const { container } = render(<DailyBarChart rows={cats.map((label, i) => ({ label, value: i + 1 }))} />);
  const labels = [...container.querySelectorAll('[data-testid="viz-bar-label"]')] as HTMLElement[];
  expect(labels.map((l) => l.textContent)).toEqual(cats);
  expect(labels.map((l) => l.getAttribute("title"))).toEqual(cats);
  expect(labels[0]!.style.textOverflow).toBe("ellipsis");
});

test("many category bars thin their labels to every k-th; every bar keeps its tooltip", () => {
  const rows = Array.from({ length: 40 }, (_, i) => ({ label: `cat-${i}`, value: i + 1 }));
  const { container } = render(<DailyBarChart rows={rows} />);
  const shown = [...container.querySelectorAll('[data-testid="viz-bar-label"]')].filter((l) => l.textContent);
  expect(shown.length).toBeLessThanOrEqual(14);
  expect(shown.length).toBeGreaterThan(5);
  expect(container.querySelector('[title="cat-1: 2"]')).not.toBeNull();
});

test("date bars keep the first and last label only", () => {
  const rows = ["2026-11-01", "2026-11-02", "2026-11-03"].map((label, i) => ({ label, value: i }));
  const { container } = render(<DailyBarChart rows={rows} />);
  expect(container.querySelectorAll('[data-testid="viz-bar-label"]').length).toBe(0);
  expect(container.textContent).toContain("2026-11-01");
  expect(container.textContent).toContain("2026-11-03");
});

test("a thinned label spans the bars it stands for", () => {
  const rows = Array.from({ length: 40 }, (_, i) => ({ label: `cat-${i}`, value: i + 1 }));
  const { container } = render(<DailyBarChart rows={rows} />);
  const shown = [...container.querySelectorAll('[data-testid="viz-bar-label"]')] as HTMLElement[];
  // 40 bars, a label every 4th: each takes four columns (the last what is left).
  expect(shown[0]!.style.gridColumn).toBe("1 / span 4");
  expect(shown[1]!.style.gridColumn).toBe("5 / span 4");
  const last = shown[shown.length - 1]!;
  expect(last.style.gridColumn).toBe("37 / span 4");
});

test("labels that share a prefix show what tells them apart; the title keeps the whole name", () => {
  const names = ["oxplow-foundation", "oxplow-python", "oxplow-macos"];
  const { container } = render(<DailyBarChart rows={names.map((label, i) => ({ label, value: i + 1 }))} />);
  const labels = [...container.querySelectorAll('[data-testid="viz-bar-label"]')] as HTMLElement[];
  expect(labels.map((l) => l.textContent)).toEqual(["foundation", "python", "macos"]);
  expect(labels.map((l) => l.getAttribute("title"))).toEqual(names);
});

test("a date axis is decided from the raw values, not the formatted label", () => {
  const rows = ["Nov 1, 9:00 AM", "Nov 2, 9:00 AM", "Nov 3, 9:00 AM"].map((label, i) => ({ label, value: i, time: true }));
  const { container } = render(<DailyBarChart rows={rows} />);
  expect(container.querySelectorAll('[data-testid="viz-bar-label"]').length).toBe(0);
  expect(container.textContent).toContain("Nov 1, 9:00 AM");
  expect(container.textContent).toContain("Nov 3, 9:00 AM");
});
