import { describe, expect, test } from "bun:test";

import type { VizConfig } from "../tauri-bridge/generated/bindings.js";
import { graphLayout } from "./graph.js";

const config = (g: Partial<NonNullable<VizConfig["graph"]>>) =>
  ({ graph: { source: "s", target: "t", label: null, weight: null, certainty: null, source_group: null, target_group: null, select: null, ...g } }) as VizConfig;
const result = (columns: string[], rows: (string | number | null)[][]) => ({ columns, rows, truncated: false });

describe("graphLayout", () => {
  test("each distinct end is a node, each row an edge, laid out in layers", () => {
    const g = graphLayout(config({}), result(["s", "t"], [["app", "db"], ["app", "domain"], ["db", "domain"]]));
    expect(g.nodes.map((n) => n.id).sort()).toEqual(["app", "db", "domain"]);
    expect(g.edges.length).toBe(3);
    const y = (id: string) => g.nodes.find((n) => n.id === id)!.y;
    // What depends on others sits above them.
    expect(y("app")).toBeLessThan(y("db"));
    expect(y("db")).toBeLessThan(y("domain"));
    expect(g.width).toBeGreaterThan(0);
    expect(g.height).toBeGreaterThan(0);
  });

  test("an edge that isn't exact is approximate; a repeated edge adds up its weight", () => {
    const g = graphLayout(
      config({ certainty: "c", weight: "w" }),
      result(["s", "t", "c", "w"], [["a", "b", "exact", 2], ["a", "b", "exact", 3], ["a", "c", "name", 1]]),
    );
    expect(g.edges.map((e) => [e.source, e.target, e.weight, e.approximate])).toEqual([
      ["a", "b", 5, false],
      ["a", "c", 1, true],
    ]);
  });

  test("past its cap it keeps the most connected nodes and says how many it left out", () => {
    const rows = [["hub", "a"], ["hub", "b"], ["hub", "c"], ["x", "y"]];
    const g = graphLayout(config({}), result(["s", "t"], rows), 4);
    expect(g.nodes.map((n) => n.id).sort()).toEqual(["a", "b", "c", "hub"]);
    expect(g.left).toBe(2);
    expect(g.edges.length).toBe(3);
  });

  test("a group draws its nodes in a cluster", () => {
    const g = graphLayout(
      config({ source_group: "sg", target_group: "tg" }),
      result(["s", "t", "sg", "tg"], [["a", "b", "core", "core"], ["c", "a", "ui", "core"]]),
    );
    expect(g.groups.map((c) => c.id).sort()).toEqual(["core", "ui"]);
    expect(g.nodes.find((n) => n.id === "a")!.group).toBe("core");
  });
});
