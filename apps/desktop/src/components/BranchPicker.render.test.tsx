import { afterAll, afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

import type { BranchRef, GroupedGitRefs } from "../vcsHistory.js";
import { pageUri, streamUri } from "../uri/uri.js";

const local = (name: string, extra: Partial<BranchRef> = {}): BranchRef => ({
  kind: "local",
  name,
  ref: `refs/heads/${name}`,
  streamId: null,
  streamTitle: null,
  ahead: 0,
  behind: 0,
  committedAt: null,
  ...extra,
});
const REFS: GroupedGitRefs = {
  local: [
    local("main", { streamId: "str1", streamTitle: "oxplow", behind: 2 }),
    local("fix", { streamId: "str3", streamTitle: "Fixes", ahead: 3 }),
    local("old"),
  ],
  remote: [],
  remotes: [{ remote: "origin", branches: [{ kind: "remote", name: "main", ref: "refs/remotes/origin/main", remote: "origin" }] }],
  tags: [{ name: "v1", ref: "refs/tags/v1" }],
  recent: ["fix", "main"],
};

// What the menu's actions did: pages opened, commands run, text copied.
const opened: string[] = [];
const ran: { id: string; input: unknown }[] = [];
const copied: string[] = [];

const realHistory = { ...(await import("../vcsHistory.js")) }; // a copy: `mock.module` patches a loaded module in place
const realOpenRef = { ...(await import("../tabs/openRef.js")) };
const realApi = { ...(await import("../api.js")) };
const realClipboard = { ...(await import("../clipboard.js")) };
mock.module("../vcsHistory.js", () => ({ ...realHistory, readRefGroups: async () => ({ ...REFS }) }));
mock.module("../tabs/openRef.js", () => ({ ...realOpenRef, openRefInWindow: (ref: string) => opened.push(ref) }));
mock.module("../api.js", () => ({
  ...realApi,
  runCommand: async (id: string, input: unknown) => {
    ran.push({ id, input });
    return { result: { id: "str9" } };
  },
  runCommandInBackground: async (_label: string, id: string, input: unknown) => {
    ran.push({ id, input });
    return { id: "op1" };
  },
}));
mock.module("../clipboard.js", () => ({ ...realClipboard, copyText: async (text: string) => (copied.push(text), true) }));
const { BranchPicker } = await import("./BranchPicker.js");

afterEach(() => {
  cleanup();
  opened.length = 0;
  ran.length = 0;
  copied.length = 0;
});
afterAll(() => {
  mock.module("../vcsHistory.js", () => realHistory);
  mock.module("../tabs/openRef.js", () => realOpenRef);
  mock.module("../api.js", () => realApi);
  mock.module("../clipboard.js", () => realClipboard);
});

async function openPicker(onPick: (name: string) => void = () => {}) {
  const view = render(
    <BranchPicker label="main" currentBranch="main" mode="manage" streamId="str1" onPick={(t) => onPick(t.name)} />,
  );
  fireEvent.click(view.getByText("main"));
  await view.findByTestId("branch-section-recent");
  return view;
}

const rowNames = (view: ReturnType<typeof render>) =>
  [...view.container.ownerDocument.querySelectorAll("[data-testid^='branch-row-']:not([data-testid^='branch-row-menu-'])")].map((r) => r.getAttribute("data-testid"));

test("one section is open at a time: Recent first, and opening another closes it", async () => {
  const view = await openPicker();
  expect(rowNames(view)).toEqual(["branch-row-local-fix", "branch-row-local-main"]);
  fireEvent.click(view.getByTestId("branch-section-local"));
  expect(rowNames(view)).toEqual(["branch-row-local-main", "branch-row-local-fix", "branch-row-local-old"]);
  fireEvent.click(view.getByTestId("branch-section-local"));
  expect(rowNames(view)).toEqual([]);
});

test("a search opens every section that has a match", async () => {
  const view = await openPicker();
  fireEvent.change(view.getByPlaceholderText(/Search branches/), { target: { value: "main" } });
  await waitFor(() => expect(rowNames(view)).toContain("branch-row-remote-origin/main"));
  expect(rowNames(view)).toContain("branch-row-local-main");
});

test("a row marks the current branch, names the stream that has another, and its upstream counts; Recent says no 'local'", async () => {
  const view = await openPicker();
  const fix = view.getByTestId("branch-row-local-fix");
  expect(fix.textContent).toContain("Fixes");
  expect(fix.textContent).toContain("↑3");
  expect(fix.textContent).not.toContain("local");
  const main = view.getByTestId("branch-row-local-main");
  expect(main.getAttribute("aria-current")).toBe("true");
  expect(main.textContent).toContain("↓2");
  expect(main.textContent).not.toContain("oxplow");
});

test("a click checks the branch out; its › and a right-click open its menu", async () => {
  const picked: string[] = [];
  const view = await openPicker((name) => picked.push(name));
  fireEvent.click(view.getByTestId("branch-section-local"));
  fireEvent.click(view.getByTestId("branch-row-menu-old"));
  expect(view.getByTestId("menu-item-branch.checkout")).toBeTruthy();
  expect(picked).toEqual([]);
  fireEvent.keyDown(window, { key: "Escape" });
  fireEvent.contextMenu(view.getByTestId("branch-row-local-old"));
  expect(view.getByTestId("menu-item-branch.delete")).toBeTruthy();
  fireEvent.click(view.getByTestId("branch-row-local-old"));
  await waitFor(() => expect(picked).toEqual(["old"]));
});

test("a branch another stream has opens its menu on a click: git won't check it out here", async () => {
  const picked: string[] = [];
  const view = await openPicker((name) => picked.push(name));
  fireEvent.click(view.getByTestId("branch-row-local-fix"));
  expect(view.getByTestId("menu-item-branch.checkout")).toBeTruthy();
  expect(picked).toEqual([]);
});

/** Open the menu of local branch `name` (opening Local first) in a fresh
 *  picker: an action that opens a page closes the picker. */
async function menuOf(name: string) {
  cleanup();
  const view = await openPicker();
  fireEvent.click(view.getByTestId("branch-section-local"));
  fireEvent.click(view.getByTestId(`branch-row-menu-${name}`));
  return view;
}

/** Run menu item `item` of branch `name`. */
async function choose(name: string, item: string) {
  const view = await menuOf(name);
  fireEvent.click(view.getByTestId(`menu-item-${item}`));
  return view;
}

test("a branch's menu compares it with the current one, shows its history, copies its name", async () => {
  const view = await menuOf("old");
  expect(view.getByTestId("menu-item-branch.compare").textContent).toContain('Compare with "main"');
  await choose("old", "branch.compare");
  await choose("old", "branch.history");
  expect(opened).toEqual([pageUri("branch-divergence", { base: "main", head: "old" }), pageUri("git-history", {}, { branch: "old" })]);
  await choose("old", "branch.copy_name");
  await waitFor(() => expect(copied).toEqual(["old"]));
});

test("a branch no stream has opens in a new stream, or starts one from it", async () => {
  await choose("old", "branch.new_stream");
  await waitFor(() => expect(ran).toEqual([{ id: "oxplow.stream.create", input: { source: "existing", existing_branch: "old" } }]));
  await waitFor(() => expect(opened).toEqual([streamUri("str9")]));
  await choose("old", "branch.new_stream_from");
  expect(opened[1]).toBe(pageUri("new-stream", { tab: "new" }, { start_point: "old" }));
});

test("a branch another stream has goes to that stream instead", async () => {
  const view = await menuOf("fix");
  expect(view.queryByTestId("menu-item-branch.new_stream")).toBeNull();
  expect(view.getByTestId("menu-item-branch.go_to_stream").textContent).toContain("Fixes");
  fireEvent.click(view.getByTestId("menu-item-branch.go_to_stream"));
  expect(opened).toEqual([streamUri("str3")]);
});

test("the current branch pulls and pushes; another branch doesn't", async () => {
  await choose("main", "branch.pull");
  await choose("main", "branch.push");
  await waitFor(() => expect(ran).toEqual([
    { id: "oxplow.vcs.pull", input: { stream: "str1" } },
    { id: "oxplow.vcs.push", input: { stream: "str1" } },
  ]));
  const view = await menuOf("old");
  expect(view.queryByTestId("menu-item-branch.pull")).toBeNull();
});

test("a key on a row's › or in its menu doesn't check the branch out", async () => {
  const picked: string[] = [];
  const view = await openPicker((n) => picked.push(n));
  fireEvent.click(view.getByTestId("branch-section-local"));
  const more = view.getByTestId("branch-row-menu-old");
  expect(fireEvent.keyDown(more, { key: "Enter" })).toBe(true);
  fireEvent.click(more);
  expect(fireEvent.keyDown(view.getByTestId("menu-item-branch.delete"), { key: "Enter" })).toBe(true);
  await new Promise((r) => setTimeout(r, 10));
  expect(picked).toEqual([]);
});

test("a remote branch is found by the name git gives it", async () => {
  const view = await openPicker();
  fireEvent.change(view.getByPlaceholderText(/Search branches/), { target: { value: "origin/main" } });
  await waitFor(() => expect(rowNames(view)).toContain("branch-row-remote-origin/main"));
});

test("opened again, the picker has the branches there are now", async () => {
  const view = await openPicker();
  const chip = view.container.querySelector("button")!;
  fireEvent.click(chip);
  REFS.local.push(local("brand-new"));
  fireEvent.click(chip);
  fireEvent.click(view.getByTestId("branch-section-local"));
  await waitFor(() => expect(rowNames(view)).toContain("branch-row-local-brand-new"));
  REFS.local.pop();
});
