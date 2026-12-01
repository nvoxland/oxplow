import { installExtension } from "../../support/pages.js";
import { expect, test } from "../../support/fixtures.js";
import { open, reload, shown } from "../../support/ui.js";

// A walkthrough's step is a `role: view` param: it rides the tab's address,
// so a reload or a link opens the same step. Its anchors here name code
// this throwaway project doesn't have: each step says so.
const spec = `title: Walk Bilby
params:
- { name: step, role: view, default: '0' }
loaders:
  steps:
    anchors: anchor
    rows:
    - { title: First, body: The start., anchor: "oxplow:oxplow/symbol?path=src/x.rs&symbol=run" }
    - { title: Second, body: The middle. }
    - { title: Third, body: The end. }
view:
  id: walk
  title: Walk
  viz: walkthrough
  from: steps
  walkthrough: { title: title, body: body, step: step }
`;

test("a walkthrough steps with Next and the arrow keys, and its step rides the address", async ({ page, daemon }) => {
  await installExtension(daemon, "e2e-walk", { files: { "pages/bilby.yaml": spec } });
  await open(page, daemon, "oxplow:oxplow/page?page=e2e_walk/bilby");
  const walk = shown(page).getByTestId("page-host").getByTestId("viz-walkthrough");
  await expect(walk.getByTestId("viz-walkthrough-title")).toHaveText("First");
  await expect(walk.getByTestId("viz-walkthrough-state")).toContainText("isn't in this stream");
  await walk.getByRole("button", { name: "Next" }).click();
  await expect(walk.getByTestId("viz-walkthrough-title")).toHaveText("Second");
  // After a click the arrows work, with no focus set by hand.
  await page.keyboard.press("ArrowRight");
  await expect(walk.getByTestId("viz-walkthrough-title")).toHaveText("Third");
  await expect(shown(page)).toHaveAttribute("data-testid", /step=2/);
  await reload(page);
  await expect(shown(page).getByTestId("viz-walkthrough-title")).toHaveText("Third");
});
