import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import type { Extension, VizConfig, VizRun, SqlCell } from "../tauri-bridge/generated/bindings.js";
import { rowMention, rowRef, rowContext, markParts, treeNodes, lazyTreeNodes, lazyTreeProblem, drawnTreeRows, wantedBranches, timelineEntries, stepItems, sectionRows, sectionParts, itemList, hunkRows, codeRows, diffRow, editorRow, parseLines, mergeDirectory, barRows, lineSeries, sparklineValues, numericRowId, cellLinkRef, rowOpenInRef, changedParams, foldedAway, displayColumns, formatCell, snippetParts, pagerState, pagerItems, parseParamInput, limitRows, slugify, isTimestamp, rowGroups, rowEmphasized, rowDepth, columnWrap, nestRows, actionOptionsOf } from "./vizModel.js";
import { formatMetricValue, formatShortDateTime } from "../components/format.js";
import { diffSpecOf, duplicateBlockOf, isPage, lineOf, pagePayload } from "../tabs/pageRefs.js";
import type { TabRef } from "../tabs/tabState.js";

const viz = (over: Partial<VizConfig> = {}): VizConfig => ({
  id: "review/waiting",
  extension: "review",
  slug: "waiting",
  title: "Waiting on me",
  description: "Blocked tasks",
  query: "SELECT ref, title FROM v_oxplow_task",
  viz: "table",
  params: [],
  columns: [],
  empty: null,
  chart: null,
  tree: null,
  tile: null,
  timeline: null,
  spans: null,
  hierarchy: null,
  walkthrough: null,
  graph: null,
  matrix: null,
  steps: null,
  hunks: null,
  form: null,
  parts: [],
  launcherCategory: null,
  kind: "page",
  path: ".oxplow/extensions/review/pages/waiting.yaml",
  ...over,
});

describe("displayColumns", () => {
  test("without declared columns shows every result column, its key in words", () => {
    expect(displayColumns(viz(), ["uri", "title"])).toEqual([
      { key: "uri", label: "Uri", index: 0, link: null, unitIndex: null, iconIndex: null, toneIndex: null, width: null, format: null, highlight: null, whenIndex: null },
      { key: "title", label: "Title", index: 1, link: null, unitIndex: null, iconIndex: null, toneIndex: null, width: null, format: null, highlight: null, whenIndex: null },
    ]);
  });

  test("declared columns set order, labels, links and units, and skip keys the result lacks", () => {
    const l = viz({
      columns: [
        { key: "title", label: "Task", link: { kind: "page", from: "id", line: null, base: null, head: null }, unit: null },
        { key: "missing", label: null, link: null, unit: null },
        { key: "id", label: null, link: null, unit: "u" },
      ],
    });
    expect(displayColumns(l, ["id", "title", "u"])).toEqual([
      { key: "title", label: "Task", index: 1, link: { kind: "page", from: "id", line: null, base: null, head: null }, unitIndex: null, iconIndex: null, toneIndex: null, width: null, format: null, highlight: null, whenIndex: null },
      { key: "id", label: "Id", index: 0, link: null, unitIndex: 2, iconIndex: null, toneIndex: null, width: null, format: null, highlight: null, whenIndex: null },
    ]);
  });

  // A column's icon and tone come from other columns of the row;
  // the row-styling columns (group, emphasis, depth) are never cells.
  test("columns carry their icon and tone columns; styling columns aren't cells", () => {
    const styled = viz({
      group: { by: "bucket", link: null },
      emphasis: "on",
      depth: "d",
      columns: [{ key: "title", label: null, link: null, unit: null, icon: "glyph", tone: "hue" }, { key: "bucket", label: null, link: null, unit: null }],
    });
    expect(displayColumns(styled, ["title", "bucket", "glyph", "hue"])).toEqual([
      { key: "title", label: "Title", index: 0, link: null, unitIndex: null, iconIndex: 2, toneIndex: 3, width: null, format: null, highlight: null, whenIndex: null },
    ]);
    const auto = viz({ group: { by: "bucket", link: null }, emphasis: "on", depth: "d" });
    expect(displayColumns(auto, ["title", "bucket", "on", "d"]).map((c) => c.key)).toEqual(["title"]);
  });
});

describe("row groups and styling", () => {
  const cols = ["bucket", "title", "uri", "on", "d"];
  const rows = [
    ["Ready", "a", "oxplow:oxplow/page?page=tasks", 0, 0],
    ["Done", "b", null, 1, 1],
    ["Ready", "c", "oxplow:oxplow/page?page=other", 0, "2"],
  ];
  const res = { columns: cols, rows, truncated: false } as never;

  test("rows group by a column, in the order each value first appears; the heading links from the group's first row", () => {
    const l = viz({ viz: "list", group: { by: "bucket", link: { kind: "page", from: "uri", line: null, base: null, head: null } } });
    const groups = rowGroups(l, res)!;
    expect(groups.map((g) => [g.key, g.label, g.rows.map((r) => r[1])])).toEqual([
      ["Ready", "Ready", ["a", "c"]],
      ["Done", "Done", ["b"]],
    ]);
    expect(groups[0]!.ref).toBe("oxplow:oxplow/page?page=tasks");
    expect(groups[1]!.ref).toBeNull();
  });

  test("a group's values come first, in order, empty ones too; the rest follow as they appear", () => {
    const l = viz({ viz: "board", group: { by: "bucket", link: null, values: ["Done", "Later"] } });
    const groups = rowGroups(l, res)!;
    expect(groups.map((g) => [g.key, g.value, g.rows.length])).toEqual([
      ["Done", "Done", 1],
      ["Later", "Later", 0],
      ["Ready", "Ready", 2],
    ]);
  });

  test("a group's labels name its headings; the value stays what a drop binds", () => {
    const l = viz({ viz: "board", group: { by: "bucket", link: null, values: ["Done", "Later"], labels: { Done: "Finished", Later: "Not yet" } } });
    const groups = rowGroups(l, res)!;
    expect(groups.map((g) => [g.value, g.label])).toEqual([
      ["Done", "Finished"],
      ["Later", "Not yet"],
      ["Ready", "Ready"],
    ]);
  });

  test("an ungrouped viz, or one whose group column isn't in the result, has no groups", () => {
    expect(rowGroups(viz({ viz: "list" }), res)).toBeNull();
    expect(rowGroups(viz({ viz: "list", group: { by: "gone", link: null } }), res)).toBeNull();
  });

  test("emphasis is a truthy cell; depth an integer cell, else 0", () => {
    const l = viz({ emphasis: "on", depth: "d" });
    expect(rows.map((r) => rowEmphasized(l, cols, r))).toEqual([false, true, false]);
    expect(rows.map((r) => rowDepth(l, cols, r))).toEqual([0, 1, 2]);
    expect(rowEmphasized(viz(), cols, rows[1]!)).toBe(false);
    expect(rowDepth(viz({ depth: "title" }), cols, rows[0]!)).toBe(0);
    expect(rowEmphasized(viz({ emphasis: "title" }), cols, ["x", "false"])).toBe(false);
  });
});

describe("cellLinkRef", () => {
  const cols = ["id", "title", "path", "page", "request"];
  const row = [42, "Fix it", "src/a.ts", "oxplow:oxplow/knowledge?id=auth-flow&store=oxwiki", "oxplow:oxplow/request?id=req7"];

  test("a page link reads its ref from `from`", () => {
    expect(cellLinkRef({ kind: "page", from: "uri", line: null, base: null, head: null }, "title", [...row, "oxplow:oxplow/task?id=E-1&provider=issues"], [...cols, "uri"])).toBe("oxplow:oxplow/task?id=E-1&provider=issues");
  });
  test("file / knowledge links default to the column itself", () => {
    expect(cellLinkRef({ kind: "file", from: null, line: null, base: null, head: null }, "path", row, cols)?.id).toBe("oxplow:oxplow/file?path=src/a.ts");
    expect(cellLinkRef({ kind: "knowledge", from: null, line: null, base: null, head: null }, "page", row, cols)?.id).toBe("oxplow:oxplow/knowledge?id=auth-flow&store=oxwiki");
  });
  test("a request link opens the request's Changes page from its id", () => {
    const at = (id: number | string) => cellLinkRef({ kind: "request", from: "id", line: null, base: null, head: null }, "title", [id], ["id"]);
    expect(at(7)).toBe("oxplow:oxplow/request?id=req7");
    expect(at("req7")).toBe("oxplow:oxplow/request?id=req7");
  });
  test("null or missing target gives no link", () => {
    expect(cellLinkRef({ kind: "file", from: "path", line: null, base: null, head: null }, "title", [null, "x", null, null, null], cols)).toBeNull();
    expect(cellLinkRef({ kind: "file", from: "nope", line: null, base: null, head: null }, "title", row, cols)).toBeNull();
  });
});

describe("formatCell", () => {
  test("renders scalars as text", () => {
    expect(formatCell(null)).toBe("—");
    expect(formatCell(1.5)).toBe("1.5");
    expect(formatCell(1200)).toBe("1200"); // ids must not get grouping separators
    expect(formatCell(true)).toBe("yes");
    expect(formatCell("x")).toBe("x");
  });
  // one time format — a stored timestamp shows in local time, as
  // the rest of the app does; a day (a chart bucket) stays a day.
  test("a timestamp shows in local time; a date stays a date", () => {
    const at = "2026-10-05T04:55:02.914532Z";
    expect(formatCell(at)).toBe(formatShortDateTime(at));
    expect(formatCell(at)).not.toContain("T04:55");
    expect(formatCell("2026-10-05")).toBe("2026-10-05");
    expect(isTimestamp(at)).toBe(true);
    expect(isTimestamp("2026-10-05")).toBe(false);
  });
  test("a number with a unit shows it", () => {
    expect(formatCell(16446, "ms")).toBe(formatMetricValue(16446, "ms"));
    expect(formatCell(42.5, "%")).toBe("42.5%");
    expect(formatCell(7, null)).toBe("7");
  });
});

describe("parseParamInput", () => {
  test("numbers stay numbers, everything else is text, blank is null", () => {
    expect(parseParamInput("3")).toBe(3);
    expect(parseParamInput("2.5")).toBe(2.5);
    expect(parseParamInput("done")).toBe("done");
    expect(parseParamInput("  ")).toBeNull();
    expect(parseParamInput("007x")).toBe("007x");
    // A number that wouldn't be written as it was typed is a name or an id.
    for (const t of ["1.10", "2.0", "007", "-0", "12345678901234567890"]) expect(parseParamInput(t)).toBe(t);
  });
});

describe("changedParams", () => {
  test("keeps only values that differ from the viz defaults", () => {
    const l = viz({ params: [{ name: "a", label: null, default: 1 }, { name: "b", label: null, default: "x" }] });
    expect(changedParams(l, { a: 1, b: "y" })).toEqual({ b: "y" });
    expect(changedParams(l, {})).toEqual({});
  });

  // What a page writes into its ref: a value is its default by its type,
  // so a bool's echo (0) is its default false, and a key that isn't a
  // viz param (a page's own `uri`) is kept as it is.
  test("compares by type and keeps keys that aren't viz params", () => {
    const l = viz({
      params: [
        { name: "merges", label: null, default: false, type: "bool" },
        { name: "range", label: null, default: "30d", type: "date_range" },
      ],
    });
    expect(changedParams(l, { merges: 0, range: "30d", uri: "oxplow:oxplow/task?id=tsk1&provider=oxtask" })).toEqual({ uri: "oxplow:oxplow/task?id=tsk1&provider=oxtask" });
    expect(changedParams(l, { merges: true, range: "7d" })).toEqual({ merges: true, range: "7d" });
  });
});


describe("limitRows", () => {
  test("caps rows for compact views and marks the result truncated", () => {
    const r = { columns: ["n"], rows: [[1], [2], [3]], truncated: false };
    expect(limitRows(r, 2)).toEqual({ columns: ["n"], rows: [[1], [2]], truncated: true });
    expect(limitRows(r, 5)).toBe(r);
    expect(limitRows(r, undefined)).toBe(r);
  });
});

describe("slugify", () => {
  test("titles become lowercase-dash slugs valid for viz files", () => {
    expect(slugify("Open Tasks by Thread")).toBe("open-tasks-by-thread");
    expect(slugify("  What's  waiting?? ")).toBe("what-s-waiting");
    expect(slugify("---")).toBe("viz");
  });
});

describe("links added for extraction", () => {
  const cols = ["id", "path", "ln", "sha", "key"];
  const row = [42, "src/a.rs", 7, "abc123", "oxplow.complexity"];
  test("file links can carry a line", () => {
    const ref = cellLinkRef({ kind: "file", from: "path", line: "ln", base: null, head: null }, "path", row, cols);
    expect(ref?.id).toBe("oxplow:oxplow/file?path=src/a.rs#lines=7-7");
    expect(lineOf(ref as TabRef)).toBe(7);
  });
  test("commit and metric links", () => {
    expect(cellLinkRef({ kind: "commit", from: "sha", line: null, base: null, head: null }, "sha", row, cols)?.id).toMatch(/^oxplow:oxplow\/commit\?/);
    expect(cellLinkRef({ kind: "metric", from: "key", line: null, base: null, head: null }, "key", row, cols)?.id).toBe(
      "oxplow:oxplow/metric?metric=oxplow.complexity",
    );
  });
});

describe("chart data", () => {
  const result = (columns: string[], rows: (string | number | null)[][]) => ({ columns, rows, truncated: false });
  test("bar rows read chart.x / chart.y", () => {
    const l = viz({ viz: "bar", chart: { x: "day", y: "n", series: null, label: null, size: null, group: null } });
    expect(barRows(l, result(["day", "n"], [["mon", 3], ["tue", null]]))).toEqual([
      { label: "mon", value: 3, row: ["mon", 3], time: false },
      { label: "tue", value: 0, row: ["tue", null], time: false },
    ]);
  });
  test("bar rows know a time axis from the raw values, not the formatted label", () => {
    const l = viz({ viz: "bar", chart: { x: "at", y: "n", series: null, label: null, size: null, group: null } });
    const zoned = barRows(l, result(["at", "n"], [["2026-11-01T09:00:00Z", 1], ["2026-11-02T09:00:00+02:00", 2]]));
    expect(zoned.map((r) => r.time)).toEqual([true, true]);
    expect(zoned[0]!.label).not.toMatch(/^2026-11-01T/);
    expect(barRows(l, result(["at", "n"], [["2026-11-01", 1]]))[0]!.time).toBe(true);
    expect(barRows(l, result(["at", "n"], [["2026-oxplow", 1]]))[0]!.time).toBe(false);
  });
  test("line series split by chart.series and parse times", () => {
    const l = viz({ viz: "line", chart: { x: "at", y: "v", series: "s", label: null, size: null, group: null } });
    const out = lineSeries(
      l,
      result(["at", "v", "s"], [["2026-01-01T00:00:00Z", 1, "a"], ["2026-01-02T00:00:00Z", 2, "a"], [5, 9, "b"]]),
    );
    expect(out.map((s) => s.name)).toEqual(["a", "b"]);
    // Each point keeps its row, so a click on it can pick that row.
    expect(out[0]!.points).toEqual([
      { t: Date.parse("2026-01-01T00:00:00Z"), v: 1, row: ["2026-01-01T00:00:00Z", 1, "a"] },
      { t: Date.parse("2026-01-02T00:00:00Z"), v: 2, row: ["2026-01-02T00:00:00Z", 2, "a"] },
    ]);
    expect(out[1]!.points).toEqual([{ t: 5, v: 9, row: [5, 9, "b"] }]);
  });
  test("a line's targets column gives each series its target: the last one it states", () => {
    const l = viz({ viz: "line", chart: { x: "at", y: "v", series: "s", label: null, size: null, group: null, targets: "goal" } });
    const out = lineSeries(
      l,
      result(["at", "v", "s", "goal"], [[1, 1, "a", 10], [2, 2, "a", 12], [3, 9, "b", null]]),
    );
    expect(out.map((s) => [s.name, s.target])).toEqual([["a", 12], ["b", null]]);
    // Without the column, no series has one.
    const plain = lineSeries(viz({ viz: "line", chart: { x: "at", y: "v", series: null, label: null, size: null, group: null } }), result(["at", "v"], [[1, 1]]));
    expect(plain[0]!.target).toBeNull();
  });
});

test("numericRowId strips a UI id prefix", () => {
  expect(numericRowId("tsk42")).toBe(42);
  expect(numericRowId("thr7")).toBe(7);
  expect(numericRowId("req262")).toBe(262);
  expect(numericRowId("12")).toBe(12);
  expect(numericRowId("abc")).toBeNull();
});

test("mergeDirectory slots viz entries into their categories, keeping category order", () => {
  const e = (id: string, category: string) => ({ id, label: id, ref: { id, kind: "page", payload: null }, category }) as never;
  const merged = mergeDirectory(
    [e("tasks", "Work"), e("git", "Git"), e("settings", "System")],
    [e("usage", "Activity"), e("mine", "Dashboards"), e("plan", "Work")],
  );
  expect(merged.map((m: { id: string }) => m.id)).toEqual(["tasks", "plan", "git", "usage", "mine", "settings"]);
});

describe("change links", () => {
  const cols = ["path", "ln", "base", "head", "dup"];
  test("diff-at opens the file's diff between the change's two sides, at the line", () => {
    const ref = cellLinkRef(
      { kind: "diff-at", from: "path", line: "ln", base: "base", head: "head" },
      "path",
      ["src/a.rs", 12, "git:abc1234", "git:def5678", null],
      cols,
    )!;
    expect(isPage(ref, "diff")).toBe(true);
    const spec = (r: TabRef) => diffSpecOf(r)!;
    const p = spec(ref);
    expect(p.path).toBe("src/a.rs");
    expect(p.leftVersion).toEqual("git:abc1234");
    expect(p.rightVersion).toEqual("git:def5678");
    expect(p.revealLine).toBe(12);
    const working = cellLinkRef(
      { kind: "diff-at", from: "path", line: null, base: "base", head: "head" },
      "path",
      ["src/a.rs", null, "git:HEAD", "working", null],
      cols,
    )!;
    expect(spec(working).rightVersion).toEqual("working");
    // A change between two snapshots; those open too.
    const between = cellLinkRef(
      { kind: "diff-at", from: "path", line: null, base: "base", head: "head" },
      "path",
      ["a", null, "snap:3", "snap:4", null],
      cols,
    )!;
    expect(spec(between).leftVersion).toEqual("snap:3");
    expect(spec(between).rightVersion).toEqual("snap:4");
    // A cell that isn't a revision opens nothing rather than a guess.
    expect(
      cellLinkRef(
        { kind: "diff-at", from: "path", line: null, base: "base", head: "head" },
        "path",
        ["a", null, "abc1234", "working tree", null],
        cols,
      ),
    ).toBeNull();
  });
  test("compare opens both ranges side by side at the change's version", () => {
    const ref = cellLinkRef(
      { kind: "compare", from: "dup", line: null, base: null, head: "head" },
      "dup",
      ["x", null, null, "git:def5678", "src/b.rs:3-12|src/a.rs:40-49"],
      cols,
    )!;
    expect(isPage(ref, "duplicate-block")).toBe(true);
    expect(duplicateBlockOf(pagePayload(ref)!.params)).toEqual({
      leftPath: "src/b.rs",
      leftStart: 3,
      leftEnd: 12,
      leftVersion: "git:def5678",
      rightPath: "src/a.rs",
      rightStart: 40,
      rightEnd: 49,
      rightVersion: "git:def5678",
    });
    expect(cellLinkRef({ kind: "compare", from: "dup", line: null, base: null, head: null }, "dup", ["x", null, null, null, "garbage"], cols)).toBeNull();
  });
});

test("page links name any ref, which opens where its kind's page says", () => {
  expect(cellLinkRef({ kind: "page", from: null, line: null, base: null, head: null }, "p", ["oxplow:oxplow/task?id=tsk3&provider=oxtask"], ["p"])).toBe("oxplow:oxplow/task?id=tsk3&provider=oxtask");
  expect(cellLinkRef({ kind: "page", from: null, line: null, base: null, head: null }, "p", ["oxplow:oxplow/page?page=git-dashboard"], ["p"])).toBe("oxplow:oxplow/page?page=git-dashboard");
  expect(cellLinkRef({ kind: "page", from: null, line: null, base: null, head: null }, "p", ["oxplow:oxplow/thread?id=thr1"], ["p"])).toBe("oxplow:oxplow/thread?id=thr1");
});

const result = (columns: string[], rows: (string | number | null)[][]) => ({
  columns,
  rows,
  truncated: false,
  reads: { datasets: [], tables: [], measures: [] },
  freshness: [],
});

describe("structure components (P6.A2)", () => {
  test("treeNodes nests rows under their parents; orphans are roots", () => {
    const l = viz({ viz: "tree", tree: { id: "id", parent: "p", label: "n" } });
    const nodes = treeNodes(
      l,
      result(["id", "p", "n"], [
        ["b", "a", "child"],
        ["a", null, "root"],
        ["c", "b", "grandchild"],
        ["d", "gone", "orphan"],
      ]),
    );
    const shape = (n: { label: string; children: unknown[] }): unknown => ({
      label: n.label,
      children: (n.children as { label: string; children: unknown[] }[]).map(shape),
    });
    expect(nodes.map(shape)).toEqual([
      { label: "root", children: [{ label: "child", children: [{ label: "grandchild", children: [] }] }] },
      { label: "orphan", children: [] },
    ]);
  });

  // A tree over paths (`tree.path`): the same cases as the daemon's
  // (`pages/path_tree.rs`), so what an agent reads is what the window draws.
  describe("a path tree", () => {
    const pathViz = viz({ viz: "tree", tree: { path: "path", status: "status" } as never });
    const shown = (rows: [string, string | null][]) => {
      const out: string[] = [];
      const walk = (nodes: ReturnType<typeof treeNodes>, depth: number) => {
        for (const n of nodes) {
          const marks = (n.marks ?? []).map((m) => m.letter).join("");
          const row = n.made ? "" : ` #${rows.findIndex((r) => r[0] === n.row[0])}`;
          out.push(`${"  ".repeat(depth)}${n.label} ${marks}${row}`);
          walk(n.children, depth + 1);
        }
      };
      walk(treeNodes(pathViz, result(["path", "status"], rows)), 0);
      return out;
    };

    test("folders are made and carry the marks under them", () => {
      expect(shown([["src/ui/a.rs", "modified"], ["src/new.rs", "added"], ["old.rs", "deleted"], ["README.md", null]])).toEqual([
        "src AM",
        "  ui M",
        "    a.rs M #0",
        "  new.rs A #1",
        "README.md  #3",
        "old.rs D #2",
      ]);
    });

    test("a chain of lone folders is one row", () => {
      expect(shown([[".agents/skills/x/SKILL.md", "untracked"], ["a/b/c.rs", "added"], ["a/d.rs", "added"]])).toEqual([
        ".agents/skills/x U",
        "  SKILL.md U #0",
        "a A",
        "  b A",
        "    c.rs A #1",
        "  d.rs A #2",
      ]);
    });

    test("a folder row keeps its row and status", () => {
      expect(shown([["lib", "renamed"], ["lib/x/y.rs", "weird"]])).toEqual(["lib R #0", "  x ", "    y.rs  #1"]);
    });

    test("each node's id is its path, a made folder's row no row of the result", () => {
      const nodes = treeNodes(pathViz, result(["path", "status"], [["a/b/c.rs", "added"]]));
      expect(nodes[0]).toMatchObject({ id: "a/b", label: "a/b", made: true, branch: true });
      expect(nodes[0]!.children[0]).toMatchObject({ id: "a/b/c.rs", label: "c.rs", made: false });
      expect(drawnTreeRows(nodes)).toEqual([["a/b/c.rs", "added"]]);
    });

    // A lazy one is one folder's level: names from the paths, no folders
    // made, each row's own status.
    test("a lazy path tree is the level it was given, by name", () => {
      const lazy = viz({ viz: "tree", tree: { path: "path", status: "status", lazy: "folder", branch: "d" } as never, params: [{ name: "folder", label: null, default: "", options: [] }] as never });
      const nodes = lazyTreeNodes(lazy, result(["path", "status", "d"], [["src/ui", null, 1], ["src/a.rs", "modified", 0]]), new Set(), new Map());
      expect(nodes.map((n) => [n.id, n.label, n.lazy, (n.marks ?? []).map((m) => m.letter).join("")])).toEqual([
        ["src/ui", "ui", true, ""],
        ["src/a.rs", "a.rs", false, "M"],
      ]);
    });
  });

  // A lazy tree (`tree.lazy`): the result is one level; a row the `branch`
  // column marks opens into the rows of its own run, spliced under it.
  const lazyViz = viz({
    viz: "tree",
    tree: { id: "id", parent: "p", label: "n", lazy: "folder", branch: "d" },
    params: [{ name: "folder", label: null, default: "", options: [] }] as never,
  });
  const level = (rows: (string | number | null)[][]) => result(["id", "p", "n", "d"], rows);
  const top = level([
    ["src", "", "src", 1],
    ["a.rs", "", "a.rs", 0],
  ]);
  const loaded = (rows: (string | number | null)[][]) => ({ run: { viz: lazyViz, params: {}, result: level(rows) } as unknown as VizRun, error: null });
  const shape = (n: { label: string; branch: boolean; lazy: boolean; children: unknown[]; state: unknown }): unknown => ({
    label: n.label,
    branch: n.branch,
    lazy: n.lazy,
    state: n.state,
    children: (n.children as (typeof n)[]).map(shape),
  });

  test("lazyTreeNodes marks the rows that open and keeps them closed until opened", () => {
    expect(lazyTreeNodes(lazyViz, top, new Set(), new Map()).map(shape)).toEqual([
      { label: "src", branch: true, lazy: true, state: null, children: [] },
      { label: "a.rs", branch: false, lazy: false, state: null, children: [] },
    ]);
  });

  test("lazyTreeNodes splices an open branch's run under it, loading until it answers", () => {
    const open = new Set(["src", "src/lib"]);
    expect(lazyTreeNodes(lazyViz, top, open, new Map()).map(shape)[0]).toEqual({ label: "src", branch: true, lazy: true, state: "loading", children: [] });
    const runs = new Map([
      ["src", loaded([["src/lib", "src", "lib", 1], ["src/main.rs", "src", "main.rs", 0]])],
      ["src/lib", loaded([["src/lib/x.rs", "src/lib", "x.rs", 0]])],
    ]);
    expect(lazyTreeNodes(lazyViz, top, open, runs).map(shape)[0]).toEqual({
      label: "src", branch: true, lazy: true, state: null,
      children: [
        { label: "lib", branch: true, lazy: true, state: null, children: [{ label: "x.rs", branch: false, lazy: false, state: null, children: [] }] },
        { label: "main.rs", branch: false, lazy: false, state: null, children: [] },
      ],
    });
    const failed = new Map([["src", { run: null, error: "no such folder" }]]);
    expect(lazyTreeNodes(lazyViz, top, new Set(["src"]), failed).map(shape)[0]).toMatchObject({ state: { error: "no such folder" } });
  });

  test("lazyTreeNodes still nests the rows the result nests, and a row with children is not lazy", () => {
    const mixed = level([
      ["src", "", "src", 1],
      ["src/a.rs", "src", "a.rs", 0],
    ]);
    expect(lazyTreeNodes(lazyViz, mixed, new Set(), new Map()).map(shape)).toEqual([
      { label: "src", branch: true, lazy: false, state: null, children: [{ label: "a.rs", branch: false, lazy: false, state: null, children: [] }] },
    ]);
  });

  test("lazyTreeProblem says when the branch column isn't in the result", () => {
    expect(lazyTreeProblem(lazyViz, top)).toBeNull();
    expect(lazyTreeProblem(lazyViz, result(["id", "p", "n"], [["src", "", "src"]]))).toBe("the tree's `branch` column `d` isn't in the result");
    expect(lazyTreeProblem(viz({ viz: "tree", tree: { id: "id", parent: "p", label: "n" } }), top)).toBeNull();
  });

  test("drawnTreeRows lists the rows in tree order, spliced children included", () => {
    const runs = new Map([["src", loaded([["src/main.rs", "src", "main.rs", 0]])]]);
    const nodes = lazyTreeNodes(lazyViz, top, new Set(["src"]), runs);
    expect(drawnTreeRows(nodes).map((r) => r[0])).toEqual(["src", "src/main.rs", "a.rs"]);
  });

  test("wantedBranches are the open branches reachable through open parents, with their id cells", () => {
    const open = new Set(["src", "src/lib", "gone"]);
    expect(wantedBranches(lazyViz, top, open, new Map())).toEqual([{ id: "src", value: "src" }]);
    const runs = new Map([["src", loaded([["src/lib", "src", "lib", 1]])]]);
    expect(wantedBranches(lazyViz, top, open, runs)).toEqual([{ id: "src", value: "src" }, { id: "src/lib", value: "src/lib" }]);
    expect(wantedBranches(lazyViz, top, new Set(["src/lib"]), runs)).toEqual([]);
  });

  test("treeNodes survives a cycle", () => {
    const l = viz({ viz: "tree", tree: { id: "id", parent: "p", label: "id" } });
    expect(treeNodes(l, result(["id", "p"], [["a", "b"], ["b", "a"]]))).toEqual([]);
  });

  test("timelineEntries sort oldest first and carry refs", () => {
    const l = viz({ viz: "timeline", timeline: { at: "at", label: "w", uri: "r" } });
    const out = timelineEntries(
      l,
      result(["at", "w", "r"], [
        ["2026-09-30", "shipped", "oxplow:oxplow/commit?sha=abc"],
        ["2026-09-29", "started", null],
      ]),
    );
    expect(out.map((e) => [e.at, e.label, e.ref])).toEqual([
      ["2026-09-29", "started", null],
      ["2026-09-30", "shipped", "oxplow:oxplow/commit?sha=abc"],
    ]);
  });

  test("stepItems map statuses, anything unknown pending", () => {
    const l = viz({ viz: "steps", steps: { label: "s", status: "st" } });
    expect(stepItems(l, result(["s", "st"], [["plan", "done"], ["build", "active"], ["test", "failed"], ["ship", "later"]]))).toEqual([
      { label: "plan", status: "done", row: ["plan", "done"] },
      { label: "build", status: "active", row: ["build", "active"] },
      { label: "test", status: "failed", row: ["test", "failed"] },
      { label: "ship", status: "pending", row: ["ship", "later"] },
    ]);
  });

  test("sectionRows are a row each in order: title, link, body, and a stable key (id column, else title; repeats numbered)", () => {
    const l = viz({ viz: "sections", sections: { title: "t", id: null, link: "u", body: "b" } });
    const out = sectionRows(
      l,
      result(["id", "t", "u", "b"], [
        ["a", "Alpha", "oxplow:oxplow/page?page=x", "hi"],
        ["b", "Beta", "not a uri", "  "],
        ["", "", null, null],
      ]),
    );
    expect(out.map((s) => [s.key, s.title, s.link, s.body])).toEqual([
      ["a", "Alpha", "oxplow:oxplow/page?page=x", "hi"],
      ["b", "Beta", null, null],
      ["", "", null, null],
    ]);
  });

  test("sectionRows: the named id column wins; without one and no `id`, the title keys the row", () => {
    const named = viz({ viz: "sections", sections: { title: "t", id: "slug", link: null, body: null } });
    expect(sectionRows(named, result(["id", "slug", "t"], [["1", "s1", "T"]])).map((s) => s.key)).toEqual(["s1"]);
    const none = viz({ viz: "sections", sections: { title: "t", id: null, link: null, body: null } });
    expect(sectionRows(none, result(["t"], [["Same"], ["Same"], ["Other"]])).map((s) => s.key)).toEqual(["Same", "Same-2", "Other"]);
    expect(sectionRows(viz({ viz: "sections", sections: { title: "gone", id: null, link: null, body: null } }), result(["t"], [["x"]]))).toEqual([]);
  });

  test("sectionParts: rows with the same group go under one group, groups in order of first appearance, a row with no group stays where it is; the link is the first row's", () => {
    const l = viz({ viz: "sections", sections: { title: "t", id: null, link: null, body: null, group: "g", group_link: "gu" } });
    const rows = sectionRows(
      l,
      result(["t", "g", "gu"], [
        ["P1", "Alpha", "oxplow:oxplow/page?page=a"],
        ["Q1", "Beta", null],
        ["P2", "Alpha", null],
        ["Loose", null, null],
      ]),
    );
    const parts = sectionParts(rows);
    expect(parts.map((p) => (p.kind === "group" ? `${p.name}:${p.rows.map((r) => r.title).join(",")}:${p.link}` : `row:${p.section.title}`))).toEqual([
      "Alpha:P1,P2:oxplow:oxplow/page?page=a",
      "Beta:Q1:null",
      "row:Loose",
    ]);
  });

  test("sections' role columns are never facts", () => {
    const l = viz({ viz: "sections", sections: { title: "t", id: "id", link: "u", body: "b" } });
    expect(displayColumns(l, ["id", "t", "u", "b", "kind"]).map((c) => c.key)).toEqual(["kind"]);
    const g = viz({ viz: "sections", sections: { title: "t", id: "id", link: "u", body: "b", group: "g", group_link: "gu" } });
    expect(displayColumns(g, ["id", "t", "u", "b", "g", "gu", "kind"]).map((c) => c.key)).toEqual(["kind"]);
  });

  test("codeRows keep rows naming a file, with their filesystem, revision and marked lines", () => {
    const l = viz({ viz: "code", code: { path: "p", filesystem: "f", revision: "r", lines: "l", sync: false } });
    expect(
      codeRows(l, result(["p", "f", "r", "l"], [["x.rs", null, "git:abc", "40-12"], ["y.rs", "oxplow:temp", null, null], ["z.rs", "", "", "1"], [null, null, null, null]])),
    ).toEqual([
      { path: "x.rs", filesystem: null, revision: "git:abc", lines: { start: 12, end: 40 }, row: ["x.rs", null, "git:abc", "40-12"] },
      { path: "y.rs", filesystem: "oxplow:temp", revision: null, lines: null, row: ["y.rs", "oxplow:temp", null, null] },
      { path: "z.rs", filesystem: null, revision: null, lines: { start: 1, end: 1 }, row: ["z.rs", "", "", "1"] },
    ]);
  });

  test("editorRow is the first row's file and the line it lands on", () => {
    const l = viz({ viz: "editor", editor: { path: "p", lines: "l" } });
    expect(editorRow(l, result(["p", "l"], [["src/a.rs", "12-14"]]))).toEqual({ path: "src/a.rs", filesystem: null, line: 12, blame: false });
    expect(editorRow(l, result(["p", "l"], [["src/a.rs", null]]))).toEqual({ path: "src/a.rs", filesystem: null, line: null, blame: false });
    expect(editorRow(l, result(["p", "l"], []))).toBeNull();
  });

  test("editorRow says when the file opens with its blame shown (`#blame=1`)", () => {
    const l = viz({ viz: "editor", editor: { path: "p", blame: "b" } } as never);
    expect(editorRow(l, result(["p", "b"], [["a.rs", "1"]]))?.blame).toBe(true);
    expect(editorRow(l, result(["p", "b"], [["a.rs", null]]))?.blame).toBe(false);
  });

  test("diffRow is the first row's file, two revisions and the line it lands on", () => {
    const l = viz({ viz: "diff", diff: { path: "p", from: "a", to: "b", lines: "l" } });
    expect(diffRow(l, result(["p", "a", "b", "l"], [["x.rs", "git:abc", "working", "7-9"], ["y.rs", "git:abc", "working", null]]))).toEqual({
      path: "x.rs",
      leftVersion: "git:abc",
      rightVersion: "working",
      baseLabel: "abc",
      revealLine: 7,
    });
    expect(diffRow(l, result(["p", "a", "b", "l"], []))).toBeNull();
    // A `base` column says the older side as the header reads it.
    const named = viz({ viz: "diff", diff: { path: "p", from: "a", to: "b", lines: null, base: "m" } });
    expect(diffRow(named, result(["p", "a", "b", "m"], [["x.rs", "git:abc", "working", "HEAD"]]))?.baseLabel).toBe("HEAD");
    expect(diffRow(named, result(["p", "a", "b", "m"], [["x.rs", "git:abc", "working", null]]))?.baseLabel).toBe("abc");
  });

  test("parseLines reads a line or a range, ends in order", () => {
    expect(parseLines("12")).toEqual({ start: 12, end: 12 });
    expect(parseLines(" 40-12 ")).toEqual({ start: 12, end: 40 });
    expect(parseLines("0-3")).toBeNull();
    expect(parseLines("x")).toBeNull();
    expect(parseLines(null)).toBeNull();
  });

  test("hunkRows keep rows naming a file and two revisions", () => {
    const l = viz({ viz: "hunks", hunks: { path: "p", from: "a", to: "b" } });
    expect(
      hunkRows(l, result(["p", "a", "b"], [["x.rs", "git:abc", "working"], ["y.rs", null, "working"]])),
    ).toEqual([{ path: "x.rs", from: "git:abc", to: "working", row: ["x.rs", "git:abc", "working"] }]);
  });
});

test("a column's format reads its value; a value it doesn't read shows as without one", () => {
  expect(formatCell(1536, undefined, "bytes")).toBe("1.5 KB");
  expect(formatCell(0.25, undefined, "percent")).toBe("25%");
  expect(formatCell(1500, undefined, "duration")).not.toBe("1500");
  expect(formatCell("2026-10-17T10:00:00Z", undefined, "relative")).toMatch(/ago|just now|\d/);
  expect(formatCell("plain", undefined, "date")).toBe("plain");
  expect(formatCell(3, undefined, "date")).toBe("3");
});

describe("a column that highlights a param", () => {
  test("the column names the param, and markParts splits text around each case-insensitive match", () => {
    const l = viz({ columns: [{ key: "title", label: null, link: null, unit: null, highlight: "filter" }] });
    expect(displayColumns(l, ["title"])[0]?.highlight).toBe("filter");
    expect(markParts("The Quick quick fox", "quick")).toEqual([
      { text: "The ", mark: false },
      { text: "Quick", mark: true },
      { text: " ", mark: false },
      { text: "quick", mark: true },
      { text: " fox", mark: false },
    ]);
    expect(markParts("abc", "")).toEqual([{ text: "abc", mark: false }]);
    expect(markParts("abc", "z")).toEqual([{ text: "abc", mark: false }]);
    expect(markParts("a.b", ".")).toEqual([
      { text: "a", mark: false },
      { text: ".", mark: true },
      { text: "b", mark: false },
    ]);
  });
});

describe("sparkline and badge formats", () => {
  test("a series reads as its latest value; anything else as it is", () => {
    expect(formatCell("[1,2,3.5]", undefined, "sparkline")).toBe("3.5");
    expect(formatCell("[]", undefined, "sparkline")).toBe("");
    expect(formatCell("not a series", undefined, "sparkline")).toBe("not a series");
    expect(formatCell("ok", undefined, "badge")).toBe("ok");
  });
  test("sparklineValues are the numbers of a JSON array, else null", () => {
    expect(sparklineValues("[1, 2, null, 3]")).toEqual([1, 2, 3]);
    expect(sparklineValues('["4", 5]')).toEqual([4, 5]);
    expect(sparklineValues("{}")).toBeNull();
    expect(sparklineValues("nope")).toBeNull();
    expect(sparklineValues(null)).toBeNull();
    expect(sparklineValues(7)).toBeNull();
  });
  test("a column carries its expand viz", () => {
    const l = viz({ columns: [{ key: "a", label: null, link: null, unit: null, icon: null, tone: null, expand: "x/detail" }] as never });
    expect(displayColumns(l, ["a"])[0]!.expand).toBe("x/detail");
  });
});

describe("foldedAway", () => {
  const viz = { depth: "d" } as unknown as import("../tauri-bridge/generated/bindings.js").VizConfig;
  const columns = ["uri", "d"];
  const rows = [["a", 0], ["a1", 1], ["a11", 2], ["b", 0], ["b1", 1]] as import("../tauri-bridge/generated/bindings.js").SqlCell[][];
  const id = (r: unknown[]) => String(r[0]);
  test("a parent is a row the next row is deeper than", () => {
    const { parents, hidden } = foldedAway(viz, columns, rows, new Set(), id);
    expect([...parents].map(id)).toEqual(["a", "a1", "b"]);
    expect(hidden.size).toBe(0);
  });
  test("a closed parent hides its children at every depth, and no sibling after them", () => {
    const { hidden } = foldedAway(viz, columns, rows, new Set(["a"]), id);
    expect([...hidden].map(id)).toEqual(["a1", "a11"]);
    const inner = foldedAway(viz, columns, rows, new Set(["a1"]), id);
    expect([...inner.hidden].map(id)).toEqual(["a11"]);
  });
  test("a viz without depth folds nothing", () => {
    const flat = foldedAway({ depth: null } as never, columns, rows, new Set(["a"]), id);
    expect(flat.hidden.size + flat.parents.size).toBe(0);
  });
});

test("a row mention is the text the Rust reader (uri::prompt_refs) pins", () => {
  const fx = JSON.parse(
    readFileSync(join(import.meta.dir, "../../../../crates/oxplow-domain/tests/fixtures/prompt_refs.json"), "utf8"),
  ).row_mention;
  expect(rowMention(fx.page, fx.columns, fx.row)).toBe(fx.text);
});

test("a row that links nowhere is a mention of its page node's row", () => {
  expect(rowMention("acme/list#items", ["id", "n"], ["a", 2])).toBe('[oxplow page acme/list#items row: id="a", n=2] ');
});
describe("itemList", () => {
  test("a JSON array of strings and { text, hint?, uri? } objects is items; anything else drops, and a non-array is null", () => {
    expect(itemList('["a",{"text":"b","hint":"why"},{"text":"c","uri":"oxplow:oxplow/page?page=x"},{"nope":1},3,{"text":"","hint":"h"}]')).toEqual([
      { text: "a" },
      { text: "b", hint: "why" },
      { text: "c", uri: "oxplow:oxplow/page?page=x" },
    ]);
    expect(itemList("[]")).toEqual([]);
    expect(itemList("not json")).toBeNull();
    expect(itemList('{"text":"a"}')).toBeNull();
    expect(itemList(null)).toBeNull();
    expect(itemList(3)).toBeNull();
  });
});

// How a table column's cells wrap, decided from its format and its values.
describe("columnWrap", () => {
  test("dates, numbers and unit columns never wrap", () => {
    expect(columnWrap("datetime", false, ["Oct 17 at 11:00 PM"])).toBe("nowrap");
    expect(columnWrap("relative", false, ["3 minutes ago, roughly"])).toBe("nowrap");
    expect(columnWrap("integer", false, ["12"])).toBe("nowrap");
    expect(columnWrap("bytes", false, ["1.2 MB"])).toBe("nowrap");
    expect(columnWrap(null, true, ["5 counts of a very long unit name"])).toBe("nowrap");
  });
  test("short values without spaces never wrap", () => {
    expect(columnWrap(null, false, ["resource", "date_range", "1 count".replace(" ", "_")])).toBe("nowrap");
  });
  test("words break only between words", () => {
    expect(columnWrap(null, false, ["a long session title", "short"])).toBe("words");
    expect(columnWrap(null, false, ["1 count", "2 counts"])).toBe("words");
  });
  test("a long unbroken token breaks anywhere", () => {
    expect(columnWrap(null, false, ["oxplow:file:/a/very/long/path/to/some/file.rs", "x"])).toBe("breakable");
    expect(columnWrap(null, false, ["two words", "x".repeat(25)])).toBe("breakable");
  });
  test("an empty column is words", () => {
    expect(columnWrap(null, false, [])).toBe("words");
  });
});

// A `depth` list nests: a row followed by deeper rows is their parent, and
// they sit in its panel until a row as shallow as it comes.
test("nestRows makes each parent hold the deeper rows after it", () => {
  const rows = [["Epic", 0], ["Child", 1], ["Grandchild", 2], ["Child 2", 1], ["Loose", 0], ["Orphan", 1]].map((r, i) => [r as unknown[], i] as const);
  const shape = (ns: ReturnType<typeof nestRows>): unknown[] => ns.map((n) => (n.kids.length ? [n.i, shape(n.kids)] : n.i));
  expect(shape(nestRows(rows as never, (r) => r[1] as number))).toEqual([[0, [[1, [2]], 3]], [4, [5]]]);
  expect(shape(nestRows([], () => 0))).toEqual([]);
});

describe("actionOptionsOf", () => {
  test("an action's options are the rows of the loader it names", () => {
    const loaders = {
      stages: { result: { columns: ["value", "label", "group"], rows: [["ready", "Ready", "todo"], ["done", null, null], [null, "x", null]] } },
    };
    const options = actionOptionsOf(
      [{ id: "mark", optionsFrom: "stages" }, { id: "open" }, { id: "assign", optionsFrom: "threads" }],
      loaders,
    );
    // A null label shows the value; a row with no value is no option; a
    // loader that didn't run gives none.
    expect(options).toEqual({
      mark: [
        { value: "ready", label: "Ready", group: "todo" },
        { value: "done", label: "done", group: null },
      ],
    });
  });
});

// A row's Open In ▸ is for the file, directory or web page it names: a
// file or directory link, a web URL, or the working copy's side of a diff.
describe("rowOpenInRef", () => {
  const col = (key: string, link: object) => ({ key, link }) as unknown as VizConfig["columns"][number];
  test("a file link names its file", () => {
    const v = viz({ columns: [col("path", { kind: "file" })] });
    expect(rowOpenInRef(v, ["path"], ["src/a.ts"])).toBe("oxplow:oxplow/file?path=src/a.ts");
  });
  test("a page link to a directory, or a web URL, names it", () => {
    const v = viz({ columns: [col("target", { kind: "page" })] });
    expect(rowOpenInRef(v, ["target"], ["oxplow:oxplow/dir?path=src"])).toBe("oxplow:oxplow/dir?path=src");
    expect(rowOpenInRef(v, ["target"], ["https://example.com/x"])).toBe("https://example.com/x");
    expect(rowOpenInRef(v, ["target"], ["oxplow:oxplow/task?provider=p&id=1"])).toBeNull();
    // A diff to the working copy names its file; one between commits doesn't.
    expect(rowOpenInRef(v, ["target"], ["oxplow:oxplow/page?page=diff&path=src/a.ts&left=git:HEAD&right=working"])).toBe("oxplow:oxplow/file?path=src/a.ts");
    expect(rowOpenInRef(v, ["target"], ["oxplow:oxplow/page?page=diff&path=src/a.ts&left=git:a&right=git:b"])).toBeNull();
  });
  // A row whose links name different things (an import's file and the
  // file it imports from) is about none of them: its menu offers no Open
  // In, no commands and no ref to add, which one would be a guess.
  test("a row linking to two different things names neither; two links to the same thing name it", () => {
    const v = viz({ columns: [col("file", { kind: "file" }), col("from", { kind: "file" })] });
    expect(rowOpenInRef(v, ["file", "from"], ["src/a.rs", "src/b.rs"])).toBeNull();
    expect(rowRef(v, ["file", "from"], ["src/a.rs", "src/b.rs"])).toBeNull();
    expect(rowContext(v, ["file", "from"], ["src/a.rs", "src/b.rs"])).toEqual({ text: rowMention(v.id, ["file", "from"], ["src/a.rs", "src/b.rs"]).trim() });
    expect(rowOpenInRef(v, ["file", "from"], ["src/a.rs", "src/a.rs"])).toBe("oxplow:oxplow/file?path=src/a.rs");
    // One link left empty: the row names the other.
    expect(rowRef(v, ["file", "from"], ["src/a.rs", null])).toBe("oxplow:oxplow/file?path=src/a.rs");
  });
  test("a diff to the working copy names the file; one between commits names nothing", () => {
    const v = viz({ columns: [col("path", { kind: "diff-at", base: "base", head: "head" })] });
    expect(rowOpenInRef(v, ["path", "base", "head"], ["src/a.ts", "git:HEAD", "working"])).toBe("oxplow:oxplow/file?path=src/a.ts");
    expect(rowOpenInRef(v, ["path", "base", "head"], ["src/a.ts", "git:abc", "git:def"])).toBeNull();
  });
});

// A content hit's snippet marks its matches with « and » (the index's
// `snippet()`): they are drawn as matches, never shown, and a markdown
// heading's `#` isn't text.
test("a snippet's marks are its matches and its markdown heading marks are dropped", () => {
  expect(snippetParts("# «QA» «note» Body text plain")).toEqual([
    { text: "QA", hit: true },
    { text: " ", hit: false },
    { text: "note", hit: true },
    { text: " Body text plain", hit: false },
  ]);
  expect(snippetParts("…before ## Heading «word» after")).toEqual([
    { text: "…before Heading ", hit: false },
    { text: "word", hit: true },
    { text: " after", hit: false },
  ]);
  expect(snippetParts("plain")).toEqual([{ text: "plain", hit: false }]);
  expect(snippetParts("issue #42 is «open»")).toEqual([
    { text: "issue #42 is ", hit: false },
    { text: "open", hit: true },
  ]);
});

test("a snippet column's text is its snippet without the marks", () => {
  expect(formatCell("the «widget» is «built»", undefined, "snippet")).toBe("the widget is built");
});

describe("pager", () => {
  const run = (total: number, at: SqlCell, size?: number): VizRun =>
    ({
      config: {
        viz: "pager",
        pager: { param: "at", total: "n" },
        params: [{ name: "at", type: "page", role: "view", size: size ?? null }],
      },
      params: { at },
      result: { columns: ["n"], rows: [[total]] },
    }) as unknown as VizRun;

  test("its page, of how many, from the total and the page's size", () => {
    expect(pagerState(run(45, "2"))).toEqual({ param: "at", at: 2, pages: 3, total: 45 });
    // A page past the end (the result shrank) is shown as it is, so
    // Back and the numbers still go somewhere.
    expect(pagerState(run(45, 9, 10))).toEqual({ param: "at", at: 9, pages: 5, total: 45 });
    expect(pagerState(run(0, null))).toEqual({ param: "at", at: 1, pages: 0, total: 0 });
  });

  test("every page when there are few, else the ends and those near the page", () => {
    expect(pagerItems(2, 5)).toEqual([1, 2, 3, 4, 5]);
    expect(pagerItems(1, 20)).toEqual([1, 2, 3, "gap", 20]);
    expect(pagerItems(10, 20)).toEqual([1, "gap", 8, 9, 10, 11, 12, "gap", 20]);
    expect(pagerItems(20, 20)).toEqual([1, "gap", 18, 19, 20]);
    expect(pagerItems(4, 20)).toEqual([1, 2, 3, 4, 5, 6, "gap", 20]);
  });
});

test("a timeline's entries are in the order of their times, not of the text that shows them", () => {
  const out = timelineEntries(
    { timeline: { at: "at", label: "w", uri: null } } as never,
    { columns: ["at", "w"], rows: [["2026-12-01T12:00:00Z", "later"], ["2026-11-30T12:00:00Z", "first"], ["2026-09-30T12:00:00Z", "oldest"]], truncated: false } as never,
  );
  expect(out.map((e) => e.label)).toEqual(["oldest", "first", "later"]);
});
