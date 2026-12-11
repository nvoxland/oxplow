import { afterEach, expect, test } from "bun:test";
import { act, cleanup, render } from "@testing-library/react";
import type { OtherTab } from "./oneTab.js";
import { TakeOverGate } from "./TakeOverGate.js";

// A tab draws the app, which takes the project over, only once it may.

afterEach(() => cleanup());

async function gate(other: OtherTab | null, { shell = false, reloaded = false } = {}) {
  const view = render(
    <TakeOverGate deps={{ shell, ask: () => Promise.resolve(other), reloaded }}>
      <p data-testid="app">the app</p>
    </TakeOverGate>,
  );
  const atOnce = view.queryByTestId("app") !== null;
  await act(async () => {});
  return { view, atOnce };
}

test("with no other tab the app draws once nobody answered; the Mac app's at once", async () => {
  const alone = await gate(null);
  expect(alone.atOnce).toBe(false);
  alone.view.getByTestId("app");
  cleanup();
  expect((await gate(null, { shell: true })).atOnce).toBe(true);
});

test("with another tab it asks, says what is lost, and Use it here draws the app", async () => {
  const { view } = await gate({ unsaved: 3 });
  expect(view.queryByTestId("app")).toBeNull();
  expect(view.getByTestId("take-over-unsaved").textContent).toContain("3 files have unsaved edits");
  act(() => view.getByTestId("take-over-use-here").click());
  view.getByTestId("app");
});

test("a tab loaded again takes the project back unless the other would lose edits", async () => {
  (await gate({ unsaved: 0 }, { reloaded: true })).view.getByTestId("app");
  cleanup();
  (await gate({ unsaved: 1 }, { reloaded: true })).view.getByTestId("take-over-screen");
});
