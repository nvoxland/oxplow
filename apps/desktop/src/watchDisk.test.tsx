import { afterAll, afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";

const realApi = { ...(await import("./api.js")) };
type Change = { paths: string[]; overflow: boolean };
const disk = new Set<(e: Change) => void>();
const reconnect = new Set<() => void>();
mock.module("./api.js", () => ({
  ...realApi,
  subscribeWorkspaceEvents: (_stream: string, on: (e: Change) => void) => (disk.add(on), () => disk.delete(on)),
  onRemoteReconnect: (on: () => void) => (reconnect.add(on), () => reconnect.delete(on)),
}));
const { useDiskVersion } = await import("./watchDisk.js");

afterEach(cleanup);
afterAll(() => {
  mock.module("./api.js", () => realApi);
});

test("a view of a working file reads it again when it, or nobody knows what, changed on disk", async () => {
  const { result, unmount } = renderHook(() => useDiskVersion("str1", "a.rs"));
  const tell = (e: Change) => act(() => disk.forEach((on) => on(e)));
  tell({ paths: ["b.rs"], overflow: false });
  await new Promise((r) => setTimeout(r, 120));
  expect(result.current).toBe(0);
  tell({ paths: ["a.rs"], overflow: false });
  await waitFor(() => expect(result.current).toBe(1));
  tell({ paths: [], overflow: true });
  expect(result.current).toBe(2);
  act(() => reconnect.forEach((on) => on()));
  expect(result.current).toBe(3);
  unmount();
  expect([disk.size, reconnect.size]).toEqual([0, 0]);
});

test("a view with no working side watches nothing", () => {
  renderHook(() => useDiskVersion("str1", null));
  expect(disk.size).toBe(0);
});
