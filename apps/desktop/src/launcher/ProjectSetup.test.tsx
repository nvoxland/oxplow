import { afterAll, afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

// The create-project confirmation: a folder that isn't a project yet is
// named, with one question. Create Project (the focus, so Enter) makes
// it; Cancel or Escape closes the window; a failure is told and Create
// is offered again.

const realBindings = { ...(await import("../tauri-bridge/generated/bindings.js")) }; // a copy: `mock.module` patches a loaded module in place
afterAll(() => {
  mock.module("../tauri-bridge/generated/bindings.js", () => realBindings);
});

const ok = <T,>(data: T) => ({ status: "ok" as const, data });
let created: string[] = [];
let closed = 0;
let refuse: string | null = null;
mock.module("../tauri-bridge/generated/bindings.js", () => ({
  ...realBindings,
  commands: {
    ...realBindings.commands,
    setupProject: async (path: string) => {
      created.push(path);
      return refuse === null
        ? ok(null)
        : { status: "error" as const, error: { kind: "internal", message: refuse } };
    },
    closeWindow: async () => {
      closed += 1;
      return ok(null);
    },
  },
}));
const { ProjectSetup } = await import("./ProjectSetup.js");

afterEach(() => {
  cleanup();
  created = [];
  closed = 0;
  refuse = null;
});

test("names the folder and asks, with the focus on Create Project", () => {
  const v = render(<ProjectSetup dir="/Users/me/src/metabase" />);
  expect(v.getByTestId("project-screen-name").textContent).toBe("metabase");
  expect(v.getByTestId("project-screen-path").textContent).toBe("/Users/me/src/metabase");
  expect(v.getByTestId("project-screen-mark")).not.toBeNull();
  expect(v.getByTestId("project-setup").textContent).toContain("isn’t an oxplow project yet");
  expect(document.activeElement).toBe(v.getByTestId("project-setup-create"));
});

test("Create Project creates it in that folder", async () => {
  const v = render(<ProjectSetup dir="/Users/me/src/metabase" />);
  fireEvent.click(v.getByTestId("project-setup-create"));
  await waitFor(() => expect(created).toEqual(["/Users/me/src/metabase"]));
});

test("a failure is told, and Create Project is offered again", async () => {
  refuse = "create .oxplow: permission denied";
  const v = render(<ProjectSetup dir="/Users/me/src/metabase" />);
  fireEvent.click(v.getByTestId("project-setup-create"));
  const told = await waitFor(() => v.getByRole("alert"));
  expect(told.textContent).toContain("permission denied");
  const create = v.getByTestId("project-setup-create") as HTMLButtonElement;
  expect(create.disabled).toBe(false);
  expect(create.textContent).toBe("Create Project");
});

test("Cancel and Escape close the window", async () => {
  const v = render(<ProjectSetup dir="/Users/me/src/metabase" />);
  fireEvent.click(v.getByTestId("project-setup-cancel"));
  await waitFor(() => expect(closed).toBe(1));
  fireEvent.keyDown(window, { key: "Escape" });
  await waitFor(() => expect(closed).toBe(2));
});

test("the window drags by its empty space", () => {
  const v = render(<ProjectSetup dir="/Users/me/src/metabase" />);
  expect(v.getByTestId("project-setup").hasAttribute("data-tauri-drag-region")).toBe(true);
});
