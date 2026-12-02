import { expect, test } from "../../support/fixtures.js";
import { open, shown, streamEntries } from "../../support/ui.js";

test("Settings links to category forms and operational tools", async ({ page, daemon }) => {
  await open(page, daemon, "oxplow:oxplow/page?page=settings");
  await expect(shown(page).getByTestId("page-param-q")).toBeVisible();
  await expect(shown(page).getByTestId("settings-viz")).toHaveCount(0);
  await open(page, daemon, "oxplow:oxplow/page?page=settings-category#category=snapshots");
  const settings = shown(page).getByTestId("settings-viz");
  await expect(settings).toBeVisible();
  // Snapshot settings are numbers: edited in their section, the level under "Saves to".
  await expect(settings.getByLabel(/Saves to/).first()).toBeVisible();
  await expect(settings.getByText("All levels").first()).toBeVisible();
  const titles = await settings.getByRole("heading").allTextContents();
  expect(titles.length).toBeGreaterThan(1);
  // Contents is the nav bar's menu.
  await shown(page).getByTestId("page-nav-contents").click();
  const contents = shown(page).getByRole("menu", { name: "Contents" });
  for (const title of titles) await expect(contents.getByRole("menuitem", { name: title, exact: true })).toBeVisible();
  await expect(contents.getByRole("menuitem", { name: "All levels", exact: true })).toHaveCount(0);
  await expect(contents.getByRole("menuitem", { name: "Technical details", exact: true })).toHaveCount(0);
  await contents.getByRole("menuitem", { name: titles.at(-1)!, exact: true }).click();
  await expect(settings.getByRole("heading", { name: titles.at(-1)!, exact: true })).toBeInViewport();
  await open(page, daemon, "oxplow:oxplow/page?page=management#area=data");
  await expect(shown(page).getByRole("heading", { name: "Collectors", exact: true })).toBeVisible();
});

test("a hidden Global override can be edited and inherited after Project reset", async ({ page, daemon }) => {
  await open(page, daemon, "oxplow:oxplow/page?page=settings-category#category=snapshots&setting=oxplow.snapshots.retentionDays");
  const setting = shown(page).getByTestId("settings-viz").locator("section").first();
  // A number is edited in its section; it saves to This project until another level is chosen.
  await expect(setting.getByRole("combobox")).toHaveValue("project");
  await setting.getByRole("spinbutton").fill("17");
  await setting.getByRole("button", { name: "Save", exact: true }).click();
  await expect(setting.getByText(/Source: This project/)).toBeVisible();
  await setting.getByRole("combobox").selectOption("global");
  await setting.getByRole("spinbutton").fill("29");
  await setting.getByRole("button", { name: "Save", exact: true }).click();
  await expect(setting.getByText(/Source: This project/)).toBeVisible();
  await setting.getByText("All levels", { exact: true }).click();
  await expect(setting.getByRole("row").filter({ hasText: "All my projects" })).toContainText("29");
  await setting.getByRole("combobox").selectOption("project");
  await setting.getByRole("button", { name: "Reset to inherited value", exact: true }).click();
  await setting.getByRole("button", { name: "Save", exact: true }).click();
  await expect(setting.getByText(/Source: All my projects/)).toBeVisible();
});

// New Stream is the foundation's three tabs over `oxplow.stream.create`, one
// per way to start; the page gives way to the stream made. On a daemon of its
// own: a second stream is the window's stream afterwards, and a spec after
// this one on the worker's daemon would list its worktree, not the project's.
test("New Stream forks a branch into a stream and gives way to it", async ({ page, daemon }) => {
  await open(page, daemon, "oxplow:oxplow/page?page=new-stream");
  const host = shown(page).getByTestId("page-host");
  const tabs = host.getByRole("tablist", { name: "Start from" });
  // New branch is first: a branch name and where it starts, no stream name.
  await expect(tabs.getByRole("tab", { name: "New Branch", exact: true })).toHaveAttribute("aria-selected", "true");
  await expect(tabs.getByRole("tab")).toHaveText(["New Branch", "From Worktree", "From Branch"]);
  const form = host.getByTestId("node-new").getByTestId("viz-form");
  await expect(form.getByTestId("viz-form-fields-title")).toHaveCount(0);
  // Nothing beside the page: no Details rail.
  await expect(shown(page).getByTestId("page-rail-selection")).toHaveCount(0);
  await form.getByTestId("viz-form-fields-new_branch").fill("side-work");
  await form.getByRole("button", { name: "Create Stream" }).click();
  await expect(streamEntries(page)).toHaveCount(2);
  // The new stream's own first page is a form too (New Session), so only this
  // page's own tabs say it gave way.
  await expect(shown(page).getByRole("tablist", { name: "Start from" })).toHaveCount(0);
  await expect(shown(page).getByRole("button", { name: "Start a new session" }).first()).toBeVisible();
});
