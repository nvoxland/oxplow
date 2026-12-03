import { expect, test } from "bun:test";

import type { MenuItem } from "../menu.js";
import { barActions, pageMenuItems } from "./pageMenuItems.js";

const ids = (items: MenuItem[]) => items.map((i) => (i.separator ? "—" : i.id));
const noop = () => {};

test("standard actions come first in their own order, then the custom ones sorted, then View as and the panels", () => {
  const items = pageMenuItems({
    actions: [
      { id: "save", label: "Save", run: noop, primary: true },
      { id: "new", label: "New", run: noop, prominent: true },
      { id: "refresh", label: "Refresh", run: noop, standard: true, icon: "refresh-cw" },
      { id: "zip", label: "zip it", run: noop },
      { id: "export", label: "Export", run: noop, busy: true },
      { id: "copy", label: "Copy", run: noop, standard: true },
      { id: "csv", label: "As CSV", run: noop, submenu: "Download" },
      { id: "json", label: "As JSON", run: noop, submenu: "Download" },
    ],
    context: { add: noop },
    commands: [
      { id: "tracker.sync", label: "Sync", run: noop },
      { id: "tracker.archive", label: "Archive", run: noop },
      { id: "dl.pdf", label: "As PDF", run: noop },
    ],
    openWith: { options: [{ name: "a/text", title: "Text" }, { name: "a/rich", title: "Formatted" }], current: "a/rich", pick: noop },
    backlinks: 2,
    outbound: 0,
    pin: { disabledReason: null },
    openPanel: noop,
  });
  // The primary and prominent actions stay buttons in the bar, never in the menu.
  expect(ids(items)).toEqual([
    "page-add-to-context",
    "action-refresh",
    "action-copy",
    "—",
    "ref-command-tracker.archive",
    "ref-command-dl.pdf",
    "page-submenu-Download",
    "action-export",
    "ref-command-tracker.sync",
    "action-zip",
    "—",
    "page-open-with",
    "—",
    "page-backlinks",
    "page-outbound",
    "page-pin",
  ]);
  const export_ = items.find((i) => i.id === "action-export")!;
  expect(export_.label).toBe("Export…");
  expect(export_.enabled).toBe(false);
  expect(items.find((i) => i.id === "action-refresh")!.icon).toBe("refresh-cw");
  // The commands about the page's resource sit at the top level, sorted
  // by label with the page's own actions: only a page action's explicit
  // `submenu` makes one.
  expect(items.find((i) => i.id === "page-submenu-Download")!.submenu!.map((i) => i.label)).toEqual(["As CSV", "As JSON"]);
  expect(items.find((i) => i.id === "page-backlinks")!.label).toBe("Backlinks (2)…");
  expect(items.find((i) => i.id === "page-outbound")!.enabled).toBe(false);
  const openWith = items.find((i) => i.id === "page-open-with")!;
  expect(openWith.submenu!.map((i) => [i.label, i.checked])).toEqual([
    ["Text", false],
    ["Formatted", true],
  ]);
});

test("the items run what they stand for", () => {
  const ran: string[] = [];
  const items = pageMenuItems({
    commands: [{ id: "x.y", label: "Y", run: () => ran.push("command") }],
    openWith: { options: [{ name: "a/b", title: "B" }, { name: "a/c", title: "C" }], current: "a/b", pick: (n) => ran.push(`pick:${n}`) },
    backlinks: 1,
    pin: {},
    openPanel: (p) => ran.push(`panel:${p}`),
  });
  const find = (id: string, list: MenuItem[] = items): MenuItem =>
    list.flatMap((i) => [i, ...(i.submenu ?? [])]).find((i) => i.id === id)!;
  for (const id of ["ref-command-x.y", "page-open-with-a/c", "page-backlinks", "page-pin"]) {
    void find(id).run?.();
  }
  expect(ran).toEqual(["command", "pick:a/c", "panel:backlinks", "panel:pin"]);
});

test("a page that offers nothing gets no menu, and View as needs two renderers", () => {
  expect(pageMenuItems({ openPanel: noop })).toEqual([]);
  expect(
    pageMenuItems({ openWith: { options: [{ name: "a/b", title: "B" }], current: "a/b", pick: noop }, openPanel: noop }),
  ).toEqual([]);
  expect(pageMenuItems({ actions: [{ id: "save", label: "Save", run: noop, primary: true }], openPanel: noop })).toEqual([]);
});

test("a pin the page can't make says why and doesn't open", () => {
  const [pin] = pageMenuItems({ pin: { disabledReason: "Run the query first" }, openPanel: noop });
  expect(pin.enabled).toBe(false);
  expect(pin.label).toBe("Pin to Dashboard… (Run the query first)");
});

test("the primary and prominent actions stay in the bar", () => {
  expect(
    barActions([
      { id: "a", label: "A", run: noop },
      { id: "b", label: "B", run: noop, primary: true },
      { id: "c", label: "C", run: noop, prominent: true },
      { id: "d", label: "D", run: noop, prominent: true },
    ]).map((a) => a.id),
  ).toEqual(["b", "c", "d"]);
});

// Add to Context is oxplow's own entry: the page goes in the
// thread's basket; with no thread selected it says why it can't.
test("Add to Context is disabled with a reason when no thread is selected", () => {
  const ran: string[] = [];
  const on = pageMenuItems({ context: { add: () => ran.push("add") }, openPanel: noop });
  expect(ids(on)).toEqual(["page-add-to-context"]);
  const item = on.find((i) => i.id === "page-add-to-context")!;
  expect(item.label).toBe("Add to Context");
  expect(item.icon).toBe("at-sign");
  item.run!();
  expect(ran).toEqual(["add"]);
  const off = pageMenuItems({ context: { add: noop, disabledReason: "Select a thread first" }, openPanel: noop });
  expect(off[0]).toMatchObject({ id: "page-add-to-context", enabled: false, label: "Add to Context (Select a thread first)" });
});

test("See also is a submenu of the page's links, right after the standard items, each opening its uri with the description as its hint", () => {
  const opened: string[] = [];
  const items = pageMenuItems({
    actions: [{ id: "about", label: "About this page", run: noop, standard: true }, { id: "zip", label: "Zip", run: noop }],
    seeAlso: {
      links: [
        { title: "Collectors", uri: "oxplow:oxplow/page?page=collectors", description: "Every collector." },
        { title: "Extension", uri: "oxplow:oxplow/extension?name=a", description: null },
      ],
      open: (uri) => opened.push(uri),
    },
    openPanel: noop,
  });
  expect(ids(items)).toEqual(["action-about", "page-see-also", "—", "action-zip"]);
  const see = items.find((i) => i.id === "page-see-also")!;
  expect(see.label).toBe("See also");
  expect(see.submenu!.map((i) => [i.label, i.hint])).toEqual([["Collectors", "Every collector."], ["Extension", undefined]]);
  void see.submenu![1]!.run!();
  expect(opened).toEqual(["oxplow:oxplow/extension?name=a"]);
});

test("a page with no see-also links has no See also submenu", () => {
  const none = pageMenuItems({ actions: [{ id: "about", label: "About this page", run: noop, standard: true }], seeAlso: { links: [], open: noop }, openPanel: noop });
  expect(ids(none)).toEqual(["action-about"]);
  expect(ids(pageMenuItems({ actions: [{ id: "about", label: "About this page", run: noop, standard: true }], openPanel: noop }))).toEqual(["action-about"]);
});

test("a file's or a web page's Open In ▸ is with oxplow's own, after See also", () => {
  const openIn: MenuItem = { id: "open-in", label: "Open In", enabled: true, submenu: [{ id: "x", label: "Terminal", enabled: true }] };
  const items = pageMenuItems({
    actions: [{ id: "refresh", label: "Refresh", run: noop, standard: true }],
    context: { add: noop },
    seeAlso: { links: [{ title: "Doc", uri: "oxplow:oxplow/page?page=doc" }], open: noop },
    openIn,
    openPanel: noop,
  });
  expect(ids(items).slice(0, 4)).toEqual(["page-add-to-context", "action-refresh", "page-see-also", "open-in"]);
});

test("a file's Open in Files sits between its Open In ▸ and its Git ▸", () => {
  const openIn: MenuItem = { id: "open-in", label: "Open In", enabled: true, submenu: [] };
  const files: MenuItem = { id: "open-in-files", label: "Open in Files", enabled: true };
  const git: MenuItem = { id: "git", label: "Git", enabled: true, submenu: [] };
  const items = pageMenuItems({ context: { add: noop }, openIn, files, git, openPanel: noop });
  const got = ids(items);
  expect(got.slice(got.indexOf("open-in"), got.indexOf("open-in") + 3)).toEqual(["open-in", "open-in-files", "git"]);
});
