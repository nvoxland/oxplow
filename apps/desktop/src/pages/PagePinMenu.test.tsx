import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

import { RunnerContext } from "../commands/RunnerContext.js";
import { recordingRunner } from "../commands/testing.js";
import { DashboardEditContext, type DashboardCreate, type DashboardWrite } from "./dashboardAuthoring.js";
import { PagePinMenu } from "./PagePinMenu.js";

afterEach(cleanup);

// New dashboard… makes the dashboard with the pinned page as its tile:
// one write and one deploy, not an empty dashboard and then a second
// write and deploy to add the tile.
test("New dashboard… creates the dashboard with the pinned page in one write", async () => {
  const created: DashboardCreate[] = [];
  const writes: DashboardWrite[] = [];
  const opened: unknown[] = [];
  const view = render(<RunnerContext.Provider value={recordingRunner(() => {})}>
    <DashboardEditContext.Provider value={{
      read: async (page) => ({ page, extension: "my-pages", slug: "numbats", yaml: "", writable: true }),
      write: async (input) => { writes.push(input); },
      create: async (input) => { created.push(input); return { page: "my_pages/numbats" }; },
    }}>
      <PagePinMenu
        tile={{ kind: "page", page: "mine/numbat-tasks", params: { since: "7d" }, title: "Numbat tasks" }}
        testId="page-pin"
        onOpenPage={(ref) => opened.push(ref)}
        onDone={() => {}}
      />
    </DashboardEditContext.Provider>
  </RunnerContext.Provider>);
  fireEvent.click(view.getByTestId("page-pin-new"));
  fireEvent.change(view.getByTestId("page-pin-new-name"), { target: { value: "Numbats" } });
  fireEvent.submit(view.getByTestId("page-pin-new-name").closest("form")!);
  await waitFor(() => expect(opened.length).toBe(1));
  expect(created).toHaveLength(1);
  expect(created[0]).toMatchObject({
    extension: "my-pages",
    title: "Numbats",
    tiles: [{ page: "mine/numbat-tasks", title: "Numbat tasks", params: { since: "7d" } }],
  });
  expect(created[0].tiles[0].id).toMatch(/^tile-/);
  expect(writes).toEqual([]);
});
