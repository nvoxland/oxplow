import { afterAll, afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

import type { BranchRef, GroupedGitRefs } from "../vcsHistory.js";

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

const realHistory = { ...(await import("../vcsHistory.js")) }; // a copy: `mock.module` patches a loaded module in place
mock.module("../vcsHistory.js", () => ({ ...realHistory, readRefGroups: async () => REFS }));
const { BranchPicker } = await import("./BranchPicker.js");

afterEach(cleanup);
afterAll(() => {
  mock.module("../vcsHistory.js", () => realHistory);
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
