import { afterAll, afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

// A project's opening window: it shows at once, with the project's name,
// while its daemon starts; the project's own window takes its place. A
// start that fails is told here, with Close; Cancel (or Escape) while it
// starts closes the window, which lets the project go.

// Only the opening window's commands are stubbed on the bindings module (the reals are
// spread, so sibling tests keep the full surface).
const realBindings = { ...(await import("../tauri-bridge/generated/bindings.js")) }; // a copy: `mock.module` patches a loaded module in place
afterAll(() => mock.module("../tauri-bridge/generated/bindings.js", () => realBindings));

const ok = <T,>(data: T) => ({ status: "ok" as const, data });
type Question = { kind: "takeOver" | "otherProject"; text: string; recommended: "keep" | "fresh" };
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
  expect(v.getByTestId("opening-project-name").textContent).toBe("metabase");
  expect(v.getByTestId("opening-project").textContent).toContain("Starting…");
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
// before the project starts. Enter gives the recommended answer, Escape
// cancels the open.
const takeOver: Question = {
  kind: "takeOver",
  text: "Take over the state of metabase from /old/metabase?",
  recommended: "keep",
};

test("a question is asked, and Enter gives the recommended answer", async () => {
  question = takeOver;
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} />);
  const asked = await waitFor(() => v.getByTestId("opening-project-question"));
  expect(asked.textContent).toContain("Take over the state of metabase from /old/metabase?");
  expect(v.getByTestId("opening-project-keep").textContent).toBe("Take over");
  expect(v.getByTestId("opening-project-fresh").textContent).toBe("Start fresh");
  expect(document.activeElement).toBe(v.getByTestId("opening-project-keep"));
  fireEvent.keyDown(window, { key: "Enter" });
  await waitFor(() => expect(answers).toEqual(["keep"]));
  await waitFor(() => expect(v.queryByTestId("opening-project-question")).toBeNull());
  expect(v.getByTestId("opening-project").textContent).toContain("Starting…");
  expect(closed).toBe(0);
});

test("another project's folder recommends starting fresh", async () => {
  question = { kind: "otherProject", text: "This folder held another project (p-1); keep its local state, or start fresh?", recommended: "fresh" };
  const v = render(<OpeningProject dir="/Users/me/src/metabase" pollMs={5} />);
  await waitFor(() => v.getByTestId("opening-project-question"));
  expect(v.getByTestId("opening-project-keep").textContent).toBe("Keep its state");
  fireEvent.keyDown(window, { key: "Enter" });
  await waitFor(() => expect(answers).toEqual(["fresh"]));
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
