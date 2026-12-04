import { describe, expect, test } from "bun:test";
import { optionKeySequence } from "./optionKeys.js";

type Mods = Partial<{ altKey: boolean; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean }>;

function seq(key: string, mods: Mods = {}, mac = true) {
  return optionKeySequence(
    { key, altKey: false, ctrlKey: false, metaKey: false, shiftKey: false, ...mods },
    mac,
  );
}

describe("optionKeySequence", () => {
  test("Option+arrows move by word as Terminal.app sends them", () => {
    expect(seq("ArrowLeft", { altKey: true })).toBe("\x1bb");
    expect(seq("ArrowRight", { altKey: true })).toBe("\x1bf");
  });

  test("Option+forward delete deletes the next word", () => {
    expect(seq("Delete", { altKey: true })).toBe("\x1bd");
  });

  test("other keys and modifiers are left to xterm", () => {
    expect(seq("ArrowLeft")).toBeNull();
    expect(seq("ArrowLeft", { altKey: true, shiftKey: true })).toBeNull();
    expect(seq("ArrowLeft", { altKey: true, ctrlKey: true })).toBeNull();
    expect(seq("ArrowLeft", { altKey: true, metaKey: true })).toBeNull();
    expect(seq("ArrowUp", { altKey: true })).toBeNull();
    expect(seq("Backspace", { altKey: true })).toBeNull();
  });

  test("off macOS, Alt+arrows stay xterm's", () => {
    expect(seq("ArrowLeft", { altKey: true }, false)).toBeNull();
  });
});
