import { expect, test } from "bun:test";
import { mapProse } from "./markdownCode.js";

/** `text` with its prose in capitals. */
const prose = (text: string) => mapProse(text, (t) => t.toUpperCase());

test("a fence is closed by a run of its own kind, as long and with nothing after it", () => {
  expect(prose("a\n```ts\nb\n```\nc")).toBe("A\n```ts\nb\n```\nC");
  expect(prose("~~~\na\n```\nb\n~~~\nc")).toBe("~~~\na\n```\nb\n~~~\nC");
  expect(prose("````\na\n```\nb\n````\nc")).toBe("````\na\n```\nb\n````\nC");
  expect(prose("```\na\n```ts\nb\n```\nc")).toBe("```\na\n```ts\nb\n```\nC");
  expect(prose("- a\n  ```\n  b\n  ```\n- c")).toBe("- A\n  ```\n  b\n  ```\n- C");
  expect(prose("> ```\n> b\n> ```\nc")).toBe("> ```\n> b\n> ```\nC");
});

test("a fence with no end is code to the end", () => {
  expect(prose("a\n```\nb\n\nc")).toBe("A\n```\nb\n\nc");
});

test("a span is closed by a run of the same length, on a later line too", () => {
  expect(prose("a `b` c")).toBe("A `b` C");
  expect(prose("a ``b ` c`` d")).toBe("A ``b ` c`` D");
  expect(prose("a `b\nc` d")).toBe("A `b\nc` D");
  expect(prose("a ` b\n\nc ` d")).toBe("A ` B\n\nC ` D");
  expect(prose("a \\` b ` c")).toBe("A \\` B ` C");
});

test("an indented block is code, and an item's second paragraph isn't", () => {
  expect(prose("a\n\n    b\n\n    c\n\nd")).toBe("A\n\n    b\n\n    c\n\nD");
  expect(prose("a\n    b")).toBe("A\n    B");
  expect(prose("- a\n\n    b")).toBe("- A\n\n    B");
});
