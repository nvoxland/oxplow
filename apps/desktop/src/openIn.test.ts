import { expect, test } from "bun:test";

import type { MenuItem } from "./menu.js";
import { linkRefOf, localTarget, openInMenu, setOpenInHost, withLinkOffers, type OpenInEnv } from "./openIn.js";

// Open In ▸ is one submenu for any path or URL the window recognizes:
// the OS file manager, the default app, a terminal there, the browser —
// those that apply to the target and to this window.

function env(over: Partial<OpenInEnv> = {}): { env: OpenInEnv; did: string[] } {
  const did: string[] = [];
  return {
    did,
    env: {
      platform: "mac",
      filesLocal: true,
      reveal: async (p) => void did.push(`reveal:${p}`),
      openPath: async (p) => void did.push(`open:${p}`),
      openBrowser: async (u) => void did.push(`browser:${u}`),
      openTerminalAt: (d) => did.push(`terminal:${d}`),
      ...over,
    },
  };
}

const labels = (item: MenuItem | null) => item?.submenu?.map((i) => i.label) ?? null;
const pick = (item: MenuItem | null, label: string) => item!.submenu!.find((i) => i.label === label)!;

test("a local file: the file manager, its default app, a terminal in its folder", async () => {
  const { env: e, did } = env();
  const menu = openInMenu({ kind: "file", path: "/w/src/a.ts" }, e);
  expect(menu?.label).toBe("Open In");
  expect(labels(menu)).toEqual(["Reveal in Finder", "Default App", "Terminal"]);
  pick(menu, "Reveal in Finder").run!();
  pick(menu, "Default App").run!();
  pick(menu, "Terminal").run!();
  await Promise.resolve();
  expect(did).toEqual(["reveal:/w/src/a.ts", "open:/w/src/a.ts", "terminal:/w/src"]);
});

test("a local directory: the file manager and a terminal there", () => {
  const { env: e, did } = env({ platform: "windows" });
  const menu = openInMenu({ kind: "dir", path: "/w/src" }, e);
  expect(labels(menu)).toEqual(["Show in Explorer", "Terminal"]);
  pick(menu, "Terminal").run!();
  expect(did).toEqual(["terminal:/w/src"]);
});

test("files on another machine get only the terminal; with no terminal, no menu", () => {
  expect(labels(openInMenu({ kind: "file", path: "/w/a.ts" }, env({ filesLocal: false }).env))).toEqual(["Terminal"]);
  expect(openInMenu({ kind: "file", path: "/w/a.ts" }, env({ filesLocal: false, openTerminalAt: null }).env)).toBeNull();
});

test("a web link: the browser", async () => {
  const { env: e, did } = env();
  const menu = openInMenu({ kind: "url", url: "https://example.com/x" }, e);
  expect(labels(menu)).toEqual(["Browser"]);
  pick(menu, "Browser").run!();
  await Promise.resolve();
  expect(did).toEqual(["browser:https://example.com/x"]);
});

test("an extension's items join after oxplow's", () => {
  const extra: MenuItem[] = [{ id: "x", label: "Jupyter", enabled: true, run: () => {} }];
  expect(labels(openInMenu({ kind: "file", path: "/w/n.ipynb" }, env().env, extra))).toEqual([
    "Reveal in Finder",
    "Default App",
    "Terminal",
    "Jupyter",
  ]);
  expect(labels(openInMenu({ kind: "file", path: "/w/n.ipynb" }, env({ filesLocal: false, openTerminalAt: null }).env, extra))).toEqual(["Jupyter"]);
});

test("a working-copy file URI on the local filesystem is a local path; another revision or filesystem is not", () => {
  expect(localTarget("oxplow:oxplow/file?path=src%2Fa.ts", "/w")).toEqual({ kind: "file", path: "/w/src/a.ts" });
  expect(localTarget("oxplow:oxplow/dir?path=src", "/w/")).toEqual({ kind: "dir", path: "/w/src" });
  expect(localTarget("oxplow:oxplow/dir?path=", "/w")).toEqual({ kind: "dir", path: "/w" });
  expect(localTarget("oxplow:oxplow/file?path=a.ts&rev=working", "/w")).toEqual({ kind: "file", path: "/w/a.ts" });
  expect(localTarget("oxplow:oxplow/file?path=a.ts&rev=git%3AHEAD", "/w")).toBeNull();
  expect(localTarget("oxplow:oxplow/file?path=a.ts&filesystem=oxplow%3As3", "/w")).toBeNull();
  expect(localTarget("oxplow:oxplow/task?provider=p&id=1", "/w")).toBeNull();
  expect(localTarget("https://example.com", "/w")).toEqual({ kind: "url", url: "https://example.com" });
  expect(localTarget("oxplow:oxplow/file?path=a.ts", null)).toBeNull();
});

// An extension's command about the link joins Open In ▸ when its
// `ui.group` is "Open In"; its other commands keep their own groups.
test("a link's Open In group joins the submenu; other groups stay their own", async () => {
  const { env: e } = env({ filesLocal: false, openTerminalAt: null });
  const entry = (id: string, group: string) => ({ id, group, label: id, run: () => {}, searchKey: id });
  const own = openInMenu({ kind: "url", url: "https://github.com/a/b/pull/1" }, e)!;
  const got = await withLinkOffers([own, { id: "copy", label: "Copy link", enabled: true }], "https://github.com/a/b/pull/1", async () => [
    entry("Review Tool", "Open In"),
    entry("Copy as Markdown", "GitHub"),
  ]);
  expect(got.map((i) => (i.separator ? "—" : i.label))).toEqual(["Open In", "Copy link", "—", "GitHub"]);
  expect(labels(got[0]!)).toEqual(["Browser", "Review Tool"]);
});

test("with no Open In of its own, an extension's Open In command makes one", async () => {
  const entry = { id: "x", group: "Open In", label: "Jupyter", run: () => {}, searchKey: "x" };
  const got = await withLinkOffers([{ id: "copy", label: "Copy path", enabled: true }], "oxplow:oxplow/file?path=a.ipynb", async () => [entry]);
  expect(got.map((i) => i.label)).toEqual(["Copy path", "Open In"]);
  expect(labels(got[1]!)).toEqual(["Jupyter"]);
});

test("a path inside the worktree is asked about as its file or directory URI; one outside is not", () => {
  setOpenInHost({ worktree: "/w", openTerminalAt: () => {} });
  try {
    expect(linkRefOf({ kind: "file", path: "/w/src/a.ts" })).toBe("oxplow:oxplow/file?path=src/a.ts");
    expect(linkRefOf({ kind: "dir", path: "/w" })).toBe("oxplow:oxplow/dir?path=");
    expect(linkRefOf({ kind: "file", path: "/tmp/a.ts" })).toBeNull();
    expect(linkRefOf({ kind: "url", url: "https://x.io" })).toBe("https://x.io");
  } finally {
    setOpenInHost(null);
  }
});

test("an extension's Git commands join its Git ▸, its Open In ones Open In ▸", async () => {
  const entry = (id: string, group: string) => ({ id, group, label: id, run: () => {}, searchKey: id });
  const got = await withLinkOffers([{ id: "copy", label: "Copy path", enabled: true }], "https://x.io", async () => [
    entry("Blame in Tool", "Git"),
    entry("Tool", "Open In"),
    entry("Other", "Acme"),
  ]);
  expect(got.map((i) => (i.separator ? "—" : i.label))).toEqual(["Copy path", "Open In", "Git", "—", "Acme"]);
});

// Open In ▸ Files: a working-copy file or folder's menu opens the Files page
// at it (its folders opened, it marked), first in Open In ▸. None for a file
// at a revision or on another filesystem, and none on the Files tree's
// own rows (`inFiles`).
test("a working-copy file's Open In ▸ starts with Files, opening the Files page at it", async () => {
  const opened: string[] = [];
  setOpenInHost({ worktree: "/w", openInApp: () => {}, openTerminalAt: () => {}, openRef: (r) => opened.push(r) });
  try {
    const reveal: MenuItem = { id: "open-in.reveal", label: "Finder", enabled: true };
    const own: MenuItem = { id: "open-in", label: "Open In", enabled: true, submenu: [reveal] };
    const copy: MenuItem = { id: "copy-link", label: "Copy link", enabled: true };
    const sub = (items: MenuItem[]) => items.find((i) => i.id === "open-in")?.submenu?.map((i) => i.id);
    const got = await withLinkOffers([own, copy], "oxplow:oxplow/file?path=src/sub/a.ts", async () => []);
    expect(got.map((i) => i.id)).toEqual(["open-in", "copy-link"]);
    expect(sub(got)).toEqual(["open-in-files", "open-in.reveal"]);
    const files = got[0]!.submenu![0]!;
    expect(files.label).toBe("Files");
    files.run!();
    expect(opened).toEqual(["oxplow:oxplow/page?page=files&reveal=src/sub/a.ts"]);
    const dir = await withLinkOffers([own], "oxplow:oxplow/dir?path=src/sub", async () => []);
    expect(sub(dir)).toEqual(["open-in-files", "open-in.reveal"]);
    // A menu with no Open In ▸ of its own (files elsewhere) gets one for Files.
    const remote = await withLinkOffers([copy], "oxplow:oxplow/file?path=a.ts", async () => []);
    expect(remote.map((i) => i.id)).toEqual(["copy-link", "open-in"]);
    expect(sub(remote)).toEqual(["open-in-files"]);
    for (const ref of ["oxplow:oxplow/file?path=a.ts&rev=git%3AHEAD", "oxplow:oxplow/file?path=a.ts&filesystem=scratch", "https://x.io", "oxplow:oxplow/task?id=tsk1"]) {
      expect(sub(await withLinkOffers([own], ref, async () => []))).toEqual(["open-in.reveal"]);
    }
    const inFiles = await withLinkOffers([own], "oxplow:oxplow/file?path=a.ts", async () => [], { inFiles: true });
    expect(sub(inFiles)).toEqual(["open-in.reveal"]);
  } finally {
    setOpenInHost(null);
  }
});
