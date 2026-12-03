import { expect, test } from "bun:test";

import { expandableSections, subtreeHas } from "./pageExpand.js";
import { decl, fakePage, fakeRun, loader, node, stackPage } from "./testing/fakeRun.js";

// One function decides which nodes get an Expand button: the titled
// sections of a page that has more than one, never a page whose body is one
// node, a tile, a heading that is not drawn or a page that fills.

const items = (id: string, o = {}) => node.viz(id, "items", { columns: [{ key: "id" }] }, o);
const withItems = (page: ReturnType<typeof fakePage>) => fakeRun(page, { loaders: { items: loader(["id"], [["a"]]) } });

test("the titled sections of a stack are expandable, with an embed's own nodes prefixed", () => {
  expect([...expandableSections(stackPage())]).toEqual(["intro", "items", "notes"]);
});

test("a page with one titled section has none expandable", () => {
  const run = withItems(fakePage(node.stack("s", [items("a", { title: "A" }), items("b")]), { loaders: [decl("items")] }));
  expect(expandableSections(run).size).toBe(0);
});

test("a page whose whole body is one node has none", () => {
  const run = withItems(fakePage(items("only", { title: "Only" }), { loaders: [decl("items")] }));
  expect(expandableSections(run).size).toBe(0);
});

test("a hidden heading and a tile are not expandable and do not count", () => {
  const stack = withItems(
    fakePage(node.stack("s", [items("a", { title: "A" }), items("b", { title: "B", hideTitle: true }), items("c", { title: "C" })]), { loaders: [decl("items")] }),
  );
  expect([...expandableSections(stack)]).toEqual(["a", "c"]);
  const grid = withItems(
    fakePage(node.stack("s", [node.grid("g", [items("t1", { title: "T1" }), items("t2", { title: "T2" })], { title: "Grid" }), items("c", { title: "C" })]), { loaders: [decl("items")] }),
  );
  expect([...expandableSections(grid)]).toEqual(["g", "c"]);
});

test("a page with a node that fills has none", () => {
  const run = withItems(
    fakePage(node.stack("s", [items("a", { title: "A" }), node.viz("file", "items", { fills: true, columns: [] }, { title: "File" })]), { loaders: [decl("items")] }),
  );
  expect(expandableSections(run).size).toBe(0);
});

test("a section nested in a section is expandable too", () => {
  const run = withItems(
    fakePage(node.stack("s", [node.stack("outer", [items("in1", { title: "In 1" }), items("in2", { title: "In 2" })], { title: "Outer" }), items("c", { title: "C" })]), { loaders: [decl("items")] }),
  );
  expect([...expandableSections(run)]).toEqual(["outer", "in1", "in2", "c"]);
});

test("subtreeHas finds a node through children and embeds", () => {
  const run = stackPage();
  expect(subtreeHas(run, run.tree, "", "items")).toBe(true);
  expect(subtreeHas(run, run.tree, "", "notes/notes")).toBe(true);
  expect(subtreeHas(run, run.tree, "", "nope")).toBe(false);
  expect(subtreeHas(run, run.tree.children[1]!, "", "intro")).toBe(false);
});

test("a full-width page has none: its sections already have the width", () => {
  const run = withItems(
    fakePage(node.stack("s", [items("a", { title: "A" }), items("b", { title: "B" })]), { loaders: [decl("items")], layout: "full" }),
  );
  expect(expandableSections(run).size).toBe(0);
});
