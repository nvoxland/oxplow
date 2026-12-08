import { afterAll, afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

// A project's opening window: it shows at once, with the project's name,
// while its daemon starts; the project's own window takes its place. A
// start that fails is told here, with Close; Cancel (or Escape) while it
// starts closes the window, which lets the project go.

// Only the two commands are stubbed on the bindings module (the reals are
// spread, so sibling tests keep the full surface).
const realBindings = { ...(await import("../tauri-bridge/generated/bindings.js")) }; // a copy: `mock.module` patches a loaded module in place
afterAll(() => mock.module("../tauri-bridge/generated/bindings.js", () => realBindings));

const ok = <T,>(data: T) => ({ status: "ok" as const, data });
let failure: string | null = null;
let closed = 0;
mock.module("../tauri-bridge/generated/bindings.js", () => ({
  ...realBindings,
  commands: {
    ...realBindings.commands,
    openingFailure: async () => ok(failure),
    closeWindow: async () => {
      closed += 1;
      return ok(null);
    },
  },
}));
const { OpeningProject } = await import("./OpeningProject.js");

afterEach(() => {
  cleanup();
  failure = null;
  closed = 0;
});

test("shows the project's name and that it is starting, at once", () => {
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} />);
  expect(v.getByTestId("project-screen-name").textContent).toBe("metabase");
  expect(v.getByTestId("opening-project").textContent).toContain("Starting…");
});

test("while it starts it shows the app's mark, the folder and a running progress bar", () => {
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} />);
  expect(v.getByTestId("project-screen-mark")).not.toBeNull();
  expect(v.getByTestId("project-screen-path").textContent).toBe("/Users/me/src/metabase");
  // Indeterminate: a progress bar with no value.
  const bar = v.getByRole("progressbar");
  expect(bar.hasAttribute("aria-valuenow")).toBe(false);
  expect(v.getByRole("status").textContent).toContain("Starting…");
});

test("the window drags by its empty space, not by its controls", () => {
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} />);
  expect(v.getByTestId("opening-project").hasAttribute("data-tauri-drag-region")).toBe(true);
  expect(v.getByTestId("opening-project-close").hasAttribute("data-tauri-drag-region")).toBe(false);
});

test("a start that takes long says so, and still offers Cancel", async () => {
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} slowMs={20} />);
  expect(v.queryByTestId("opening-project-slow")).toBeNull();
  await waitFor(() => v.getByTestId("opening-project-slow"));
  expect(v.getByRole("progressbar")).not.toBeNull();
  expect(v.getByTestId("opening-project-close").textContent).toBe("Cancel");
});

test("a failed start stops the progress bar and puts the focus on Close", async () => {
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} slowMs={20} />);
  failure = "the backend for metabase is still not running after 180s";
  const told = await waitFor(() => v.getByRole("alert"));
  expect(told.textContent).toContain("Couldn’t open metabase");
  expect(told.textContent).toContain("still not running after 180s");
  expect(v.queryByRole("progressbar")).toBeNull();
  expect(v.queryByTestId("opening-project-slow")).toBeNull();
  const close = v.getByTestId("opening-project-close");
  expect(close.textContent).toBe("Close");
  await waitFor(() => expect(document.activeElement).toBe(close));
});

test("a start that failed is told, and Close closes the window", async () => {
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} />);
  failure = "the host did not start";
  const told = await waitFor(() => v.getByTestId("opening-project-error"));
  expect(told.textContent).toContain("the host did not start");
  expect(v.queryByText("Starting…")).toBeNull();
  fireEvent.click(v.getByTestId("opening-project-close"));
  await waitFor(() => expect(closed).toBe(1));
});

test("Escape while it starts cancels: the window closes", async () => {
  render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} />);
  fireEvent.keyDown(window, { key: "Escape" });
  await waitFor(() => expect(closed).toBe(1));
});
