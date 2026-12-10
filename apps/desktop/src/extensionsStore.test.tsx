import { afterAll, afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, render, waitFor } from "@testing-library/react";

// One load of the extensions (the main worktree's, for every stream),
// shared by every component that reads them while any is mounted, and one
// reload when they change.

const realApi = await import("./api.js");
const pristineApi = { ...realApi };
let loads = 0;
let names = ["a"];
let lastArgs: unknown[] = [];
/** While set, a load answers once it resolves. */
let held: Promise<void> | null = null;
const listeners: Array<(e: Record<string, unknown>) => void> = [];
mock.module("./api.js", () => ({
  ...realApi,
  listExtensions: async (...args: unknown[]) => {
    loads++;
    lastArgs = args;
    await held;
    return names.map((name) => ({ name, enabled: true, ui: { slots: [], commands: [], decorators: [] } }));
  },
  subscribeOxplowEvents: (l: (e: Record<string, unknown>) => void) => {
    listeners.push(l);
    return () => listeners.splice(listeners.indexOf(l), 1);
  },
}));
const { reloadExtensions, useExtensions } = await import("./extensionsStore.js");
const { MissingPage } = await import("./pages/MissingPage.js");

afterEach(() => {
  cleanup();
  loads = 0;
  names = ["a"];
  held = null;
});

function Names({ id }: { id: string }) {
  const exts = useExtensions();
  return <div data-testid={id}>{exts === null ? "…" : exts.map((e) => e.name).join(",")}</div>;
}

test("every reader shares one load and one event subscription", async () => {
  const view = render(
    <>
      <Names id="one" />
      <Names id="two" />
      <Names id="three" />
    </>,
  );
  await waitFor(() => expect(view.getByTestId("three").textContent).toBe("a"));
  expect(view.getByTestId("one").textContent).toBe("a");
  expect(loads).toBe(1);
  expect(lastArgs).toEqual([]);
  expect(listeners.length).toBe(1);
});

test("a change to the extensions reloads them once for every reader", async () => {
  const view = render(
    <>
      <Names id="one" />
      <Names id="two" />
    </>,
  );
  await waitFor(() => expect(view.getByTestId("two").textContent).toBe("a"));
  names = ["a", "b"];
  act(() => listeners.forEach((l) => l({ kind: "configChanged" })));
  await waitFor(() => expect(view.getByTestId("one").textContent).toBe("a,b"));
  expect(view.getByTestId("two").textContent).toBe("a,b");
  expect(loads).toBe(2);
});

test("nothing is kept once no reader is mounted", async () => {
  const view = render(<Names id="one" />);
  await waitFor(() => expect(view.getByTestId("one").textContent).toBe("a"));
  view.unmount();
  expect(listeners.length).toBe(0);
  names = ["c"];
  const again = render(<Names id="one" />);
  await waitFor(() => expect(again.getByTestId("one").textContent).toBe("c"));
});

/** Loads answer when the returned function is called. */
function hold(): () => Promise<void> {
  let release!: () => void;
  held = new Promise<void>((r) => (release = r));
  return () => act(async () => {
    release();
    await new Promise((r) => setTimeout(r, 0));
  });
}

test("a reload ends once the newest list is shown, and those asked for together are one load", async () => {
  const view = render(<Names id="one" />);
  await waitFor(() => expect(view.getByTestId("one").textContent).toBe("a"));
  const answer = hold();
  names = ["a", "b"];
  let ended = 0;
  act(() => {
    void reloadExtensions().then(() => ended++);
    void reloadExtensions().then(() => ended++);
  });
  expect(loads).toBe(2);
  // A change meanwhile loads again: the reload ends with that answer.
  act(() => listeners.forEach((l) => l({ kind: "extensionsChanged" })));
  expect(loads).toBe(3);
  expect(ended).toBe(0);
  await answer();
  expect(ended).toBe(2);
  expect(view.getByTestId("one").textContent).toBe("a,b");
});

// A page just made opens as its command answers, before the window has read
// the extensions again: until it has, nothing says the page is missing.
test("a page is called missing only once the extensions were read again", async () => {
  const view = render(<Names id="one" />);
  await waitFor(() => expect(view.getByTestId("one").textContent).toBe("a"));
  const answer = hold();
  view.rerender(
    <>
      <Names id="one" />
      <MissingPage page={{ namespace: "my_pages", page: "numbats", params: {} } as never} />
    </>,
  );
  expect(loads).toBe(2);
  expect(view.queryByText("No such page")).toBeNull();
  expect(view.getByText(/Loading/)).toBeTruthy();
  await answer();
  expect(view.getByText("No such page")).toBeTruthy();
});

// `mock.module` is process-wide: put the real module back so the files that
// run after this one don't see this file's extensions.
afterAll(() => {
  mock.module("./api.js", () => pristineApi);
});
