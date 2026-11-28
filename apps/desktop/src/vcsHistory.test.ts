import { afterAll, expect, mock, test } from "bun:test";

// The branch rows `v_branch` answers, with the stream each is checked out in
// (`v_stream.uri`), its upstream counts and its head commit's date.
const ROWS = [
  ["main", null, "a1", 1, "oxplow:oxplow/stream?id=str1", "oxplow", 0, 2, "2026-11-20T10:00:00Z"],
  ["old", null, "b1", 0, null, null, 0, 0, "2026-01-01T10:00:00Z"],
  ["fix", null, "c1", 0, "oxplow:oxplow/stream?id=str3", "Fixes", 3, 0, "2026-11-27T10:00:00Z"],
  ["main", "origin", "a0", 0, null, null, 0, 0, "2026-11-19T10:00:00Z"],
];

const realApi = { ...(await import("./api.js")) }; // a copy: `mock.module` patches a loaded module in place
mock.module("./api.js", () => ({
  ...realApi,
  querySql: async (sql: string) =>
    sql.includes("v_branch") ? { columns: [], rows: ROWS, reads: [] } : { columns: [], rows: [], reads: [] },
}));
const { readRefGroups } = await import("./vcsHistory.js");

afterAll(() => {
  mock.module("./api.js", () => realApi);
});

test("Recent is the local branches with the newest commits, newest first", async () => {
  const refs = await readRefGroups();
  expect(refs.recent).toEqual(["fix", "main", "old"]);
});

test("a branch says which stream has it, how far it is from its upstream, and when it last changed", async () => {
  const refs = await readRefGroups();
  const fix = refs.local.find((b) => b.name === "fix")!;
  expect(fix).toMatchObject({ streamId: "str3", streamTitle: "Fixes", ahead: 3, behind: 0, committedAt: "2026-11-27T10:00:00Z" });
  const main = refs.local.find((b) => b.name === "main")!;
  expect(main).toMatchObject({ streamId: "str1", behind: 2 });
  expect(refs.local.find((b) => b.name === "old")!.streamId).toBeNull();
});
