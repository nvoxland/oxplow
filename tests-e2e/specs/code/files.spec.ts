import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import { expect, test } from "../../support/fixtures.js";
import { open, shown } from "../../support/ui.js";

// Which file New File… makes is the foundation's fixture's; that the app
// opens it in the Editor (the command's open_after) is only seen here.
test("New File… from a file's menu opens the new file in the Editor", async ({ page, daemon }) => {
  writeFileSync(join(daemon.project, "emu.txt"), "emu\n");
  await open(page, daemon, "oxplow:oxplow/page?page=files");
  // A tree row has no ☰: a right-click on the file's name is the row's
  // whole menu (the name's Open items, then the page's file actions).
  await shown(page).getByTestId("page-file").getByRole("button", { name: "emu.txt" }).filter({ visible: true }).click({ button: "right" });
  await page.getByTestId("menu-item-viz-action-new-file").click();
  const field = page.getByTestId("viz-action-form-fields-path");
  await field.fill("kiwi.txt");
  await field.press("Enter");
  await expect(page.locator(".monaco-editor").first()).toBeVisible();
});

// A folder opens in place: its children are read when it opens, nested
// under it, and the page keeps no `..` row.
test("a folder on the Files page opens in place and lists its children", async ({ page, daemon }) => {
  mkdirSync(join(daemon.project, "sub"));
  writeFileSync(join(daemon.project, "sub", "inner.txt"), "inner\n");
  await open(page, daemon, "oxplow:oxplow/page?page=files");
  await expect(shown(page).getByTestId("page-file").getByRole("button", { name: "inner.txt" })).toHaveCount(0);
  await page
    .locator('[data-testid="viz-tree-row"]:visible')
    .filter({ hasText: "sub" })
    .getByRole("button", { name: "Expand" })
    .click();
  await expect(shown(page).getByTestId("page-file").getByRole("button", { name: "inner.txt" }).filter({ visible: true })).toBeVisible();
  await expect(shown(page).getByTestId("page-file").getByRole("button", { name: "..", exact: true })).toHaveCount(0);
});

// Open In ▸ Files from another page: the Files page opens with the file's
// folders open, its row marked and in view.
test("Open In ▸ Files from a file's page opens the tree at the file, marked", async ({ page, daemon }) => {
  mkdirSync(join(daemon.project, "deep", "er"), { recursive: true });
  writeFileSync(join(daemon.project, "deep", "er", "leaf.txt"), "leaf\n");
  writeFileSync(join(daemon.project, "deep", "other.txt"), "other\n");
  await open(page, daemon, "oxplow:oxplow/file?path=deep/er/leaf.txt");
  await shown(page).getByTestId("page-nav-menu").click();
  await page.getByTestId("menu-item-open-in").click();
  await page.getByTestId("menu-item-open-in-files").click();
  // The rail's Git panel is a tree too, and lists the untracked files: the
  // rows are the Files page's own.
  const rows = shown(page).locator('[data-testid="viz-tree-row"]:visible');
  const marked = shown(page).locator('[data-testid="viz-tree-row"][data-reveal="true"]:visible');
  await expect(marked).toHaveCount(1);
  await expect(marked).toContainText("leaf.txt");
  await expect(marked).toHaveClass(/ox-selected/);
  await expect(marked).toBeInViewport();
  // Its folders opened; a sibling of a folder above it shows, unmarked.
  await expect(rows.filter({ hasText: "other.txt" })).toHaveCount(1);
});
