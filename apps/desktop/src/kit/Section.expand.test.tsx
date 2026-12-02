import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render } from "@testing-library/react";

import { Section } from "./Section.js";

afterEach(cleanup);

// A section can say it may fill the tab: one icon button in its header row,
// beside the ⓘ, named for the section; pressed while it does.

test("an expandable section has an icon-only Expand button in its header row, named for it", () => {
  const calls: string[] = [];
  const view = render(
    <Section title="Runs" help="What ran." expand={{ name: "Runs", expanded: false, onToggle: () => calls.push("toggle") }}>
      body
    </Section>,
  );
  const button = view.getByTestId("section-expand");
  expect(button.getAttribute("aria-label")).toBe("Expand Runs");
  expect(button.getAttribute("title")).toBe("Expand Runs");
  expect(button.getAttribute("aria-pressed")).toBe("false");
  expect(button.textContent).toBe("");
  expect(button.closest(".ox-section-head")).not.toBeNull();
  fireEvent.click(button);
  expect(calls).toEqual(["toggle"]);
});

test("while expanded the button says Back to the page and is pressed", () => {
  const view = render(
    <Section title="Runs" expand={{ name: "Runs", expanded: true, onToggle: () => {} }}>
      body
    </Section>,
  );
  const button = view.getByTestId("section-expand");
  expect(button.getAttribute("aria-label")).toBe("Back to the page");
  expect(button.getAttribute("aria-pressed")).toBe("true");
});

test("a section with no expand has no button", () => {
  const view = render(<Section title="Runs">body</Section>);
  expect(view.queryByTestId("section-expand")).toBeNull();
});
