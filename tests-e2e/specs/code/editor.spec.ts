import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import { installExtension } from "../../support/pages.js";
import { run } from "../../support/daemon.js";
import { expect, test } from "../../support/fixtures.js";
import { open, shown, load, closeTab, tabDirty, tabOf } from "../../support/ui.js";

// The editor is oxplow-foundation's page over the `editor` viz: a file of
// the working tree, its unsaved edits marked on its tab (●), saved with
// Ctrl/Cmd+S through `oxplow.file.save`, and a dirty tab closed with Undo.

const TAB = "oxplow:oxplow/file?path=emu.txt";

// A page of the suite's own that links to the file, as any list does.
const list = `title: List Emu
category: Data
loaders:
  files:
    sql: SELECT 'emu.txt' AS name, 'oxplow:oxplow/file?path=emu.txt' AS target
view:
  from: files
  viz: table
  columns:
  - key: name
    label: Name
    link: { kind: page, from: target }
`;

async function openEmu(page: import("@playwright/test").Page, daemon: Parameters<typeof installExtension>[0]) {
  await installExtension(daemon, "e2e-emu", { files: { "pages/emu.yaml": list } });
  await open(page, daemon, "oxplow:oxplow/page?page=e2e_emu/emu");
  await shown(page).getByTestId("page-file").getByRole("button", { name: "emu.txt" }).filter({ visible: true }).first().click();
  const editor = shown(page).getByTestId("viz-editor").locator(".monaco-editor").first();
  await expect(editor).toBeVisible();
  await expect(editor).toContainText("emu");
  return editor;
}

test("typing marks the tab dirty; Ctrl/Cmd+S writes the file and clears it", async ({ page, daemon }) => {
  writeFileSync(join(daemon.project, "emu.txt"), "emu\n");
  await load(page);
  const editor = await openEmu(page, daemon);
  // The caret at the start of the first line.
  await editor.locator(".view-line").first().click();
  await page.keyboard.press("Home");
  await page.keyboard.type("kiwi ");
  await expect(tabDirty(page, TAB)).toBeVisible();
  await page.keyboard.press("ControlOrMeta+s");
  await expect(tabDirty(page, TAB)).not.toBeVisible();
  expect(readFileSync(join(daemon.project, "emu.txt"), "utf8")).toBe("kiwi emu\n");
});

test("closing a dirty tab offers Undo, which brings the tab and its draft back", async ({ page, daemon }) => {
  writeFileSync(join(daemon.project, "emu.txt"), "emu\n");
  await load(page);
  const editor = await openEmu(page, daemon);
  // The caret at the start of the first line.
  await editor.locator(".view-line").first().click();
  await page.keyboard.press("Home");
  await page.keyboard.type("owl ");
  await expect(tabDirty(page, TAB)).toBeVisible();
  await closeTab(page, TAB);
  await expect(tabOf(page, TAB)).not.toBeVisible();
  await page.getByTestId("undo-toast-undo").click();
  await expect(tabDirty(page, TAB)).toBeVisible();
  await expect(shown(page).getByTestId("viz-editor").locator(".monaco-editor").first()).toContainText("owl emu");
  expect(readFileSync(join(daemon.project, "emu.txt"), "utf8")).toBe("emu\n");
});

// Monaco gets another model for the moved file, and the tab another page.
test("a file renamed under unsaved edits keeps its tab and the edits", async ({ page, daemon }) => {
  writeFileSync(join(daemon.project, "emu.txt"), "emu\n");
  await load(page);
  const editor = await openEmu(page, daemon);
  await editor.locator(".view-line").first().click();
  await page.keyboard.press("Home");
  await page.keyboard.type("ibis ");
  await expect(tabDirty(page, TAB)).toBeVisible();
  await run(daemon, "oxplow.file.rename", { stream: "str1", from: "emu.txt", to: "rhea.txt" });
  const moved = "oxplow:oxplow/file?path=rhea.txt";
  await expect(tabDirty(page, moved)).toBeVisible();
  await expect(tabOf(page, TAB)).not.toBeVisible();
  const now = shown(page).getByTestId("viz-editor").locator(".monaco-editor").first();
  await expect(now).toContainText("ibis emu");
  await now.locator(".view-line").first().click();
  await page.keyboard.press("ControlOrMeta+s");
  await expect(tabDirty(page, moved)).not.toBeVisible();
  expect(readFileSync(join(daemon.project, "rhea.txt"), "utf8")).toBe("ibis emu\n");
});

// Latin-1 "café", and a UTF-8 file that starts with a byte order mark.
test("a file that isn't UTF-8 can't be typed into, and a byte order mark outlives a save", async ({ page, daemon }) => {
  const file = join(daemon.project, "emu.txt");
  const latin1 = Buffer.from([0x65, 0x6d, 0x75, 0x20, 0xe9, 0x0a]);
  writeFileSync(file, latin1);
  await load(page);
  const editor = await openEmu(page, daemon);
  await editor.locator(".view-line").first().click();
  await page.keyboard.type("x");
  await expect(editor).toContainText("This file can't be edited");
  await expect(tabDirty(page, TAB)).not.toBeVisible();
  expect(readFileSync(file)).toEqual(latin1);

  writeFileSync(file, "﻿emu\n");
  await expect(editor).not.toContainText("�");
  await editor.locator(".view-line").first().click();
  await page.keyboard.press("End");
  await page.keyboard.type("s");
  await expect(tabDirty(page, TAB)).toBeVisible();
  await page.keyboard.press("ControlOrMeta+s");
  await expect(tabDirty(page, TAB)).not.toBeVisible();
  expect(readFileSync(file, "utf8")).toBe("﻿emus\n");
});
