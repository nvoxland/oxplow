import { installExtension } from "../../support/pages.js";
import { expect, test } from "../../support/fixtures.js";
import { open, shown } from "../../support/ui.js";

const spec = `title: Hierarchy Quoll
category: Data
loaders:
  files:
    sql: |
      SELECT 'src/viz/a.ts' AS p, 30 AS n, 9 AS c UNION ALL SELECT 'src/viz/b.ts', 10, 1
      UNION ALL SELECT 'src/app.ts', 20, 5 UNION ALL SELECT 'docs/x.md', 5, 0
  time:
    sql: |
      SELECT 't' AS id, NULL AS up, 'turn' AS l, 100 AS ms UNION ALL SELECT 'a', 't', 'Read', 60
      UNION ALL SELECT 'b', 't', 'Edit', 40
view:
  stack:
  - { id: map, title: Map, viz: treemap, from: files, hierarchy: { path: p, size: n, color: c } }
  - { id: flame, title: Flame, viz: flame, from: time, hierarchy: { id: id, parent: up, label: l, size: ms } }
`;

test("a treemap drills into a folder and back out, and a flame graph zooms into a node", async ({ page, daemon }) => {
  await installExtension(daemon, "e2e-hierarchy", { files: { "pages/quoll.yaml": spec } });
  await open(page, daemon, "oxplow:oxplow/page?page=e2e_hierarchy/quoll");
  const host = shown(page).getByTestId("page-host");
  const map = host.locator('[data-node="map"]');
  // A tile's drawn label (its hover names its whole path).
  const label = (text: string) => map.locator('[data-testid="viz-treemap-tile"] text', { hasText: new RegExp(`^${text}$`) });
  await expect(label("docs")).toHaveCount(1);
  // A folder's own strip is its header; its children cover the rest.
  await map.getByTestId("viz-treemap-tile").filter({ has: page.locator("text", { hasText: /^src$/ }) }).click({ position: { x: 12, y: 6 } });
  await expect(map.getByTestId("viz-hierarchy-crumbs")).toContainText("src");
  await expect(label("docs")).toHaveCount(0);
  await map.getByRole("button", { name: "All" }).click();
  await expect(label("docs")).toHaveCount(1);

  const flame = host.locator('[data-node="flame"]');
  await expect(flame.getByTestId("viz-flame-bar")).toHaveCount(3);
  await flame.getByTestId("viz-flame-bar").filter({ has: page.locator("text", { hasText: /^turn$/ }) }).click();
  await expect(flame.getByTestId("viz-hierarchy-crumbs")).toContainText("turn");
});
