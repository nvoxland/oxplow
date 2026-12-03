import { afterAll, afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

import type { Stream } from "../api.js";
import { pageUri } from "../uri/uri.js";

// A search hit's row names what it is: the kind's icon and a person's word
// for it, for the core kinds as for an extension's.

const KINDS: Array<[string, string]> = [
  ["thread", "thread"],
  ["agent_session", "agent session"],
  ["turn", "turn"],
  ["request", "request"],
  ["commit", "commit"],
  ["dashboard", "dashboard"],
];

const realApi = { ...(await import("../api.js")) }; // a copy: `mock.module` patches a loaded module in place
const searched: Array<[string, string | null, string]> = [];
type Options = { resources?: string[]; exclude?: string[] };
const hitOf = (resource: string, id: string, tier: number) => ({
  uri: resource === "oxplow/file" ? `oxplow:oxplow/file?path=${id}` : `oxplow:${resource}?id=${id}`,
  resource,
  title: id,
  snippet: "",
  stream_id: null,
  tier,
  score: 0,
});
mock.module("../api.js", () => ({
  ...realApi,
  listExtensions: async () => [],
  searchSite: async (query: string, streamId: string | null, options: Options = {}) => {
    const group = options.exclude ? "other" : (options.resources?.[0] ?? "all");
    searched.push([query, streamId, group]);
    // "pick": a page that only holds the word, and a file it names exactly.
    if (query === "pick") {
      if (group === "oxplow/page") return [hitOf("oxplow/page", "picker", 3)];
      if (group === "oxplow/file") return [hitOf("oxplow/file", "pick", 0)];
      return [];
    }
    if (group !== "other") return [];
    if (query.startsWith("q-")) {
      return [{ uri: `oxplow:oxplow/thread?id=${query}`, resource: "oxplow/thread", title: query, snippet: "", stream_id: null, tier: 0, score: 0 }];
    }
    return KINDS.map(([kind]) => ({
      uri: `oxplow:oxplow/${kind}?id=x1`,
      resource: `oxplow/${kind}`,
      title: `A ${kind}`,
      snippet: "found it",
      stream_id: null,
      tier: 5,
      score: 1,
    }));
  },
}));

const { QuickOpenOverlay } = await import("./QuickOpenOverlay.js");

afterEach(cleanup);

// The icon says what a row is; its word is the icon's hover text, never a
// label at the row's end.
test("each hit row shows its kind's icon, named by its hover text", async () => {
  const view = render(
    <QuickOpenOverlay
      open
      stream={{ id: "str1", title: "oxplow" } as unknown as Stream}
      threadId="thr1"
      selectedFilePath={null}
      offers={[]}
      onClose={() => {}}
      onOpenFile={() => {}}
      onOpenPage={() => {}}
      onOpenSearchHit={() => {}}
    />,
  );
  fireEvent.change(view.getByPlaceholderText(/Search everything/), { target: { value: "found" } });
  for (const [kind, label] of KINDS) {
    const row = await waitFor(() => view.getByTestId(`launcher-hit-oxplow:oxplow/${kind}?id=x1`));
    expect(row.querySelector("svg"), `${kind} icon`).not.toBeNull();
    expect(row.querySelector(`[title="${label}"]`), `${kind} hover text`).not.toBeNull();
    expect(row.textContent, kind).toMatch(/found it$/);
  }
});

// Files are the current stream's: the search is asked for its stream,
// from the first character.
test("the search is the current stream's", async () => {
  searched.length = 0;
  const view = render(
    <QuickOpenOverlay
      open
      stream={{ id: "str1", title: "oxplow" } as unknown as Stream}
      threadId="thr1"
      selectedFilePath={null}
      offers={[]}
      onClose={() => {}}
      onOpenFile={() => {}}
      onOpenPage={() => {}}
      onOpenSearchHit={() => {}}
    />,
  );
  fireEvent.change(view.getByPlaceholderText(/Search everything/), { target: { value: "d" } });
  await waitFor(() =>
    expect(searched.sort()).toEqual([
      ["d", "str1", "other"],
      ["d", "str1", "oxplow/command"],
      ["d", "str1", "oxplow/file"],
      ["d", "str1", "oxplow/page"],
    ]),
  );
});

const overlay = (handlers: { onOpenPage?: (id: string) => void; onOpenFile?: (path: string) => void; onOpenSearchHit?: (uri: string) => void } = {}) =>
  render(
    <QuickOpenOverlay
      open
      stream={{ id: "str1", title: "oxplow" } as unknown as Stream}
      threadId="thr1"
      selectedFilePath={null}
      offers={[]}
      onClose={() => {}}
      onOpenFile={(path) => handlers.onOpenFile?.(path)}
      onOpenPage={(ref) => handlers.onOpenPage?.(ref.id)}
      onOpenSearchHit={(hit) => handlers.onOpenSearchHit?.(hit.uri)}
    />,
  );

// Each group is headed; the last row opens every result on the Search page.
test("groups are headed and More results opens the Search page", async () => {
  const opened: string[] = [];
  const view = overlay({ onOpenPage: (id) => opened.push(id) });
  fireEvent.change(view.getByPlaceholderText(/Search everything/), { target: { value: "pick" } });
  await waitFor(() => view.getByTestId("launcher-group-Pages"));
  expect(view.getByTestId("launcher-group-Files")).not.toBeNull();
  expect(view.queryByTestId("launcher-group-Actions")).toBeNull();
  fireEvent.click(view.getByTestId("launcher-more"));
  expect(opened).toEqual([pageUri("search", { q: "pick" })]);
});

test("Cmd+Enter opens the Search page for what was typed; Enter takes the best match", async () => {
  const pages: string[] = [];
  const files: string[] = [];
  const view = overlay({ onOpenPage: (id) => pages.push(id), onOpenFile: (path) => files.push(path) });
  const input = view.getByPlaceholderText(/Search everything/);
  fireEvent.change(input, { target: { value: "pick" } });
  await waitFor(() => view.getByTestId("launcher-more"));
  fireEvent.keyDown(input, { key: "Enter", metaKey: true });
  expect(pages).toEqual([pageUri("search", { q: "pick" })]);
  // The exact file name beats the page that only holds the word, though
  // Pages come first.
  fireEvent.keyDown(input, { key: "Enter" });
  expect(files).toEqual(["pick"]);
});

// Enter takes the first hit for what was typed, never one still showing
// for an earlier query.
test("Enter before the search answers takes the answer's first hit", async () => {
  const opened: string[] = [];
  const view = render(
    <QuickOpenOverlay
      open
      stream={{ id: "str1", title: "oxplow" } as unknown as Stream}
      threadId="thr1"
      selectedFilePath={null}
      offers={[]}
      onClose={() => {}}
      onOpenFile={() => {}}
      onOpenPage={() => {}}
      onOpenSearchHit={(hit) => opened.push(hit.uri)}
    />,
  );
  const input = view.getByPlaceholderText(/Search everything/);
  fireEvent.change(input, { target: { value: "q-a" } });
  await waitFor(() => view.getByTestId("launcher-hit-oxplow:oxplow/thread?id=q-a"));
  fireEvent.change(input, { target: { value: "q-ab" } });
  fireEvent.keyDown(input, { key: "Enter" });
  await waitFor(() => expect(opened).toEqual(["oxplow:oxplow/thread?id=q-ab"]));
});

// `mock.module` outlives this file: put the real modules back for the files that run after it.
afterAll(() => {
  mock.module("../api.js", () => realApi);
});
