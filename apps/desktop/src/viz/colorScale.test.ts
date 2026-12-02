import { describe, expect, test } from "bun:test";

import { colorScale } from "./colorScale.js";

describe("colorScale", () => {
  test("numbers are a sequential scale of five steps, low to high, with a legend", () => {
    const s = colorScale([0, 100, 50, 20]);
    expect(s.kind).toBe("numeric");
    expect(s.of(0)).toBe("var(--chart-seq-1)");
    expect(s.of(100)).toBe("var(--chart-seq-5)");
    expect(s.of(50)).toBe("var(--chart-seq-3)");
    expect(s.legend.map((l) => l.color)).toEqual([1, 2, 3, 4, 5].map((i) => `var(--chart-seq-${i})`));
    expect(s.legend[0]!.label).toBe("0 – 20");
  });

  test("numeric strings count as numbers", () => {
    const s = colorScale(["0", "100"]);
    expect(s.kind).toBe("numeric");
    expect(s.of("100")).toBe("var(--chart-seq-5)");
  });

  test("with many values the top is the 95th percentile", () => {
    const values = Array.from({ length: 40 }, (_, i) => (i === 39 ? 100_000 : i));
    const s = colorScale(values);
    expect(s.of(39)).toBe("var(--chart-seq-5)");
    expect(s.of(100_000)).toBe("var(--chart-seq-5)");
    expect(s.of(20)).toBe("var(--chart-seq-3)");
    expect(s.legend[4]!.label).toMatch(/and up$/);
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
