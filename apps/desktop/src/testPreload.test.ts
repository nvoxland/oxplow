import { expect, test } from "bun:test";

// What the preload (`happydom.ts`) gives every test to start with. The two
// tests run in order: the first leaves what Monaco leaves.

test("a test that makes an editor leaves Monaco's announcer in the page", () => {
  const announcer = document.createElement("div");
  announcer.className = "monaco-aria-container";
  announcer.innerHTML = '<div class="monaco-alert" role="alert"></div>';
  document.body.append(announcer);
  expect(document.querySelectorAll('[role="alert"]')).toHaveLength(1);
});

test("the next test starts without it: the page's only alert is its own", () => {
  expect(document.querySelectorAll('[role="alert"]')).toHaveLength(0);
});
