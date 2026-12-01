import { installExtension } from "../../support/pages.js";
import { expect, test } from "../../support/fixtures.js";
import { open, shown } from "../../support/ui.js";

const spec = `title: Graph Numbat
params:
- { name: node, role: view }
loaders:
  edges:
    sql: |
      SELECT 'app' AS s, 'db' AS t UNION ALL SELECT 'app', 'domain'
      UNION ALL SELECT 'db', 'domain' UNION ALL SELECT 'cli', 'app'
  picked:
    sql: SELECT 'Picked ' || :node AS fact WHERE :node IS NOT NULL
view:
  stack:
  - { id: map, title: Map, viz: graph, from: edges, graph: { source: s, target: t, select: node } }
  - { id: picked, title: Picked, viz: table, from: picked, columns: [{ key: fact, label: Fact }] }
`;

test("a graph lays out its nodes, and a node click focuses it and sets its param", async ({ page, daemon }) => {
  await installExtension(daemon, "e2e-graph", { files: { "pages/numbat.yaml": spec } });
  await open(page, daemon, "oxplow:oxplow/page?page=e2e_graph/numbat");
  const host = shown(page).getByTestId("page-host");
  const map = host.locator('[data-node="map"]');
  await expect(map.getByTestId("viz-graph-node")).toHaveCount(4);
  await map.locator('[data-testid="viz-graph-node"][data-node="db"]').click();
  await expect(host.locator('[data-node="picked"]')).toContainText("Picked db");
  await expect(map.locator('[data-testid="viz-graph-node"][data-node="cli"]')).toHaveAttribute("data-dim", "true");
  await map.getByRole("button", { name: "Show all" }).click();
  await expect(map.locator('[data-testid="viz-graph-node"][data-node="cli"]')).not.toHaveAttribute("data-dim", "true");
});
