import { expect, test } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

// A test file puts a mocked module back in a block body:
// `afterAll(() => { mock.module("../api.js", () => realApi); })`.
// An arrow that returns what `mock.module` returns
// (`afterAll(() => mock.module(…))`) leaves the module so that a later
// file's own `mock.module` of it no longer takes: that file then calls the
// real module. Which file runs after which differs between machines, so it
// failed only on CI.

const SRC = dirname(fileURLToPath(import.meta.url));

function tests(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return name === "generated" || name === "node_modules" ? [] : tests(path);
    return /\.test\.tsx?$/.test(name) ? [path] : [];
  });
}

const RETURNED_MOCK = /\(\s*\)\s*=>\s*mock\.module\(/;

test("no hook returns what mock.module returns", () => {
  // This file names the wrong form, as an example.
  const others = tests(SRC).filter((file) => file !== fileURLToPath(import.meta.url));
  const sites = others.flatMap((file) =>
    readFileSync(file, "utf8")
      .split("\n")
      .flatMap((line, i) => (RETURNED_MOCK.test(line) ? [`${relative(SRC, file)}:${i + 1}`] : [])),
  );
  expect(sites).toEqual([]);
});

test("the rule finds the returned form", () => {
  expect(RETURNED_MOCK.test('afterAll(() => mock.module("../../api.js", () => realApi));')).toBe(true);
  expect(RETURNED_MOCK.test('  mock.module("../../api.js", () => realApi);')).toBe(false);
});
