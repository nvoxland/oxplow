// @desktop-only: the title bar of a taken-over window
// A browser keeps one window per project: a second tab of the same browser
// asks before it takes the project over, saying what unsaved edits that
// loses; the first then says so, and Use it here takes it back.
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import { expect, test } from "../../support/fixtures.js";
import { load, open, shown, windowReady } from "../../support/ui.js";

test("a second tab of the same browser asks first, takes over, and Use it here takes it back", async ({ page }) => {
  await load(page);
  await expect(page.getByTestId("replaced-screen")).toBeHidden();

  // The same browser context: the same device. It asks, and nothing moves.
  const other = await page.context().newPage();
  await other.goto("/");
  await expect(other.getByTestId("take-over-screen")).toContainText("open in another tab");
  await expect(other.getByTestId("take-over-unsaved")).toHaveCount(0);
  await expect(page.getByTestId("title-bar")).toBeVisible();
  await expect(page.getByTestId("replaced-screen")).toBeHidden();

  await other.getByTestId("take-over-use-here").click();
  await windowReady(other);
  await expect(page.getByTestId("replaced-screen")).toContainText("open in another tab");
  await expect(other.getByTestId("title-bar")).toBeVisible();

  // Use it here loads the first again; nothing is lost there, so it takes
  // the project back without another question.
  await page.getByTestId("replaced-use-here").click();
  await expect(other.getByTestId("replaced-screen")).toBeVisible();
  await expect(page.getByTestId("title-bar")).toBeVisible();
  await expect(page.getByTestId("replaced-screen")).toBeHidden();
  await other.close();
});

test("a second tab says how many files have unsaved edits in the first, which still saves them", async ({ page, daemon }) => {
  writeFileSync(join(daemon.project, "emu.txt"), "emu\n");
  await load(page);
  await open(page, daemon, "oxplow:oxplow/file?path=emu.txt");
  const editor = shown(page).getByTestId("viz-editor").locator(".monaco-editor").first();
  await expect(editor).toContainText("emu");
  await editor.locator(".view-line").first().click();
  await page.keyboard.press("Home");
  await page.keyboard.type("kiwi ");
  await expect(editor).toContainText("kiwi emu");

  const other = await page.context().newPage();
  await other.goto("/");
  await expect(other.getByTestId("take-over-unsaved")).toContainText("1 file has unsaved edits");

  // Not taken over: the first still edits and saves.
  await other.close();
  await page.keyboard.press("ControlOrMeta+s");
  await expect.poll(() => readFileSync(join(daemon.project, "emu.txt"), "utf8")).toBe("kiwi emu\n");
});
