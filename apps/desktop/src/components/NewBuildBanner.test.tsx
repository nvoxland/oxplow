import { afterAll, afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, fireEvent, render } from "@testing-library/react";

// The served app got a new version: the page loads again, but never over
// unsaved edits without asking.

let newBuild: (() => void) | null = null;
const real = { ...(await import("../tauri-bridge/transport.js")) };
mock.module("../tauri-bridge/transport.js", () => ({
  ...real,
  setNewBuildHandler: (handler: typeof newBuild) => void (newBuild = handler),
}));
afterAll(() => {
  mock.module("../tauri-bridge/transport.js", () => real);
});
const { NewBuildBanner } = await import("./NewBuildBanner.js");

afterEach(() => cleanup());

function page(unsaved: number) {
  const heard = new Set<() => void>();
  const files = { unsaved };
  let reloads = 0;
  const view = render(
    <NewBuildBanner
      buffers={{ unsaved: () => files.unsaved, subscribe: (cb) => (heard.add(cb), () => void heard.delete(cb)) }}
      reload={() => void (reloads += 1)}
    />,
  );
  const save = () => {
    files.unsaved = 0;
    for (const cb of heard) cb();
  };
  return { view, save, reloads: () => reloads };
}

test("with nothing unsaved the page loads the new build at once", () => {
  const { view, reloads } = page(0);
  act(() => newBuild!());
  expect(reloads()).toBe(1);
  expect(view.queryByTestId("new-build-banner")).toBeNull();
});

test("with unsaved edits it says so and waits for the person", () => {
  const { view, save, reloads } = page(2);
  act(() => newBuild!());
  expect(reloads()).toBe(0);
  expect(view.getByTestId("new-build-banner").textContent).toContain("2 files have unsaved edits");
  act(save);
  expect(view.getByTestId("new-build-banner").textContent).toContain("Reload this page");
  fireEvent.click(view.getByTestId("new-build-reload"));
  expect(reloads()).toBe(1);
});
