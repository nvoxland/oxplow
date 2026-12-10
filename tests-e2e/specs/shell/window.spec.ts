// @desktop-only: title bar names and the navigator
// What the window does today, pinned before App.tsx is split into hooks:
// stream and thread switching, the tab cap, resync after a dropped event
// socket, and who a tab open reaches. Each test asserts current behavior.
import { mkdirSync, writeFileSync } from "node:fs";
import { ipc, run, until, type Daemon } from "../../support/daemon.js";
import { expect, test, type Workspace } from "../../support/fixtures.js";
import { load, navigate, open, reload, shown, streamName, tabOf, threadName, tabsWith } from "../../support/ui.js";

const home = "oxplow:oxplow/page?page=e2e/home";
const second = "oxplow:oxplow/page?page=e2e/second";
const overview = "oxplow:oxplow/page?page=e2e/overview";

async function newThread(daemon: Workspace, title: string, stream = daemon.stream) {
  const made = await run<{ result: { id: string } }>(daemon, "oxplow.thread.create", { stream, title });
  return made.result.id;
}

test("switching stream shows that stream's thread and tabs, and back restores the first's", async ({ page, daemon }) => {
  await load(page);
  await open(page, daemon, home);
  const firstStream = (await streamName(page).textContent())!;
  const firstThread = (await threadName(page).textContent())!;

  const made = await run<{ result: { id: string } }>(daemon, "oxplow.stream.create", {
    title: "Other stream",
    source: "new",
    new_branch: "other-stream",
    start_point: "HEAD",
  });
  const [thread] = await ipc<{ id: string; title: string }[]>(daemon, "list_threads", { streamId: made.result.id });

  await page.getByTestId(`navigator-strip-stream-${made.result.id}`).click();
  // A click on the strip opens the navigator's overlay, which covers the strip.
  await expect(page.getByTestId("navigator-overlay")).toBeVisible();
  await expect(streamName(page)).toContainText("Other stream");
  await expect(threadName(page)).toHaveText(thread!.title);
  // The first thread's tab is not the second stream's.
  await expect(tabOf(page, home)).not.toBeVisible();
  await expect(shown(page, home)).toHaveCount(0);

  await page.getByTestId(`navigator-stream-row-${daemon.stream}`).click();
  await expect(streamName(page)).toHaveText(firstStream);
  await expect(threadName(page)).toHaveText(firstThread);
  await expect(tabOf(page, home)).toBeVisible();
  await expect(shown(page, home)).toHaveCount(1);
});

test("selecting a thread shows its own tabs, and the first thread returns with its active tab", async ({ page, daemon }) => {
  await load(page);
  await open(page, daemon, home);
  await open(page, daemon, second, { new_tab: true });
  const other = await newThread(daemon, "Second thread");

  await page.getByTestId(`navigator-strip-thread-${other}`).click();
  await expect(threadName(page)).toHaveText("Second thread");
  await expect(tabOf(page, home)).not.toBeVisible();
  await expect(tabOf(page, second)).not.toBeVisible();
  await open(page, daemon, overview, { new_tab: true });
  await expect(tabOf(page, overview)).toBeVisible();

  await page.getByTestId(`navigator-strip-thread-${daemon.thread}`).click();
  await expect(tabOf(page, home)).toBeVisible();
  await expect(tabOf(page, second)).toBeVisible();
  await expect(tabOf(page, overview)).not.toBeVisible();
  // `second` was the active tab when the thread was left.
  await expect(shown(page, second)).toHaveCount(1);
});

// MAX_PAGE_TABS is 15 and pinned tabs (an agent session's) are not counted:
// the 16th page closes the least recently used one.
test("past the tab cap the least recently used page tab closes and the session tab stays", async ({ page, daemon }) => {
  test.setTimeout(120_000);
  const cap = 15;
  // Wide enough that all the tabs fit the strip, which draws only those.
  await page.setViewportSize({ width: 3200, height: 900 });
  await load(page);
  await page.locator('[data-node="start"]').getByRole("button", { name: "Start a new session", exact: true }).click();
  const session = tabsWith(page, "oxplow:oxplow/agent_session?").first();
  await expect(session).toBeVisible();
  // The person's session takes the front once it is started, later than its
  // tab shows: a page opened before that would be behind it.
  await expect(shown(page, "oxplow:oxplow/agent_session?")).toHaveCount(1);

  // Distinct pages: one page with a param of its own each.
  const uris = Array.from({ length: cap + 1 }, (_, i) => `oxplow:oxplow/page?page=e2e/item&uri=cap-${String(i).padStart(2, "0")}`);
  for (const u of uris.slice(0, cap)) await open(page, daemon, u, { new_tab: true });
  // At the cap nothing has closed yet.
  await expect(tabOf(page, uris[0]!)).toBeVisible();

  await open(page, daemon, uris[cap]!, { new_tab: true });
  await expect(tabOf(page, uris[0]!)).not.toBeVisible();
  for (const u of uris.slice(1)) await expect(tabOf(page, u)).toBeVisible();
  await expect(session).toBeVisible();
});

// A file's tab opens once its buffer is read, and a tab opened meanwhile
// must not drop that buffer: opens made one after another each get a tab.
test("files opened one after another in new tabs each get a tab", async ({ page, daemon }) => {
  test.setTimeout(120_000);
  await page.setViewportSize({ width: 3200, height: 900 });
  mkdirSync(daemon.project, { recursive: true });
  const names = Array.from({ length: 14 }, (_, i) => `f${String(i).padStart(2, "0")}.txt`);
  for (const n of names) writeFileSync(`${daemon.project}/${n}`, `${n}\n`);
  await load(page);
  const uris = names.map((n) => `oxplow:oxplow/file?path=${n}`);
  for (const u of uris) await navigate(page, daemon, u, { new_tab: true });
  for (const u of uris) await expect(tabOf(page, u)).toBeVisible();
});

test("after the event socket drops and returns, the window shows what changed meanwhile", async ({ page, daemon }) => {
  // Every socket the page opens is kept, and while `hold` is set a new one
  // is pointed at a dead port, so the change is made with the window offline.
  await page.addInitScript(() => {
    const w = window as unknown as { __sockets: WebSocket[]; __hold: boolean };
    w.__sockets = [];
    w.__hold = false;
    const Real = window.WebSocket;
    window.WebSocket = class extends Real {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(w.__hold ? "ws://127.0.0.1:1/" : url, protocols);
        w.__sockets.push(this);
      }
    } as typeof WebSocket;
  });
  await load(page);
  const before = (await threadName(page).textContent())!;

  await page.evaluate(() => {
    const w = window as unknown as { __sockets: WebSocket[]; __hold: boolean };
    w.__hold = true;
    for (const s of w.__sockets) s.close();
  });
  await run(daemon, "oxplow.thread.rename", { thread: daemon.thread, title: `${before} renamed` });
  await page.evaluate(() => ((window as unknown as { __hold: boolean }).__hold = false));
  await expect(threadName(page)).toHaveText(`${before} renamed`);
});

// An agent's tab open carries its thread (`ClientCall.thread_id`) and lands
// in that thread's tabs, shown or not. A spec cannot make that call: the
// agent's identity is a session bearer only a launched agent holds. The
// person's `oxplow.tab.open` is the nearest: it has no thread, so it lands
// in the thread the window shows, and the other thread is untouched.
test("a person's tab open lands in the shown thread, not in another thread", async ({ page, daemon }) => {
  await load(page);
  const other = await newThread(daemon, "Other thread");
  await run(daemon, "oxplow.tab.open", { uri: second });
  await expect(tabOf(page, second)).toBeVisible();
  const title = (await threadName(page).textContent())!;

  await page.getByTestId(`navigator-strip-thread-${other}`).click();
  await expect(threadName(page)).toHaveText("Other thread");
  await expect(tabOf(page, second)).not.toBeVisible();
  await page.getByTestId(`navigator-strip-thread-${daemon.thread}`).click();
  await expect(threadName(page)).toHaveText(title);
  await expect(tabOf(page, second)).toBeVisible();
});

const visits = async (daemon: Daemon) =>
  (await ipc<{ rows: unknown[][] }>(daemon, "query_sql", {
    sql: "SELECT page_kind, page_id, label FROM v_page_visit ORDER BY visited_at, id",
  })).rows;

// The recorder skips the window's first commit (the restored startup tab),
// waits 250 ms before reading the strip's label, and drops a visit that is
// replaced inside that wait: each page is waited for in turn here, as a
// person's reading of it would.
test("a page's visit is recorded once, with the strip's label, and a view change is the same visit", async ({ page, daemon }) => {
  const rows = (...pages: [string, string][]) => pages.map(([kind, label]) => [kind, `oxplow:oxplow/page?page=${kind}`, label]);
  const recorded = async (count: number) => {
    await until(`${count} visits`, 15_000, async () => (await visits(daemon)).length >= count);
    return visits(daemon);
  };
  await load(page);
  await open(page, daemon, second);
  await expect(tabOf(page, second)).toContainText("Suite Second");
  expect(await recorded(1)).toEqual(rows(["e2e/second", "Suite Second"]));

  await open(page, daemon, home, { new_tab: true });
  await expect(tabOf(page, home)).toContainText("Suite Home");
  expect(await recorded(2)).toEqual(rows(["e2e/second", "Suite Second"], ["e2e/home", "Suite Home"]));

  // A view param pushes into the shown tab: the same page, so no new visit.
  await open(page, daemon, `${home}#mode=other`);
  await expect(shown(page, home)).toContainText("Suite home in other mode");

  await tabOf(page, second).click();
  await expect(shown(page, second)).toHaveCount(1);
  const all = await recorded(3);
  expect(all).toEqual(rows(["e2e/second", "Suite Second"], ["e2e/home", "Suite Home"], ["e2e/second", "Suite Second"]));
});

// The window reports its tabs to the daemon after a short debounce, so each
// read waits for the report to say what the window now shows. A person can
// read it with the agent's commands by naming the thread.
test("the tab report lists the strip's labels and its open page is the shown tab, the home tab while no tab is chosen", async ({ page, daemon }) => {
  type Tab = { tab: string; kind: string; title: string; selected: boolean };
  const listed = async () =>
    (await run<{ result: { tabs: Tab[] } }>(daemon, "oxplow.page.list_tabs", { thread: daemon.thread })).result.tabs;
  const openPage = async () =>
    (await run<{ result: { open: { pageId: string; kind: string } | null } }>(daemon, "oxplow.page.open", { thread_id: daemon.thread })).result.open;
  const selectedIs = (uri: string) => async () => (await listed()).find((t) => t.selected)?.tab === uri;
  const newSession = "oxplow:oxplow/page?page=new-session";

  await load(page);
  // Nothing chosen: the window shows the thread's home tab, its own New
  // Session tab, and that is the open page.
  await until("report of the first tab", 15_000, async () => (await listed()).length > 0);
  expect((await listed()).map((t) => [t.tab, t.selected])).toEqual([[newSession, true]]);
  expect(await openPage()).toMatchObject({ pageId: newSession });

  await open(page, daemon, second, { new_tab: true });
  await open(page, daemon, home, { new_tab: true });
  await until("report of the home tab", 15_000, selectedIs(home));

  const want = [
    [newSession, "New Session", false],
    [second, "Suite Second", false],
    [home, "Suite Home", true],
  ];
  const shape = (all: Tab[]) => JSON.stringify(all.map((t) => [t.tab, t.title, t.selected]));
  // The strip's labels reach the stored tabs with the next save.
  await until("the stored titles", 15_000, async () => shape(await listed()) === JSON.stringify(want));
  const tabs = await listed();
  expect(tabs.map((t) => [t.tab, t.title, t.selected])).toEqual(want);
  // Each title is the label the strip draws on that tab.
  for (const t of tabs) await expect(tabOf(page, t.tab)).toContainText(t.title);
  expect(await openPage()).toMatchObject({ pageId: home, kind: "e2e/home" });
});

// A device's tabs are the daemon's (`tab_session`), not the browser's: a
// reload brings them back, active tab and all.
test("a reload brings the device's tabs back from the daemon", async ({ page, daemon }) => {
  await load(page);
  await open(page, daemon, home);
  // The save that keeps the second tab: a reload before it would find the
  // daemon without it.
  const saved = page.waitForRequest(
    (r) => r.url().includes("/ipc/save_tab_session") && (r.postData() ?? "").includes("e2e/second"),
  );
  await open(page, daemon, second, { new_tab: true });
  await expect(tabOf(page, second)).toBeVisible();
  await (await saved).response();
  await reload(page);
  await expect(tabOf(page, home)).toBeVisible();
  await expect(tabOf(page, second)).toBeVisible();
});
