import { expect, test } from "bun:test";

import { createFailureStore, createInlineClaims } from "../commands/actionFailures.js";
import { createRunner } from "../commands/runForPerson.js";
import { IpcCallError } from "../ipc-error.js";
import type { FormStart, PageAction, VizRun } from "../tauri-bridge/generated/bindings.js";
import { skipSummary, rowMenuAction, bulkOffers, actionHelp, actionEnabled, actionOffered, offeredWholePage, drawnRow, openAfterAction, performVizAction, promptField, rowRecord, type VizActionDeps } from "./vizActions.js";

const run = { config: { id: "acme/prs" }, params: { repo: "x" } } as unknown as VizRun;
const action: PageAction = { id: "finish", label: "Finish", command: "acme.issue.transition", input: {}, row: false };

/** A runner whose record is the log: `error <label>: <message>`. */
function runnerTo(log: string[]) {
  return createRunner({
    report: async (e) => (log.push(`error ${e.label}: ${e.message}`), null),
    failures: createFailureStore(),
    claims: createInlineClaims(),
    now: () => 0,
  }).run;
}

function deps(fail?: Error, openPage: string | null = null) {
  const log: string[] = [];
  const d: VizActionDeps = {
    press: async (id, a, params, row, streamId, confirmed) => {
      log.push(`run ${id} ${a} ${JSON.stringify(params)} ${JSON.stringify(row)} ${streamId} ${confirmed}`);
      if (fail && !(confirmed && fail instanceof IpcCallError && fail.code === "NEEDS_CONFIRMATION")) throw fail;
      return { result: {}, command_run_id: 1, event_id: null, inverse: null };
    },
    toast: (m) => log.push(`toast ${m}`),
    run: runnerTo(log),
    openAfter: async (command, result) => {
      log.push(`open_after ${command} ${JSON.stringify(result)}`);
      return openPage;
    },
    openPage: (page, replace) => log.push(`${replace ? "replace with" : "open"} ${page}`),
  };
  return { d, log };
}

test("an action runs its command with the run's params and row", async () => {
  const { d, log } = deps();
  expect(await performVizAction(action, run, { id: 7 }, "str1", false, d)).toBe("done");
  expect(log).toEqual([
    `run acme/prs finish {"repo":"x"} {"id":7} str1 false`,
    "toast ✓ Finish",
    "open_after acme.issue.transition {}",
  ]);
});

test("an action whose command names a page to open opens it once it ran", async () => {
  const { d, log } = deps(undefined, "oxplow:oxplow/knowledge?id=lib&store=oxwiki");
  expect(await performVizAction(action, run, null, null, false, d)).toBe("done");
  expect(log.slice(-2)).toEqual([`open_after acme.issue.transition {}`, "open oxplow:oxplow/knowledge?id=lib&store=oxwiki"]);
});

const done = { result: {}, command_run_id: 1, event_id: null, inverse: null };

test("`then: replace` opens the page in place of the viz's page", async () => {
  const { d, log } = deps(undefined, "oxplow:oxplow/task?id=tsk9&provider=oxtask");
  await openAfterAction({ ...action, then: "replace" }, done, d);
  expect(log.at(-1)).toBe("replace with oxplow:oxplow/task?id=tsk9&provider=oxtask");
});

test("`then: stay` opens nothing, without asking where", async () => {
  const { d, log } = deps(undefined, "oxplow:oxplow/task?id=tsk9&provider=oxtask");
  await openAfterAction({ ...action, then: "stay" }, done, d);
  expect(log).toEqual([]);
});

test("`then: close` closes the viz's page, without asking where", async () => {
  const { d, log } = deps(undefined, "oxplow:oxplow/task?id=tsk9&provider=oxtask");
  const closed: string[] = [];
  await openAfterAction({ ...action, then: "close" }, done, { ...d, closePage: () => closed.push("closed") });
  expect(closed).toEqual(["closed"]);
  expect(log).toEqual([]);
});

test("a command that names no page opens nothing, and a refusal to bind is recorded", async () => {
  const quiet = deps();
  await openAfterAction(action, { result: {}, command_run_id: 1, event_id: null, inverse: null }, quiet.d);
  expect(quiet.log).toEqual([`open_after ${action.command} {}`]);
  const { d, log } = deps();
  d.openAfter = async () => {
    throw new Error("its result has no `page` to open");
  };
  await openAfterAction(action, { result: {}, command_run_id: 1, event_id: null, inverse: null }, d);
  expect(log).toEqual([`error Finish: its result has no \`page\` to open`]);
});

test("a command that asks returns what it asks about, then runs confirmed", async () => {
  const { d, log } = deps(
    new IpcCallError("`x` needs confirmation", "NEEDS_CONFIRMATION", null, ["process — runs programs"]),
  );
  expect(await performVizAction(action, run, null, null, false, d)).toEqual({ confirm: ["process — runs programs"] });
  expect(await performVizAction(action, run, null, null, true, d)).toBe("done");
  expect(log.filter((l) => l.startsWith("error"))).toEqual([]);
});

test("a refusal is recorded as the action's failure", async () => {
  const { d, log } = deps(new IpcCallError("denied: viz", "DENIED"));
  expect(await performVizAction(action, run, null, null, false, d)).toBe("failed");
  expect(log.at(-1)).toBe("error Finish: denied: viz");
});

test("rowRecord maps columns to the row's values", () => {
  expect(rowRecord(["id", "title"], [7, "x"])).toEqual({ id: 7, title: "x" });
});

test("a row action with `when` is offered only on rows where that column is truthy", () => {
  const enable = { ...action, row: true, when: "can_enable" } as PageAction;
  expect(actionOffered(enable, { can_enable: 1 })).toBe(true);
  expect(actionOffered(enable, { can_enable: 0 })).toBe(false);
  expect(actionOffered(enable, { can_enable: null })).toBe(false);
  expect(actionOffered(enable, { can_enable: "" })).toBe(false);
  expect(actionOffered(enable, {})).toBe(false);
  expect(actionOffered({ ...action, row: true } as PageAction, {})).toBe(true);
});

// An action whose command can be undone says so: the toast offers Undo, as
// it does for a command a person runs from the launcher.
test("an undoable action's toast offers Undo, which undoes the run as the person", async () => {
  const log: string[] = [];
  const undoable = { result: {}, command_run_id: 7, event_id: null, inverse: { name: "oxplow.agent_session.close", input: {} } } as never;
  const d: VizActionDeps = {
    press: async () => undoable,
    toast: (m, undo) => {
      log.push(`toast ${m} ${undo ? "with undo" : "without"}`);
      undo?.();
    },
    undo: async (commandRunId) => {
      log.push(`undo ${commandRunId}`);
    },
    run: runnerTo([]),
    openAfter: async () => null,
    openPage: () => {},
  };
  await performVizAction(action, run, null, null, false, d);
  expect(log).toEqual(["toast ✓ Finish with undo", "undo 7"]);
});

// A form action whose form, less its fixed fields, is one text field is a
// prompt strip at the top of the viz; anything else is a slideover.
function start(properties: Record<string, unknown>, extra: Partial<FormStart> = {}): FormStart {
  return {
    command: { id: "c", input_schema: { type: "object", required: ["uri"], properties } },
    values: {},
    fixed: [],
    fields: null,
    choices: {},
    subfields: {},
    reads: [],
    ...extra,
  } as unknown as FormStart;
}

test("promptField is the one text field a form asks for, when that is all it asks", () => {
  expect(promptField(start({ to: { type: "string", description: "The new path" } }))?.key).toBe("to");
  expect(promptField(start({ uri: { type: "string" }, to: { type: "string" } }, { fixed: ["uri"] }))?.key).toBe("to");
  expect(promptField(start({ uri: { type: "string" }, title: { type: "string" }, notes: { type: "string" } }, { fields: ["title"] }))?.key).toBe("title");
});

test("promptField is null for more than one field, a fixed one, or a field that isn't text", () => {
  expect(promptField(start({ a: { type: "string" }, b: { type: "string" } }))).toBeNull();
  expect(promptField(start({ uri: { type: "string" } }, { fixed: ["uri"] }))).toBeNull();
  expect(promptField(start({ decision: { type: "string", enum: ["fix", "wontfix"] } }))).toBeNull();
  expect(promptField(start({ body: { type: "string", contentMediaType: "text/markdown" } }))).toBeNull();
  expect(promptField(start({ n: { type: "integer" } }))).toBeNull();
  // A field picked from a list is a select, which only the slideover draws.
  expect(promptField(start({ session: { type: "string" }, conversation: { type: "string" } }, { fixed: ["session"], choices: { conversation: [{ value: "c1", label: "One", group: null }] } }))).toBeNull();
});

// A secret (the schema's `writeOnly`, or a form field that says `secret`)
// is still one text field, masked and never required: blank keeps the
// saved one.
test("promptField says when its field is a secret", () => {
  expect(promptField(start({ value: { type: "string", writeOnly: true } }))).toMatchObject({ key: "value", secret: true });
  expect(promptField(start({ value: { type: "string" } }, { fields: [{ name: "value", secret: true }] }))).toMatchObject({ key: "value", secret: true });
  expect(promptField(start({ to: { type: "string" } }))).toMatchObject({ key: "to", secret: false });
});

test("a whole-page action is offered as a button; one over the viz's one row only while it has exactly one and `when` holds", () => {
  const result = (rows: Array<Array<string | number | null>>) => ({ columns: ["title", "open"], rows }) as unknown as VizRun["result"];
  const plain: PageAction = { ...action };
  const oneRow: PageAction = { ...action, oneRow: true, when: "open" };
  // A row, group or edit action is not a whole-page button.
  expect(offeredWholePage({ ...action, row: true }, result([]))).toBe(false);
  expect(offeredWholePage({ ...action, group: "x" }, result([]))).toBe(false);
  expect(offeredWholePage({ ...action, edit: true }, result([]))).toBe(false);
  // An ordinary button needs no rows.
  expect(offeredWholePage(plain, result([]))).toBe(true);
  expect(offeredWholePage(plain, result([["a", 1], ["b", 1]]))).toBe(true);
  // One over all the rows (a Clear) needs some.
  expect(offeredWholePage({ ...action, all: true }, result([]))).toBe(false);
  expect(offeredWholePage({ ...action, all: true }, result([["a", 1]]))).toBe(true);
  // The one-row action needs exactly one row, with its `when` truthy.
  expect(offeredWholePage(oneRow, result([["a", 1]]))).toBe(true);
  expect(offeredWholePage(oneRow, result([["a", 0]]))).toBe(false);
  expect(offeredWholePage(oneRow, result([]))).toBe(false);
  expect(offeredWholePage(oneRow, result([["a", 1], ["b", 1]]))).toBe(false);
  // Without a `when` it is offered on any single row.
  expect(offeredWholePage({ ...oneRow, when: null }, result([["a", 0]]))).toBe(true);
});

test("an `open` action opens the URI the press answered, with no toast, undo or open_after", async () => {
  const log: string[] = [];
  const d: VizActionDeps = {
    press: async () => ({ result: { opened: "oxplow:oxplow/file?path=a.rs" }, command_run_id: null, event_id: null, inverse: null }),
    toast: (m) => log.push(`toast ${m}`),
    undo: async () => {},
    run: runnerTo(log),
    openAfter: async () => {
      log.push("open_after");
      return null;
    },
    openPage: (page, replace) => log.push(`${replace ? "replace with" : "open"} ${page}`),
  };
  const open: PageAction = { ...action, command: null, open: "current_uri" };
  expect(await performVizAction(open, run, null, null, false, d)).toBe("done");
  expect(log).toEqual(["open oxplow:oxplow/file?path=a.rs"]);
  // An answer without a URI is the action's failure.
  const none: VizActionDeps = { ...d, press: async () => ({ result: {}, command_run_id: null, event_id: null, inverse: null }) };
  expect(await performVizAction(open, run, null, null, false, none)).toBe("failed");
});

test("actionHelp is the page's help, else nothing", () => {
  expect(actionHelp({ ...action, help: "Pull the stream's branch." })).toBe("Pull the stream's branch.");
  expect(actionHelp({ ...action, help: null })).toBe("");
  expect(actionHelp({ ...action, command: null, open: "current_uri" })).toBe("");
});

test("an action whose result names a thing offers an Open link to it", async () => {
  const log: string[] = [];
  const d: VizActionDeps = {
    press: async () => ({ result: { uri: "task:t1" }, command_run_id: null, event_id: null, inverse: null }),
    toast: (m, _undo, open) => {
      log.push(`toast ${m} ${open ? "with open" : "without"}`);
      open?.();
    },
    run: runnerTo([]),
    openAfter: async () => null,
    openPage: (page) => log.push(`open ${page}`),
  };
  await performVizAction(action, run, null, "str1", false, d);
  expect(log).toEqual(["toast ✓ Finish with open", "open task:t1"]);
});

test("a button with `enabled` is enabled only while that column of the one row is truthy", () => {
  const push = { enabled: "can_push" } as Parameters<typeof actionEnabled>[0];
  const result = (v: number) => ({ columns: ["can_push"], rows: [[v]] });
  expect(actionEnabled(push, result(1))).toBe(true);
  expect(actionEnabled(push, result(0))).toBe(false);
  expect(actionEnabled({ enabled: null } as Parameters<typeof actionEnabled>[0], result(0))).toBe(true);
});

test("a point action whose row nothing answers says it was skipped, and is not a failure", async () => {
  const { d, log } = deps();
  const skipping: VizActionDeps = {
    ...d,
    press: async () => ({ result: { skipped: "nothing answers `oxplow/task.move` for this item" }, command_run_id: null, event_id: null, inverse: null }),
  };
  const point: PageAction = { id: "mark", label: "Mark", command: null, point: "oxplow/task.move", input: {}, row: true } as PageAction;
  expect(await performVizAction(point, run, { id: 1 }, null, false, skipping)).toEqual({ skipped: "nothing answers `oxplow/task.move` for this item" });
  expect(log).toEqual([]);
});

test("a run says how many of its rows were skipped", () => {
  expect(skipSummary("Mark", ["nothing answers it"], 1)).toBe("Mark: skipped — nothing answers it");
  expect(skipSummary("Mark", ["nothing answers it", "nothing answers it"], 5)).toBe("Mark: 2 of 5 skipped — nothing answers it");
});

test("a drag action is not a row menu action: a menu press sends no drop", () => {
  const reorder = { id: "reorder", label: "Reorder", command: "oxplow.tasks.reorder", input: {}, row: true, drag: true } as PageAction;
  expect(rowMenuAction(reorder)).toBe(false);
  expect(rowMenuAction({ ...reorder, drag: false })).toBe(true);
});

test("a drag action is never a bulk button: it runs on a drop", () => {
  const base = { label: "X", command: "oxplow.tasks.x", input: {}, row: true } as PageAction;
  const mark = { ...base, id: "mark", bulk: true } as PageAction;
  const reorder = { ...base, id: "reorder", bulk: true, drag: true } as PageAction;
  const rows = [{ id: 1 }];
  expect(bulkOffers([mark, reorder], rows).map((o) => o.action.id)).toEqual(["mark"]);
  expect(bulkOffers([reorder], rows)).toEqual([]);
});

test("a button that reads the one row presses on the row drawn; others on none", () => {
  const one = { columns: ["t"], rows: [["a"]] };
  expect(drawnRow({ oneRow: true }, one)).toEqual({ t: "a" });
  expect(drawnRow({ oneRow: false }, one)).toBeNull();
  expect(drawnRow({ oneRow: true }, { columns: ["t"], rows: [["a"], ["b"]] })).toBeNull();
  expect(drawnRow({ oneRow: true }, undefined)).toBeNull();
});
