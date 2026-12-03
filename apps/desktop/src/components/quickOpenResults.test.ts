import { describe, expect, test } from "bun:test";

import { commandUri, keyedUri, knowledgeUri } from "../uri/uri.js";
import type { SearchHit } from "../api.js";
import type { PageDirectoryEntry } from "./RailHud/sections.js";
import type { PageCategory } from "./RailHud/sections.js";
import {
  buildLauncherTree,
  toggleSection,
  buildQuickOpenResults,
  buildRecentEntries,
  searchableCommands,
  type CommandEntry,
  nextSectionIndex,
  firstPick,
  type LauncherNavRow,
  type LauncherSection,
} from "./quickOpenResults.js";

function hit(kind: string, refId: string): SearchHit {
  return {
    resource: `oxplow/${kind}`,
    uri: kind === "knowledge" ? knowledgeUri("oxwiki", refId) : keyedUri(`oxplow/${kind}`, refId),
    stream_id: null,
    title: refId,
    snippet: "…",
    tier: 5,
    score: -1,
  };
}

function page(id: string, label: string, category: PageCategory = "Work"): PageDirectoryEntry {
  return { id, label, category, ref: { id, kind: id, payload: null } as PageDirectoryEntry["ref"] };
}

function command(id: string, label: string, enabled = true): CommandEntry {
  return { id, group: "Git", label, enabled, run: () => {}, searchKey: `git ${label}`.toLowerCase() };
}

describe("searchableCommands", () => {
  test("keeps only the commands that can run now", () => {
    const out = searchableCommands([command("oxplow.vcs.commit", "Commit Changes…"), command("oxplow.vcs.pull", "Pull Changes", false)]);
    expect(out.map((c) => c.id)).toEqual(["oxplow.vcs.commit"]);
  });
});

describe("buildQuickOpenResults", () => {
  const pages = [page("oxplow:oxplow/page?page=git", "Git"), page("oxplow:oxplow/page?page=files", "Files")];
  const commands = [command("git.commit", "Commit Changes…"), command("git.pull", "Pull", false)];
  const commandHit = (id: string): SearchHit => ({ ...hit("command", id), uri: commandUri(id) });
  const pageHit = (uri: string): SearchHit => ({ ...hit("page", uri), uri });
  const fileHit = (path: string, tier: number): SearchHit => ({ ...hit("file", path), tier });
  const none = { pages: [], commands: [], files: [], other: [] };
  const shape = (out: ReturnType<typeof buildQuickOpenResults>) => out.map((r) => `${"group" in r ? r.group : "-"}:${r.kind}`);

  // A search hit answering before the pages load would be the first row,
  // and Enter would take it in place of the page the query names.
  test("until the pages have loaded, a query has no results to take", () => {
    const out = buildQuickOpenResults({ query: "Files", pages: null, commands, hits: { ...none, pages: [pageHit("oxplow:oxplow/page?page=files")] } });
    expect(out).toEqual([]);
  });

  test("empty query is launcher mode — pages only, in given order", () => {
    const out = buildQuickOpenResults({ query: "", pages, commands, hits: none });
    expect(out.map((r) => (r.kind === "page" ? r.entry.label : ""))).toEqual(["Git", "Files"]);
  });

  // Fixed groups in a fixed order, each in the backend's order inside it,
  // then a row that opens every result.
  test("Pages, Actions, Files, then Search, then More results", () => {
    const out = buildQuickOpenResults({
      query: "git",
      pages,
      commands,
      hits: {
        other: [hit("knowledge", "git-notes")],
        files: [fileHit("src/git.rs", 2), fileHit("docs/how.md", 5)],
        commands: [commandHit("git.commit")],
        pages: [pageHit("oxplow:oxplow/page?page=git")],
      },
    });
    expect(shape(out)).toEqual(["Pages:page", "Actions:command", "Files:file", "Search:hit", "Search:file", "Search:more"]);
    expect(out[0]).toMatchObject({ kind: "page", entry: { label: "Git" } });
    expect(out[2]).toMatchObject({ kind: "file", path: "src/git.rs" });
    expect(out[5]).toMatchObject({ kind: "more", query: "git" });
  });

  test("a group shows its first few; Files only names that match", () => {
    const many = (n: number, f: (i: number) => SearchHit) => Array.from({ length: n }, (_, i) => f(i));
    const out = buildQuickOpenResults({
      query: "x",
      pages,
      commands,
      hits: {
        pages: many(7, (i) => pageHit(`oxplow:oxplow/page?page=p${i}`)),
        commands: [],
        files: [...many(6, (i) => fileHit(`f${i}.rs`, 2)), fileHit("body-only.rs", 5)],
        other: many(10, (i) => hit("task", `tsk${i}`)),
      },
    });
    const counts = (g: string) => out.filter((r) => "group" in r && r.group === g && r.kind !== "more").length;
    expect([counts("Pages"), counts("Files"), counts("Search")]).toEqual([5, 5, 8]);
    expect(out.some((r) => r.kind === "file" && r.path === "body-only.rs" && r.group === "Files")).toBe(false);
  });

  // Files is a list of names: what a file says is Search's to show.
  test("a Files row shows no snippet of the file's contents", () => {
    const out = buildQuickOpenResults({
      query: "x",
      pages,
      commands,
      hits: { ...none, files: [{ ...fileHit("x.rs", 1), snippet: "fn «x»()" }, { ...fileHit("notes.md", 5), snippet: "an «x» here" }] },
    });
    expect(out.flatMap((r) => (r.kind === "file" ? [[r.group, r.snippet]] : []))).toEqual([
      ["Files", ""],
      ["Search", "an «x» here"],
    ]);
  });

  // Search is every other kind and the files found only by their
  // contents, best first: a file found by name is Files', never Search's.
  test("Search holds the other kinds and the files found by their contents, by tier", () => {
    const out = buildQuickOpenResults({
      query: "x",
      pages,
      commands,
      hits: { ...none, files: [fileHit("x.rs", 1), fileHit("notes.md", 5)], other: [{ ...hit("task", "tsk1"), tier: 4 }, hit("knowledge", "k")] },
    });
    expect(out.map((r) => (r.kind === "file" ? r.path : r.kind === "hit" ? r.hit.uri : r.kind))).toEqual([
      "x.rs",
      keyedUri("oxplow/task", "tsk1"),
      knowledgeUri("oxwiki", "k"),
      "notes.md",
      "more",
    ]);
  });

  test("a command that can't run here is left out, and an empty group shows nothing", () => {
    const out = buildQuickOpenResults({
      query: "pull",
      pages,
      commands,
      hits: { ...none, commands: [commandHit("git.pull"), commandHit("not.offered")], other: [hit("task", "tsk1")] },
    });
    expect(shape(out)).toEqual(["Search:hit", "Search:more"]);
  });

  test("a page the launcher doesn't list is still a page hit", () => {
    const out = buildQuickOpenResults({ query: "x", pages, commands, hits: { ...none, pages: [pageHit("oxplow:oxplow/page?page=hidden")] } });
    expect(shape(out)).toEqual(["Pages:hit", "Search:more"]);
  });

  test("no hits at all: no rows, not even More results", () => {
    expect(buildQuickOpenResults({ query: "zzz", pages, commands, hits: none })).toEqual([]);
  });
});

describe("firstPick", () => {
  // Enter on a fresh query takes the best match, wherever its group is:
  // an exact file name beats a page that only holds the word.
  test("the row of the best tier, the first in group order on a tie", () => {
    const pages = [page("oxplow:oxplow/page?page=git", "Git")];
    const hits = (pageTier: number, fileTier: number) => ({
      pages: [{ ...hit("page", "x"), uri: "oxplow:oxplow/page?page=git", tier: pageTier }],
      commands: [],
      files: [{ ...hit("file", "git.rs"), tier: fileTier }],
      other: [],
    });
    expect(firstPick(buildQuickOpenResults({ query: "git.rs", pages, commands: [], hits: hits(3, 0) }))).toBe(1);
    expect(firstPick(buildQuickOpenResults({ query: "git", pages, commands: [], hits: hits(1, 1) }))).toBe(0);
    expect(firstPick([])).toBe(0);
  });
});

describe("buildLauncherTree", () => {
  const treePages = [
    page("tasks", "Tasks", "Work"),
    page("backlog", "Backlog", "Work"),
    page("files", "Files", "Code"),
    page("git", "Git", "Git"),
  ];
  const recentEntry = (id: string) => ({ id, label: id, ref: { id, kind: "file", payload: null } as PageDirectoryEntry["ref"] });

  test("collapsed by default — only category headers, in first-seen order", () => {
    const rows = buildLauncherTree([], treePages, null);
    expect(rows.map((r) => (r.kind === "category" ? r.category : `page:${r.entry.id}`))).toEqual([
      "Work",
      "Code",
      "Git",
    ]);
    expect(rows.every((r) => r.kind === "category" && !r.expanded)).toBe(true);
  });

  test("expanding a category reveals its pages beneath its header", () => {
    const rows = buildLauncherTree([], treePages, "Work");
    expect(rows.map((r) => (r.kind === "category" ? `${r.category}${r.expanded ? "▾" : "▸"}` : `· ${r.entry.id}`))).toEqual([
      "Work▾",
      "· tasks",
      "· backlog",
      "Code▸",
      "Git▸",
    ]);
  });

  test("Recent leads the tree when there are recent visits, open when it is the open section", () => {
    const recent = [recentEntry("recent:a"), recentEntry("recent:b")];
    const rows = buildLauncherTree(recent, treePages, "Recent");
    expect(rows.map((r) => (r.kind === "category" ? `${r.category}${r.expanded ? "▾" : "▸"}` : `· ${r.entry.id}`))).toEqual([
      "Recent▾",
      "· recent:a",
      "· recent:b",
      "Work▸",
      "Code▸",
      "Git▸",
    ]);
  });

  test("Recent header still shows (collapsed) when another section is open, hiding its rows", () => {
    const rows = buildLauncherTree([recentEntry("recent:a")], treePages, "Work");
    expect(rows[0]).toEqual({ kind: "category", category: "Recent", expanded: false });
    expect(rows.some((r) => r.kind === "page" && r.entry.id === "recent:a")).toBe(false);
  });

  test("no Recent header at all when there are no recent visits", () => {
    const rows = buildLauncherTree([], treePages, "Recent");
    expect(rows.some((r) => r.kind === "category" && r.category === "Recent")).toBe(false);
  });

  // One section open at a time: opening one closes the one that was open,
  // and opening the open one closes it.
  test("opening a section closes the others", () => {
    expect(toggleSection("Recent", "Work")).toBe("Work");
    const rows = buildLauncherTree([recentEntry("recent:a")], treePages, toggleSection("Recent", "Code"));
    expect(rows.filter((r) => r.kind === "category" && r.expanded).map((r) => (r.kind === "category" ? r.category : ""))).toEqual(["Code"]);
  });

  test("opening the open section closes it", () => {
    expect(toggleSection("Work", "Work")).toBeNull();
    expect(toggleSection(null, "Git")).toBe("Git");
  });
});

describe("nextSectionIndex", () => {
  const cmd = command("g.c", "C");
  const R = {
    cat: (c: string): LauncherNavRow => ({ kind: "category", category: c as PageCategory, expanded: false }),
    page: (id: string): LauncherNavRow => ({ kind: "page", entry: page(id, id) }),
    command: (): LauncherNavRow => ({ kind: "command", entry: cmd, group: "Actions", tier: 1 }),
    file: (p: string): LauncherNavRow => ({ kind: "file", path: p, snippet: "", group: "Files", tier: 1 }),
    hit: (id: string): LauncherNavRow => ({ kind: "hit", hit: hit("knowledge", id), group: "Search", tier: 1 }),
  };

  test("search mode: Tab jumps to the first row of the next group", () => {
    const g = (row: LauncherNavRow, group: string) => ({ ...row, group, tier: 1 }) as LauncherNavRow;
    const rows = [g(R.page("a"), "Pages"), g(R.page("b"), "Pages"), g(R.command(), "Actions"), g(R.file("x"), "Files"), g(R.hit("h1"), "Search"), g(R.file("y"), "Search")];
    expect(nextSectionIndex(rows, 0, 1)).toBe(2); // Pages → Actions
    expect(nextSectionIndex(rows, 2, 1)).toBe(3); // Actions → Files
    expect(nextSectionIndex(rows, 3, 1)).toBe(4); // Files → Search
    expect(nextSectionIndex(rows, 4, 1)).toBe(5); // no further group → clamp to last
    expect(nextSectionIndex(rows, 4, -1)).toBe(3); // back to Files
  });

  test("launcher mode: Tab hops category header to category header", () => {
    const rows = [R.cat("Work"), R.page("a"), R.page("b"), R.cat("Code"), R.page("c")];
    expect(nextSectionIndex(rows, 0, 1)).toBe(3); // Work header → Code header
    expect(nextSectionIndex(rows, 3, 1)).toBe(4); // no further category → clamp to last
    expect(nextSectionIndex(rows, 3, -1)).toBe(0); // back to Work header
  });
});

describe("buildRecentEntries", () => {
  test("prefixes ids to avoid directory collisions, falls back label→refId, rebuilds the ref", () => {
    const entries = buildRecentEntries([
      { refKind: "file", refId: "oxplow:oxplow/file?path=src/main.rs", label: "main.rs" },
      { refKind: "oxplow/knowledge", refId: "oxplow:oxplow/knowledge?id=architecture&store=oxwiki", label: "" },
    ]);
    expect(entries[0]!.id).toBe("recent:oxplow:oxplow/file?path=src/main.rs");
    expect(entries[0]!.label).toBe("main.rs");
    expect(entries[0]!.ref.id).toBe("oxplow:oxplow/file?path=src/main.rs");
    // Empty stored label falls back to the ref id.
    expect(entries[1]!.label).toBe("oxplow:oxplow/knowledge?id=architecture&store=oxwiki");
    expect(entries[1]!.ref.id).toBe("oxplow:oxplow/knowledge?id=architecture&store=oxwiki");
  });
});
