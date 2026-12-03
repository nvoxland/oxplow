import { describe, expect, test } from "bun:test";

import { colorScale } from "./colorScale.js";

describe("colorScale", () => {
  test("numbers are a sequential scale, low to high, a step per value when there are few, with a legend", () => {
    const s = colorScale([0, 100, 50, 20]);
    expect(s.kind).toBe("numeric");
    expect(s.of(0)).toBe("var(--chart-seq-1)");
    expect(s.of(100)).toBe("var(--chart-seq-5)");
    expect(s.of(50)).toBe("var(--chart-seq-4)");
    expect(s.legend.map((l) => l.label)).toEqual(["0", "20", "50", "100"]);
  });

  test("numeric strings count as numbers", () => {
    const s = colorScale(["0", "100"]);
    expect(s.kind).toBe("numeric");
    expect(s.of("100")).toBe("var(--chart-seq-5)");
  });

  test("steps are quantiles: skewed counts keep small and large values apart", () => {
    // Crate import counts: many small, a few huge.
    const values = [1, 1, 1, 2, 2, 3, 3, 4, 5, 6, 8, 9, 12, 15, 20, 30, 45, 69, 120, 250, 600, 1582];
    const s = colorScale(values);
    expect(s.of(1)).toBe("var(--chart-seq-1)");
    expect(s.of(1582)).toBe("var(--chart-seq-5)");
    expect(s.of(69)).not.toBe(s.of(1582));
    expect(s.of(5)).not.toBe(s.of(69));
    // Each step holds about the same number of values (22 values, 5 steps).
    const counts = new Map<string, number>();
    for (const v of values) counts.set(s.of(v), (counts.get(s.of(v)) ?? 0) + 1);
    for (const n of counts.values()) expect(n).toBeLessThanOrEqual(7);
    // The legend names each step's real range; the last is open.
    expect(s.legend[0]!.label).toMatch(/^1 – \d+$/);
    expect(s.legend[4]!.label).toMatch(/^\d+ and up$/);
  });

  test("steps cover every value once: a value is in the step whose legend range holds it", () => {
    const values = [1, 1, 1, 2, 2, 3, 3, 4, 5, 6, 8, 9, 12, 15, 20, 30, 45, 69, 120, 250, 600, 1582];
    const s = colorScale(values);
    const ranges = s.legend.map((l) => {
      const m = l.label.match(/^(\d+)(?: – (\d+)| and up)?$/)!;
      return { from: Number(m[1]), to: m[2] ? Number(m[2]) : l.label.endsWith("and up") ? Infinity : Number(m[1]), color: l.color };
    });
    for (const v of values) {
      const holders = ranges.filter((r) => v >= r.from && v <= r.to);
      expect(holders.length).toBe(1);
      expect(holders[0]!.color).toBe(s.of(v));
    }
  });

  test("duplicate edges collapse to fewer steps", () => {
    const s = colorScale([1, 1, 1, 1, 1, 1, 1, 1, 2, 9]);
    expect(s.legend.length).toBeLessThan(5);
    expect(new Set(s.legend.map((l) => l.label)).size).toBe(s.legend.length);
    expect(s.of(1)).not.toBe(s.of(9));
  });

  test("a tied step does not eat the others: what remains is split again", () => {
    const skew = colorScale([...Array(80).fill(1), ...Array.from({ length: 20 }, (_, i) => (i === 19 ? 1582 : 2 + i * 5))]);
    expect(skew.legend.length).toBe(5);
    expect(skew.legend[0]!.label).toBe("1");
    expect(skew.of(1)).not.toBe(skew.of(1582));
    const few = colorScale([1, 1, 1, 1, 1, 1, 1, 1, 2, 9]);
    expect(few.legend.map((l) => l.label)).toEqual(["1", "2", "9"]);
    expect(new Set([few.of(1), few.of(2), few.of(9)]).size).toBe(3);
  });

  test("decimal steps get enough digits to tell them apart", () => {
    const labels = colorScale([0.11, 0.12, 0.13, 0.14, 0.15]).legend.map((l) => l.label);
    expect(labels).toEqual(["0.11", "0.12", "0.13", "0.14", "0.15 and up"].map((l, i) => (i === 4 ? "0.15" : l)));
    expect(new Set(labels).size).toBe(labels.length);
    const ranged = colorScale([0.101, 0.102, 0.103, 0.104, 0.105, 0.106, 0.107, 0.108, 0.109, 0.11]).legend.map((l) => l.label);
    expect(new Set(ranged).size).toBe(ranged.length);
    for (const l of ranged) expect(l).not.toMatch(/^(0\.\d+) – \1$/);
  });

  test("whole numbers get whole steps, never the same label twice", () => {
    expect(colorScale([100, 101]).legend.map((l) => l.label)).toEqual(["100", "101"]);
  });

  test("a bright step draws its label dark", () => {
    const s = colorScale([0, 100]);
    expect(s.labelOf(0)).toBe("var(--chart-label)");
    expect(s.labelOf(100)).toBe("var(--chart-label-on-light)");
  });

  test("text is a series colour per value, in the order given", () => {
    const s = colorScale(["rust", "ts", "rust"]);
    expect(s.kind).toBe("series");
    expect([s.of("rust"), s.of("ts")]).toEqual(["var(--chart-1)", "var(--chart-2)"]);
    expect(s.legend.map((l) => l.label)).toEqual(["rust", "ts"]);
    expect(s.of(null)).toBe("var(--surface-card)");
  });

  test("no values at all is no scale", () => {
    const s = colorScale([null, ""]);
    expect(s.kind).toBe("none");
    expect(s.legend).toEqual([]);
  });
});
