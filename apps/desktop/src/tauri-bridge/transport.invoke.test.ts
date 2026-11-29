import { afterAll, expect, mock, test } from "bun:test";

// The generated bindings call `invoke(name, args, options)`: in the app (the
// Tauri route) the options reach Tauri's own invoke.
const calls: unknown[][] = [];
const realCore = { ...(await import("@tauri-apps/api/core")) }; // a copy: `mock.module` patches a loaded module in place
mock.module("@tauri-apps/api/core", () => ({
  ...realCore,
  invoke: async (...args: unknown[]) => {
    calls.push(args);
    return "ok";
  },
}));
const { invoke } = await import("./transport");

afterAll(() => {
  mock.module("@tauri-apps/api/core", () => realCore);
});

test("an invoke's options reach Tauri's invoke", async () => {
  const options = { headers: { "X-Probe": "1" } };
  expect(await invoke<string>("app_version", undefined, options)).toBe("ok");
  expect(calls).toEqual([["app_version", undefined, options]]);
});
