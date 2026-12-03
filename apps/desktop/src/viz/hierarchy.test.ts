import { describe, expect, test } from "bun:test";

import type { VizConfig } from "../tauri-bridge/generated/bindings.js";
import { hierarchyColors, hierarchyTree } from "./hierarchy.js";

const config = (h: Partial<NonNullable<VizConfig["hierarchy"]>>) =>
  ({ hierarchy: { path: null, id: null, parent: null, label: null, size: "n", color: null, ...h } }) as VizConfig;
const result = (columns: string[], rows: (string | number | null)[][]) => ({ columns, rows, truncated: false });

describe("hierarchyTree", () => {
  test("over paths, every folder is a node sized by its files, largest first", () => {
    const tree = hierarchyTree(config({ path: "p" }), result(["p", "n"], [["docs/x.md", 5], ["src/a.rs", 30], ["src/b.rs", 10]]));
    const label = (i: number) => tree.nodes[i]!.label;
    expect(tree.roots.map(label)).toEqual(["src", "docs"]);
    const src = tree.nodes[tree.roots[0]!]!;
    expect(src.size).toBe(40);
    expect(src.children.map(label)).toEqual(["a.rs", "b.rs"]);
    expect(src.row).toBeNull();
    expect(tree.nodes[src.children[0]!]!.row).toEqual(["src/a.rs", 30]);
    expect(tree.total).toBe(45);
  });

  test("over ids, a parent is the larger of its own size and its children's sum", () => {
    const tree = hierarchyTree(
      config({ id: "id", parent: "up", label: "l", size: "ms" }),
      result(["id", "up", "l", "ms"], [["t", null, "turn", 100], ["a", "t", "Read", 30], ["u", null, "turn 2", null], ["c", "u", "Bash", 50]]),
    );
    expect(tree.roots.map((i) => [tree.nodes[i]!.label, tree.nodes[i]!.size])).toEqual([["turn", 100], ["turn 2", 50]]);
  });

  test("a parent missing from the result, or a cycle, leaves a root", () => {
    const tree = hierarchyTree(
      config({ id: "id", parent: "up" }),
      result(["id", "up", "n"], [["a", "gone", 1], ["b", "c", 1], ["c", "b", 1]]),
    );
    expect(tree.roots.length).toBe(2);
    expect(tree.nodes.length).toBe(3);
  });
});

describe("hierarchyColors", () => {
  test("a numeric colour is a sequential scale in quantile steps, a folder its leaves' weighted mean", () => {
    const tree = hierarchyTree(config({ path: "p", color: "c" }), result(["p", "n", "c"], [["a/x", 1, 0], ["a/y", 3, 100], ["b/z", 4, 50]]));
    const colors = hierarchyColors(tree);
    const at = (label: string) => colors.of(tree.nodes.findIndex((n) => n.label === label));
    expect(at("x")).toBe("var(--chart-seq-1)");
    expect(at("y")).toBe("var(--chart-seq-5)");
    expect(at("z")).toBe("var(--chart-seq-3)");
    // a: (1×0 + 3×100) / 4 = 75, in the top step (above 50)
    expect(at("a")).toBe("var(--chart-seq-5)");
    expect(colors.legend.map((l) => l.color)).toEqual([1, 3, 5].map((i) => `var(--chart-seq-${i})`));
    expect(colors.legend.map((l) => l.label)).toEqual(["0", "50", "100"]);
  });

  test("the top step holds the largest values (an outlier shares it): the rest keep their differences", () => {
    const rows = Array.from({ length: 40 }, (_, i) => [`f${i}`, 1, i === 39 ? 100_000 : i]);
    const tree = hierarchyTree(config({ path: "p", color: "c" }), result(["p", "n", "c"], rows));
    const colors = hierarchyColors(tree);
    const at = (label: string) => colors.of(tree.nodes.findIndex((n) => n.label === label));
    expect(at("f39")).toBe("var(--chart-seq-5)");
    expect(at("f38")).toBe("var(--chart-seq-5)");
    expect(at("f20")).toBe("var(--chart-seq-3)");
    expect(at("f2")).toBe("var(--chart-seq-1)");
    expect(colors.legend[4]!.label).toMatch(/and up$/);
  });

  test("a text colour is a series colour per value", () => {
    const tree = hierarchyTree(config({ path: "p", color: "c" }), result(["p", "n", "c"], [["x", 1, "rust"], ["y", 1, "ts"], ["z", 1, "rust"]]));
    const colors = hierarchyColors(tree);
    expect(tree.nodes.map((_, i) => colors.of(i))).toEqual(["var(--chart-1)", "var(--chart-2)", "var(--chart-1)"]);
  });

  test("with no colour column, each top-level node and all under it share a series colour", () => {
    const tree = hierarchyTree(config({ path: "p" }), result(["p", "n"], [["a/x", 1], ["b/y", 2]]));
    const colors = hierarchyColors(tree);
    const at = (label: string) => colors.of(tree.nodes.findIndex((n) => n.label === label));
    expect(at("x")).toBe(at("a"));
    expect(at("y")).toBe(at("b"));
    expect(at("a")).not.toBe(at("b"));
  });
});

describe("hierarchy keys and colours", () => {
  test("each node has a key that outlives a reorder: its path, else its id", () => {
    const tree = hierarchyTree(config({ path: "p" }), result(["p", "n"], [["src/a.rs", 1]]));
    expect(tree.nodes.map((n) => n.key)).toEqual(["src", "src/a.rs"]);
    const ids = hierarchyTree(config({ id: "id" }), result(["id", "n"], [["x", 1]]));
    expect(ids.nodes[0]!.key).toBe("x");
  });

  test("text colours are given from the leaves up front, with a legend, the same at every level", () => {
    const tree = hierarchyTree(config({ path: "p", color: "c" }), result(["p", "n", "c"], [["src/a.rs", 1, "rust"], ["b.ts", 5, "ts"]]));
    const colors = hierarchyColors(tree);
    expect(colors.legend.map((l) => l.label).sort()).toEqual(["rust", "ts"]);
    const a = tree.nodes.findIndex((n) => n.label === "a.rs");
    expect(colors.of(a)).toBe(colors.legend.find((l) => l.label === "rust")!.color);
  });

  test("whole numbers get whole steps, never the same label twice", () => {
    const tree = hierarchyTree(config({ path: "p", color: "c" }), result(["p", "n", "c"], [["a", 1, 100], ["b", 1, 101]]));
    const labels = hierarchyColors(tree).legend.map((l) => l.label);
    expect(new Set(labels).size).toBe(labels.length);
    expect(labels).toEqual(["100", "101"]);
  });

  test("a bright step draws its label dark", () => {
    const tree = hierarchyTree(config({ path: "p", color: "c" }), result(["p", "n", "c"], [["a", 1, 0], ["b", 1, 100]]));
    const colors = hierarchyColors(tree);
    const at = (label: string) => tree.nodes.findIndex((n) => n.label === label);
    expect(colors.labelOf(at("a"))).toBe("var(--chart-label)");
    expect(colors.labelOf(at("b"))).toBe("var(--chart-label-on-light)");
  });

  test("a flat tree with no colour column is one colour", () => {
    const tree = hierarchyTree(config({ id: "id" }), result(["id", "n"], [["x", 1], ["y", 2]]));
    const colors = hierarchyColors(tree);
    expect(colors.of(0)).toBe(colors.of(1));
  });
});
