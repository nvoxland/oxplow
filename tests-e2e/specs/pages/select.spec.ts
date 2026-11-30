import { installExtension } from "../../support/pages.js";
import { expect, test } from "../../support/fixtures.js";
import { open, shown, reload } from "../../support/ui.js";

const spec = `title: Select Marsupial
category: Data
params:
- name: animal
  label: Animal
loaders:
  animals:
    sql: SELECT 'quokka' AS id, 'Quokka' AS name UNION ALL SELECT 'numbat', 'Numbat' ORDER BY 1 DESC
  facts:
    sql: SELECT 'Fact about ' || :animal AS fact WHERE :animal IS NOT NULL
view:
  stack:
  - id: animals
    title: Animals
    viz: table
    from: animals
    columns:
    - { key: id, label: Id, select: animal }
    - { key: name, label: Name }
  - id: facts
    title: Facts
    viz: table
    from: facts
    columns: [{ key: fact, label: Fact }]
`;

test("a row click writes the page's param and a section that reads it fills", async ({ page, daemon }) => {
  await installExtension(daemon, "e2e-select", { files: { "pages/marsupial.yaml": spec } });
  await open(page, daemon, "oxplow:oxplow/page?page=e2e_select/marsupial");
  const host = shown(page).getByTestId("page-host");
  const animals = host.locator('[data-node="animals"]');
  const facts = host.locator('[data-node="facts"]');
  await expect(animals).toContainText("Numbat");
  // Nothing is picked: the section stays, with nothing in it yet.
  await expect(facts.getByTestId("viz-empty")).toContainText("No rows");
  // A selection is never an input in the rail.
  await expect(host.getByTestId("page-rail").getByTestId("page-param-animal")).toHaveCount(0);

  const row = animals.getByTestId("viz-row-1");
  await row.click();
  await expect(row).toHaveAttribute("aria-selected", "true");
  await expect(facts).toContainText("Fact about numbat");
  // The pick is in the tab's address, so a reload keeps it.
  await expect(shown(page)).toHaveAttribute("data-testid", /animal=numbat/);
  await reload(page);
  await expect(facts).toContainText("Fact about numbat");

  // Another row replaces the pick.
  await animals.getByTestId("viz-row-0").click();
  await expect(facts).toContainText("Fact about quokka");
  await expect(facts).not.toContainText("Fact about numbat");
});

const charted = `title: Select Chart
category: Data
params:
- name: day
- name: span
  type: date_range
  role: filter
loaders:
  days:
    sql: |
      SELECT '2026-11-0' || n AS day, '2026-11-0' || n || 'T00:00:00Z' AS at, n * 2 AS visits
      FROM (SELECT 1 AS n UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4)
  picked:
    sql: SELECT 'Visits on ' || :day AS fact WHERE :day IS NOT NULL
  spanned:
    sql: SELECT 'From ' || :span_from AS fact WHERE :span_from IS NOT NULL
view:
  stack:
  - id: bars
    title: Visits
    viz: bar
    from: days
    chart: { x: day, y: visits }
    columns: [{ key: day, select: day }]
  - id: trend
    title: Trend
    viz: line
    from: days
    chart: { x: at, y: visits, select_range: span }
  - id: picked
    title: Picked
    viz: table
    from: picked
    columns: [{ key: fact, label: Fact }]
  - id: spanned
    title: Spanned
    viz: table
    from: spanned
    columns: [{ key: fact, label: Fact }]
`;

test("a chart mark picks its row, and a drag across a line sets its range", async ({ page, daemon }) => {
  await installExtension(daemon, "e2e-select-chart", { files: { "pages/chart.yaml": charted } });
  await open(page, daemon, "oxplow:oxplow/page?page=e2e_select_chart/chart");
  const host = shown(page).getByTestId("page-host");
  const bars = host.locator('[data-node="bars"]').getByTestId("viz-bar-mark");
  await expect(bars).toHaveCount(4);
  await bars.nth(2).click();
  await expect(bars.nth(2)).toHaveAttribute("aria-selected", "true");
  await expect(host.locator('[data-node="picked"]')).toContainText("Visits on 2026-11-03");

  const svg = host.locator('[data-node="trend"]').getByTestId("viz-line").locator("svg").first();
  await svg.scrollIntoViewIfNeeded();
  const box = (await svg.boundingBox())!;
  const y = box.y + box.height / 2;
  await page.mouse.move(box.x + box.width * 0.3, y);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width * 0.7, y, { steps: 5 });
  await page.mouse.up();
  await expect(host.locator('[data-node="spanned"]')).toContainText("From 2026-11-0");
  await expect(host.locator('[data-node="trend"]').getByTestId("trend-range")).toHaveCount(1);
});
