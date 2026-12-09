import { afterAll, afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

// A project's opening window: it shows at once, with the project's name,
// while its daemon starts; the project's own window takes its place. A
// start that fails is told here, with Close; Cancel (or Escape) while it
// starts closes the window, which lets the project go.

// Only the opening window's commands are stubbed on the bindings module (the reals are
// spread, so sibling tests keep the full surface).
const realBindings = { ...(await import("../tauri-bridge/generated/bindings.js")) }; // a copy: `mock.module` patches a loaded module in place
afterAll(() => {
  mock.module("../tauri-bridge/generated/bindings.js", () => realBindings);
});

const ok = <T,>(data: T) => ({ status: "ok" as const, data });
type Question = { kind: "takeOver" | "otherProject"; text: string };
let failure: string | null = null;
let question: Question | null = null;
let answers: string[] = [];
let closed = 0;
mock.module("../tauri-bridge/generated/bindings.js", () => ({
  ...realBindings,
  commands: {
    ...realBindings.commands,
    openingStatus: async () => ok({ failure, question }),
    answerOpening: async (answer: string) => {
      answers.push(answer);
      question = null;
      return ok(null);
    },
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
  question = null;
  answers = [];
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

// A moved checkout: the shell asks whether to take over its old state
// before the project starts. Either answer can lose or give away state, so
// neither is a default: focus starts on Cancel. Enter acts on the focused
// button, as a button does; Escape cancels the open.
const takeOver: Question = {
  kind: "takeOver",
  text: "Take over the state of metabase from /old/metabase?",
};

/// Enter on `el`, as a browser does it: the key, then the focused button's
/// click (happy-dom does not activate a button on Enter).
function pressEnter(el: HTMLElement) {
  el.focus();
  fireEvent.keyDown(el, { key: "Enter" });
  fireEvent.click(el);
}

test("a question has no default answer: focus starts on Cancel, and Enter there answers nothing", async () => {
  question = takeOver;
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} />);
  const asked = await waitFor(() => v.getByTestId("opening-project-question"));
  expect(asked.textContent).toContain("Take over the state of metabase from /old/metabase?");
  expect(v.getByTestId("opening-project-keep").textContent).toBe("Take over");
  expect(v.getByTestId("opening-project-fresh").textContent).toBe("Start fresh");
  const cancel = v.getByTestId("opening-project-close");
  await waitFor(() => expect(document.activeElement).toBe(cancel));
  fireEvent.keyDown(cancel, { key: "Enter" });
  expect(answers).toEqual([]);
});

test("Enter answers with the focused button: Tab to an answer, Enter gives that one", async () => {
  question = takeOver;
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} />);
  await waitFor(() => v.getByTestId("opening-project-question"));
  pressEnter(v.getByTestId("opening-project-fresh"));
  await waitFor(() => expect(answers).toEqual(["fresh"]));
  await waitFor(() => expect(v.queryByTestId("opening-project-question") === null).toBe(true));
  expect(v.getByTestId("opening-project").textContent).toContain("Starting…");
  expect(closed).toBe(0);
});

test("another project's folder is asked with its own answers", async () => {
  question = { kind: "otherProject", text: "This folder held another project (p-1); keep its local state, or start fresh?" };
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} />);
  await waitFor(() => v.getByTestId("opening-project-question"));
  expect(v.getByTestId("opening-project-keep").textContent).toBe("Keep its state");
  pressEnter(v.getByTestId("opening-project-keep"));
  await waitFor(() => expect(answers).toEqual(["keep"]));
});

test("the other answer is a click", async () => {
  question = takeOver;
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} />);
  await waitFor(() => v.getByTestId("opening-project-question"));
  fireEvent.click(v.getByTestId("opening-project-fresh"));
  await waitFor(() => expect(answers).toEqual(["fresh"]));
});

test("Escape at the question cancels the open: the window closes, nothing answered", async () => {
  question = takeOver;
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} />);
  await waitFor(() => v.getByTestId("opening-project-question"));
  fireEvent.keyDown(window, { key: "Escape" });
  await waitFor(() => expect(closed).toBe(1));
  expect(answers).toEqual([]);
});
