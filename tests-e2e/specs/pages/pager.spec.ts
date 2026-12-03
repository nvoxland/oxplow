import { installExtension } from "../../support/pages.js";
import { expect, test } from "../../support/fixtures.js";
import { open, shown } from "../../support/ui.js";

// A `pager` under a long result: its links set the page's `type: page`
// param, which the loader reads as `:page_limit` / `:page_offset`; each
// page is an entry of its own, so Back returns to the page before.

const quoll = `title: Paged Quolls
category: Data
params:
- { name: page, type: page, size: 3 }
loaders:
  rows:
    sql: |
      WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 8)
      SELECT 'Quoll ' || i AS name FROM n ORDER BY i LIMIT :page_limit OFFSET :page_offset
  count:
    sql: SELECT 8 AS total
view:
  stack:
  - { id: rows, title: Quolls, from: rows, viz: table }
  - { id: pages, title: Pages, hide_title: true, from: count, viz: pager, pager: { param: page, total: total } }
`;

test("the pager moves through the pages and Back returns to the one before", async ({ page, daemon }) => {
  await installExtension(daemon, "e2e-pager", { files: { "pages/quoll.yaml": quoll } });
  await open(page, daemon, "oxplow:oxplow/page?page=e2e_pager/quoll");
  const file = shown(page).getByTestId("page-file");
  await expect(file).toContainText("Quoll 1");
  await expect(file).not.toContainText("Quoll 4");
  const pager = shown(page).getByTestId("viz-pager");
  await expect(pager.getByTestId("viz-pager-page-1")).toHaveAttribute("aria-current", "page");
  await expect(pager.getByTestId("viz-pager-back")).toBeDisabled();

  await pager.getByTestId("viz-pager-page-3").click();
  await expect(file).toContainText("Quoll 7");
  await expect(file).not.toContainText("Quoll 1");
  await expect(pager.getByTestId("viz-pager-next")).toBeDisabled();

  await pager.getByTestId("viz-pager-back").click();
  await expect(file).toContainText("Quoll 4");

  await page.getByTestId("page-nav-back").filter({ visible: true }).click();
  await expect(file).toContainText("Quoll 7");
});
