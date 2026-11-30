import { installExtension } from "../../support/pages.js";
import { expect, test } from "../../support/fixtures.js";
import { open, shown } from "../../support/ui.js";

const spec = `title: Spans Wombat
category: Data
params:
- name: picked
loaders:
  spans:
    sql: |
      SELECT 't1' AS id, NULL AS up, 'agent' AS lane, '2026-11-01T10:00:00Z' AS s, '2026-11-01T10:10:00Z' AS e, 'Turn one' AS l
      UNION ALL SELECT 'c1', 't1', 'agent', '2026-11-01T10:01:00Z', '2026-11-01T10:02:00Z', 'Read'
      UNION ALL SELECT 'c2', 't1', 'agent', '2026-11-01T10:05:00Z', NULL, 'Moment'
      UNION ALL SELECT 'x1', NULL, 'tests', '2026-11-01T10:06:00Z', '2026-11-01T10:08:00Z', 'cargo test'
  facts:
    sql: SELECT 'Picked ' || :picked AS fact WHERE :picked IS NOT NULL
view:
  stack:
  - id: spans
    title: Spans
    viz: spans
    from: spans
    spans: { id: id, parent: up, lane: lane, start: s, end: e, label: l }
    columns: [{ key: id, select: picked }]
  - id: facts
    title: Facts
    viz: table
    from: facts
    columns: [{ key: fact, label: Fact }]
`;

test("a spans viz draws its lanes, picks a span, and zooms on a drag across its times", async ({ page, daemon }) => {
  await installExtension(daemon, "e2e-spans", { files: { "pages/spans.yaml": spec } });
  await open(page, daemon, "oxplow:oxplow/page?page=e2e_spans/spans");
  const node = shown(page).getByTestId("page-host").locator('[data-node="spans"]');
  await expect(node.getByTestId("viz-spans-lane")).toHaveText(["agent", "tests"]);
  const marks = node.getByTestId("viz-spans-mark");
  await expect(marks).toHaveCount(4);

  await marks.nth(3).click();
  await expect(marks.nth(3)).toHaveAttribute("aria-selected", "true");
  await expect(shown(page).getByTestId("page-host").locator('[data-node="facts"]')).toContainText("Picked x1");

  const axis = node.getByTestId("viz-spans-axis");
  await axis.scrollIntoViewIfNeeded();
  const box = (await axis.boundingBox())!;
  // The axis's own strip is its top: its tick lines run down the lanes.
  const y = box.y + 8;
  await page.mouse.move(box.x + box.width * 0.05, y);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width * 0.3, y, { steps: 5 });
  await page.mouse.up();
  await expect(node.getByRole("button", { name: "Show all" })).toBeVisible();
  await node.getByRole("button", { name: "Show all" }).click();
  await expect(node.getByRole("button", { name: "Show all" })).toHaveCount(0);
});
