/// A viz's actions (P6.B1): each declares a command, run as the page
/// acting for the person who pressed it — so it asks for confirmation when
/// the command does, and grants no power the person lacks. Copy is the
/// page's (`page_text`), Add to Context its menu's. See
/// `.context/extensions-pages.md`.
import { fieldsOf, secretFields, shownFields, type Field } from "../components/SchemaForm/schemaFormModel.js";
import type { Runner } from "../commands/runForPerson.js";
import type { CommandOutcome, Drop, FormStart, PageAction, VizRun, SqlCell } from "../tauri-bridge/generated/bindings.js";
import { ranMessage, resultUri } from "../commandToast.js";

export interface VizActionDeps {
  /** Press it on the page run the viz is in. */
  press(
    id: string,
    action: string,
    params: Record<string, SqlCell>,
    row: Record<string, SqlCell> | null,
    streamId: string | null,
    confirmed: boolean,
    /** Where the dragged row landed, for a drag action. */
    drop?: Drop | null,
    /** The `value` of the option pressed, for an action with options. */
    option?: string | null,
  ): Promise<CommandOutcome>;
  /** A toast; with `undo`, it offers Undo. */
  toast(message: string, undo?: () => Promise<unknown>, open?: () => void): void;
  /** Undo the run recorded as `commandRunId`, as the person. */
  undo(commandRunId: number): Promise<unknown>;
  /** The person's runner (`commands/runForPerson.ts`): a failure is
   *  recorded once and shows beside `anchor`'s control. */
  run: Runner["run"];
  /** The control the action was pressed from (`actionAnchor`). */
  anchor?: string;
  /** The page the command opens after a run with `result` (its
   *  `ui.open_after`, bound by the server), or null. */
  openAfter(command: string, result: unknown): Promise<string | null>;
  /** Open `page` from the viz's page; `replace`: in its place, the viz's
   *  page leaving history. */
  openPage(page: string, replace: boolean): void;
  /** Close the viz's page (`then: close`). */
  closePage?(): void;
}

/** What pressing an action came to: it ran, the command asks the person
 *  first (press again confirmed; `confirm` is what it asks about beyond
 *  itself, one line each), or it failed (recorded). */
export type VizActionOutcome = "done" | { confirm: string[] } | { skipped: string } | "failed";

/** What a run says of the rows nothing answered: the one's why, or how many
 *  of the run's rows were skipped. */
export function skipSummary(label: string, why: string[], total: number): string {
  return total === 1 ? `${label}: skipped — ${why[0]}` : `${label}: ${why.length} of ${total} skipped — ${why[0]}`;
}

/** What one run of an action says once it's done. */
export interface RanToast {
  message: string;
  undo?: () => Promise<unknown>;
  open?: () => void;
}

/** What the runs of one press say together: one run's own toast; several
 *  runs' as one, with how many, whose Undo takes every one back, the last
 *  first. Null when none ran. */
export function ranTogether(ran: RanToast[]): RanToast | null {
  const last = ran.at(-1);
  if (!last) return null;
  if (ran.length === 1) return last;
  const undos = ran.flatMap((r) => (r.undo ? [r.undo] : [])).reverse();
  return {
    message: `${last.message} (${ran.length})`,
    ...(undos.length > 0
      ? {
          undo: async () => {
            for (const undo of undos) await undo();
          },
        }
      : {}),
  };
}

/** A row as its column → value map (what a row action binds `{{row.*}}`
 *  to). */
export function rowRecord(columns: string[], row: SqlCell[]): Record<string, SqlCell> {
  const out: Record<string, SqlCell> = {};
  columns.forEach((c, i) => {
    out[c] = row[i] ?? null;
  });
  return out;
}

/** Whether row action `action` is offered on `row`: always, unless its
 *  `when` names a column, which must then be truthy there (not null, 0,
 *  `""` or false). The server refuses it on any other row too. */
export function actionOffered(action: PageAction, row: Record<string, SqlCell>): boolean {
  if (!action.when) return true;
  return truthyCell(row[action.when]);
}

/** Whether `action` is one of a row's own actions (its menu, a click, its
 *  key): a row action, not an editor's Save, not one a form action's
 *  `also` shows in its form only (`inForm`), and not a drag action, which
 *  runs on a drop (a menu press or click sends none). */
export function rowMenuAction(action: PageAction): boolean {
  return action.row && !action.edit && !action.inForm && !action.drag;
}

/** The bulk actions (`bulk: true`) the marked rows are offered: an action
 *  any of them is offered (`when`), run on those. Never a drag action: it
 *  runs on a drop, not a button. */
export function bulkOffers(
  actions: readonly PageAction[],
  marked: Record<string, SqlCell>[],
): { action: PageAction; rows: Record<string, SqlCell>[] }[] {
  return actions
    .filter((a) => a.bulk && !a.drag)
    .map((action) => ({ action, rows: marked.filter((r) => actionOffered(action, r)) }))
    .filter((o) => o.rows.length > 0);
}

/** The actions form action `action`'s `also` names, as buttons in its form:
 *  those of `actions` offered on `row` (`when`), in `also`'s order. */
export function formAlso(action: PageAction, actions: readonly PageAction[], row: Record<string, SqlCell> | null): PageAction[] {
  return (action.also ?? []).flatMap((id) => {
    const other = actions.find((a) => a.id === id);
    if (!other) return [];
    return row === null || actionOffered(other, row) ? [other] : [];
  });
}

/** A cell that counts as true for a `when`: not null, 0, `""` or false. */
export function truthyCell(v: SqlCell | undefined): boolean {
  return v !== null && v !== undefined && v !== 0 && v !== "" && v !== false;
}

/** Whether whole-page action `action` is offered as a button over `result`:
 *  not a row, group or edit action (those live on rows, headings and the
 *  editor); an ordinary button always; one that names the viz's one row
 *  (`oneRow`: `when` or `{{row.*}}`) only while the result has exactly one
 *  row and, if it has a `when`, that column is truthy on it. The server
 *  reads and checks the same row when it runs. */
export function offeredWholePage(action: PageAction, result: Pick<VizRun["result"], "columns" | "rows">): boolean {
  if (action.row || action.group || action.edit || action.inForm) return false;
  if (action.all) return result.rows.length > 0;
  if (!action.oneRow) return true;
  if (result.rows.length !== 1) return false;
  return actionOffered(action, rowRecord(result.columns, result.rows[0]!));
}

/** The row a whole-page button presses on: the one row the viz drew, for an
 *  action that reads it (`oneRow`), so the server runs it only if it still
 *  holds that row; none for any other action. */
export function drawnRow(action: Pick<PageAction, "oneRow">, result: Pick<VizRun["result"], "columns" | "rows"> | undefined): Record<string, SqlCell> | null {
  if (!action.oneRow || !result || result.rows.length !== 1) return null;
  return rowRecord(result.columns, result.rows[0]!);
}

/** Whether a button `offeredWholePage` can be pressed now: it has no
 *  `enabled`, or that column of the viz's one row is truthy. The server
 *  checks the same when it runs. */
export function actionEnabled(action: Pick<PageAction, "enabled">, result: Pick<VizRun["result"], "columns" | "rows">): boolean {
  if (!action.enabled) return true;
  const only = result.rows.length === 1 ? result.rows[0] : undefined;
  return only !== undefined && truthyCell(rowRecord(result.columns, only)[action.enabled]);
}

/** What an action is pressed on: the viz (only its id) and the params it
 *  ran with. A page file's whole-page actions are pressed on its page. */
export interface ActionTarget {
  config: Pick<VizRun["config"], "id">;
  params: Record<string, SqlCell>;
}

/** What a button's hover says: its command's summary, in words. Nothing
 *  when there is none (a command's id tells a person nothing). */
export function actionHelp(action: Pick<PageAction, "help">): string {
  return action.help ?? "";
}

export async function performVizAction(
  action: PageAction,
  run: ActionTarget,
  row: Record<string, SqlCell> | null,
  streamId: string | null,
  confirmed: boolean,
  deps: VizActionDeps,
  drop: Drop | null = null,
  option: string | null = null,
): Promise<VizActionOutcome> {
  const ran = await deps.run(
    action.label,
    async () => {
      const outcome = await deps.press(run.config.id, action.id, run.params, row, streamId, confirmed, drop, option);
      // An `open` action ran nothing: it says the URI to open, as a link does.
      if (action.open) {
        const uri = (outcome.result as { opened?: unknown } | null)?.opened;
        if (typeof uri !== "string") throw new Error(`${action.label}: the row has no URI to open`);
      }
      return outcome;
    },
    { anchor: deps.anchor, ...(action.command ? { command: action.command } : {}) },
  );
  if ("failure" in ran) {
    const failure = ran.failure;
    if (failure.kind === "confirm" && !confirmed) return { confirm: failure.details };
    return failure.kind === "cancelled" ? "done" : "failed";
  }
  const outcome = ran.value;
  if (action.open) {
    deps.openPage((outcome.result as { opened: string }).opened, false);
    return "done";
  }
  // A point action whose row nothing answers ran nothing: it says why.
  const skipped = (outcome.result as { skipped?: unknown } | null)?.skipped;
  if (action.point && typeof skipped === "string") {
    return { skipped };
  }
  // A run that came back undoable offers its Undo.
  const commandRunId = outcome.inverse && outcome.command_run_id != null ? outcome.command_run_id : null;
  const uri = resultUri(outcome.result);
  deps.toast(
    ranMessage(action.label, outcome.result),
    commandRunId === null ? undefined : () => deps.run(`Undo ${action.label}`, () => deps.undo(commandRunId)),
    uri === null ? undefined : () => deps.openPage(uri, false),
  );
  await openAfterAction(action, outcome, deps);
  return "done";
}

/** The key a page's action shows its failure by (`useActionAnchor`): its
 *  button on that page. */
export function actionAnchor(page: string, action: string): string {
  return `viz/${page}/${action}`;
}

/** A command that declares where a person goes after it (`ui.open_after`)
 *  takes them there from a viz action too, as it does from a command
 *  offer — as the action's `then` says: `open` (Back returns), `replace`
 *  (the viz's page leaves history), `stay` (nothing opens) or `close`
 *  (the viz's page closes). A page the
 *  result can't name is the action's failure. */
export async function openAfterAction(
  action: Pick<PageAction, "label" | "command" | "then">,
  outcome: CommandOutcome,
  deps: Pick<VizActionDeps, "openAfter" | "openPage" | "closePage" | "run" | "anchor">,
): Promise<void> {
  if (action.then === "stay") return;
  if (action.then === "close") {
    deps.closePage?.();
    return;
  }
  const page = await deps.run(action.label, () => deps.openAfter(action.command ?? "", outcome.result), { anchor: deps.anchor });
  if (page.ok && page.value) deps.openPage(page.value, action.then === "replace");
}

/** The one text field a form action's form asks for, when that is all it
 *  asks (its fields, narrowed to `start.fields` when set, less the fixed
 *  ones): such a form is a prompt strip at the top of the viz, not a
 *  slideover. Anything else — two fields, a choice, a field picked from a
 *  list (`choices`), markdown — is null.
 *  `secret`: the field is a secret (`secretFields`), masked and never
 *  required. */
export function promptField(start: FormStart): (Field & { secret: boolean }) | null {
  const schema = start.command.input_schema as Record<string, unknown>;
  const all = fieldsOf(schema);
  const specs = start.fields ? shownFields(start.fields) : null;
  const listed = specs ? specs.flatMap((spec) => all.find((f) => f.path === spec.name) ?? []) : all;
  const fixed = new Set(start.fixed);
  const editable = listed.filter((f) => !fixed.has(f.path));
  const only = editable.length === 1 ? editable[0]! : null;
  // A field picked from a list is a select: the slideover's, never a strip.
  if (only && start.choices?.[only.path]) return null;
  return only?.kind === "text" ? { ...only, secret: secretFields(schema, specs).has(only.path) } : null;
}
