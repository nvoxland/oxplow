import { useAppPreference } from "../prefs/remembered.js";
import { Menu as MenuGlyph } from "lucide-react";
import { SettingsViz } from "./SettingsViz.js";
import { useCollapsedSet, useDraft, type CollapsedSet } from "../tabs/useViewParam.js";
import { Approvals } from "../kit/Approvals.js";
import type { PickedRow } from "../pages/railGroups.js";
import { Fragment, useEffect, useId, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { commandOpenAfter, undoCommand, type VizRun, type SqlCell } from "../api.js";
import { FormSourceContext, useFormSource, type FormSource } from "./formSource.js";
import { useVizPages } from "./vizPages.js";
import { VizActionRunnerContext, useVizActionRunner, type VizActionRunner } from "./vizActionRunner.js";
import type { ActionOption, ActionOptions } from "./vizModel.js";
import { inLaneOrder, laneLayout, parentsOf } from "./lanes.js";
import { LaneCell, lanesWidth } from "./LaneCell.js";
import { TabModal } from "../components/TabModal.js";
import { InlinePromptStrip } from "../components/InlinePromptStrip.js";
import type { FormStart } from "../tauri-bridge/generated/bindings.js";
import type { Drop, PageAction as DeclaredPageAction } from "../tauri-bridge/generated/bindings.js";
import { DailyBarChart } from "../components/Analytics/DailyBarChart.js";
import { TrendChart } from "../components/charts/TrendChart.js";
import { SpansViz } from "./SpansViz.js";
import { HierarchyViz, type LeafAct } from "./HierarchyViz.js";
import { WalkthroughViz } from "./WalkthroughViz.js";
import { PagerViz } from "./PagerViz.js";
import { GraphViz } from "./GraphViz.js";
import { MatrixViz } from "./MatrixViz.js";
import type { ChartMarks, MarkMenu } from "../components/charts/chartMarks.js";
import { rangeValue, resolveRange } from "../kit/rangePresets.js";
import { Sparkline } from "../components/Sparkline.js";
import { formatFullDateTime, formatMetricValue, formatMetricValueExact } from "../components/format.js";
import { MarkdownViz } from "./MarkdownViz.js";
import { Markdown } from "../components/Markdown/Markdown.js";
import { DiffPane } from "../components/Diff/DiffPane.js";
import { CommandConfirm } from "../components/CommandConfirm.js";
import { ResultCompleteness } from "./ResultCompleteness.js";
import { useFormSubmit } from "./useFormSubmit.js";
import { SchemaForm } from "../components/SchemaForm/SchemaForm.js";
import { shownFields, withSubfields, type Drafts, type Field } from "../components/SchemaForm/schemaFormModel.js";
import { NO_READS, useRerunOnChange } from "./rerun.js";
import { RouteLink, routeDispatch } from "../tabs/RouteLink.js";
import { linkOrigins } from "./linkOrigin.js";
import { pointerMoved, useListNav } from "../kit/useListNav.js";
import { parseUri, typeOf } from "../uri/uri.js";
import { openRefInWindow } from "../tabs/openRef.js";
import { useOptionalPageNavigation } from "../tabs/PageNavigationContext.js";
import type { TabRef } from "../tabs/tabState.js";
import {
  barRows,
  cellLinkRef,
  linkTargetId,
  type LinkTarget,
  displayColumns,
  formatCell,
  columnWrap,
  hunkRows,
  sectionRows,
  itemList,
  isTimestamp,
  markParts,
  limitRows,
  lineSeries,
  rowContext,
  rowDepth,
  rowEdge,
  nestRows,
  type RowNest,
  foldedAway,
  rowEmphasized,
  rowRevealed,
  rowGroups,
  capGroups,
  rowRef,
  rowOpenInRef,
  sparklineValues,
  stepItems,
  timelineEntries,
  treeNodes,
  lazyTreeNodes,
  revealedTreeNodes,
  markList,
  lazyTreeProblem,
  drawnTreeRows,
  codeRows,
  mediaRows,
  diffRow, editorRow,
  type BranchRun,
  type DisplayColumn,
  type RowGroup,
  type StepStatus,
  type TreeNode,
  sourceValue,
  snippetParts,
  pagerState,
} from "./vizModel.js";
import { addToContext } from "../contextBasket.js";
import { useContextMenu, type MenuItems } from "../components/useRowContextMenu.js";
import type { MenuItem } from "../menu.js";
import { refCommandMenuItems, useRefOffers } from "../components/refCommands.js";
import { FILES_TREE_PAGE, openInForRef, withLinkOffers } from "../openIn.js";
import { safeColor } from "../components/decorators.js";
import { useDecorations } from "../components/useDecorations.js";
import { RefBadge } from "../components/RefBadge.js";
import { CustomComponentViz } from "./CustomComponentViz.js";
import type { HostedView } from "./hostedView.js";
import { EditorViz } from "./EditorViz.js";
import { TerminalViz } from "./TerminalViz.js";
import { CodeViz } from "./CodeViz.js";
import { MediaViz } from "./MediaViz.js";
import { DiffViz } from "./DiffViz.js";
import { DataTable, type DataColumn, type RowProps } from "../kit/DataTable.js";
import { Facts } from "../kit/Facts.js";
import { DelayedLoading } from "../kit/useDelayed.js";
import { ItemsCell } from "./ItemsCell.js";
import { MarksCell } from "./MarksCell.js";
import { useCoarsePointer } from "../coarsePointer.js";
import { SourceChip } from "../kit/SourceChip.js";
import { DisclosureGlyph } from "../kit/Disclosure.js";
import { OpenPageLink } from "../kit/OpenPageLink.js";
import { SectionsViz } from "./SectionsViz.js";
import { Stat } from "../kit/Stat.js";
import { recordOpError } from "../opErrors.js";
import { showToast } from "../components/toastStore.js";
import { skipSummary, actionAnchor, actionHelp, actionEnabled, actionOffered, formAlso, offeredWholePage, drawnRow, rowMenuAction, bulkOffers, openAfterAction, performVizAction, promptField, ranTogether, rowRecord, truthyCell, type ActionTarget, type RanToast } from "./vizActions.js";
import { useActionAnchor, useRunner } from "../commands/RunnerContext.js";
import { InlineError } from "../kit/InlineError.js";
import { useHistoryState } from "../tabs/useHistoryState.js";
import {
  chainedDrops,
  dragActionFor,
  dropBeside,
  dropInGroup,
  dropZone,
  keyAction,
  marksAfterClick,
  movePlaces,
  rowKey,
  shownMarks,
  siblingsOf,
  takesOnto,
  takesSteps,
  withOrder,
  type DropAt,
} from "./rowInteract.js";
import { VIZ_ROW_DRAG_MIME } from "../dragMimes.js";
import { VizIcon, cellIcon, toneColor } from "./vizIcons.js";
import { useExtensions } from "../extensionsStore.js";

/** A cell; `display` is the text it shows in place of its value (a path
 *  tree's name for the path, which the link still reads). */
type CellRenderer = (row: SqlCell[], col: DisplayColumn, display?: string) => ReactNode;

/**
 * Renders a viz run's result in the viz's viz. Shared by the viz page,
 * slots and dashboard viz tiles; `maxRows` caps rows for compact views.
 * A `grid` runs its child viz nodes with this run's params, in `streamId`.
 * Every viz has Copy and Add to Context; its declared actions run
 * their commands as the viz (row actions from a row's right-click menu).
 */
export function VizView(props: VizViewProps) {
  const { run, streamId = null } = props;
  // A lazy tree (`tree.lazy`): the folders open by their id, this step's
  // history state; each runs the viz (a page file's node: its page) again
  // for its rows, which are then rows of the viz like the root's —
  // marked, dragged, counted.
  const pages = useVizPages();
  const useBranches = pages?.useBranches ?? noBranches;
  const lazyOpen = useCollapsedSet(`viz-tree.open:${run.config.id}`);
  const lazy = run.config.viz === "tree" && !!run.config.tree?.lazy;
  const branches = useBranches(run, lazy ? lazyOpen.ids : [], streamId, props.maxRows);
  // A branch that is a run of its own (a page's) takes its rows' presses.
  const baseRunner = useVizActionRunner();
  const baseForms = useFormSource();
  const routed = useMemo(() => routeBranches(baseRunner, baseForms, branches), [baseRunner, baseForms, branches]);
  const body = (
    <VizActionRunnerContext.Provider value={routed.runner}>
      <FormSourceContext.Provider value={routed.forms}>
        <VizViewBody {...props} lazyOpen={lazy ? lazyOpen : null} branches={branches} />
      </FormSourceContext.Provider>
    </VizActionRunnerContext.Provider>
  );
  // `fold`: a long list nobody reads by default starts closed under its count.
  const count = run.result.rows.length;
  if (run.config.fold && count > 0) {
    return (
      <details data-testid="viz-fold" className="ox-viz-fold">
        <summary className="ox-muted ox-small" style={{ cursor: "pointer" }}>
          {count} {count === 1 ? "row" : "rows"} (click to show)
        </summary>
        {body}
      </details>
    );
  }
  return body;
}

/** No page to read branches from (a viz drawn outside a page node, a
 *  test): a lazy tree's branches stay closed. */
function noBranches(): ReadonlyMap<string, BranchRun> {
  return NO_BRANCHES;
}

const NO_BRANCHES: ReadonlyMap<string, BranchRun> = new Map();

/** The runner and form source a viz's rows press with: a row of a branch
 *  that carries its own (a page branch's run) goes there, any other the
 *  base's. A branch's row is found by its values. */
function routeBranches(runner: VizActionRunner, forms: FormSource, branches: ReadonlyMap<string, BranchRun>): { runner: VizActionRunner; forms: FormSource } {
  const own = [...branches.values()].filter((b) => b.run && (b.runner || b.forms));
  if (own.length === 0) return { runner, forms };
  const branchOf = (row: Record<string, SqlCell> | null) =>
    row === null ? null : (own.find((b) => b.run!.result.rows.some((r) => sameRecord(rowRecord(b.run!.result.columns, r), row))) ?? null);
  return {
    runner: (viz, action, params, row, ...rest) => (branchOf(row)?.runner ?? runner)(viz, action, params, row, ...rest),
    forms: {
      start: forms.start,
      submit: forms.submit,
      actionStart: (target, action, row, streamId) => (branchOf(row)?.forms ?? forms).actionStart(target, action, row, streamId),
    },
  };
}

function sameRecord(a: Record<string, SqlCell>, b: Record<string, SqlCell>): boolean {
  const keys = Object.keys(b);
  return keys.length > 0 && keys.every((k) => (a[k] ?? null) === (b[k] ?? null));
}

function VizViewBody(props: VizViewProps & { lazyOpen: CollapsedSet | null; branches: ReadonlyMap<string, BranchRun> }) {
  const { run, streamId = null, compact = false, lazyOpen, branches } = props;
  const actions = useVizActions(run, streamId);
  const marks = useMarks(run);
  const tree: LazyTree | null = lazyOpen ? { nodes: lazyTreeNodes(run.config, run.result, new Set(lazyOpen.ids), branches), open: lazyOpen } : null;
  const shown = tree ? { ...run, result: { ...run.result, rows: drawnTreeRows(tree.nodes) } } : run;
  // A command's confirmation shows wherever the row is — an answer in the
  // strip, a grid child, a dashboard tile — not only where the toolbar is.
  const confirm = actions.pending ? (
    <CommandConfirm
      label={actions.pending.action.label}
      command={actions.pending.action.command ?? ""}
      details={actions.pending.details}
      onConfirm={actions.confirm}
      onCancel={actions.cancel}
      testIdPrefix="viz-action-confirm"
    />
  ) : null;
  // A form action's form: a slideover beside whatever pressed it, or a
  // prompt strip at the top of the viz when the form is one text field.
  const form = actions.form ? (
    <ActionForm run={run} streamId={streamId} pressed={actions.form} others={run.config.actions} onAlso={actions.run} onClose={actions.closeForm} />
  ) : null;
  // Compact strips (a number inline) have no room for buttons; the page
  // draws Copy and its own actions in its nav bar.
  return (
    <>
      {confirm}
      {form}
      {!compact ? <MarksBar run={shown} actions={actions} marks={marks} options={props.actionOptions ?? NO_OPTIONS} /> : null}
      <VizBody {...props} run={shown} tree={tree} actions={actions} marks={marks} />
      {props.partButtons ? <PartButtons run={shown} actions={actions} /> : null}
    </>
  );
}

/** A lazy tree's nodes (`lazyTreeNodes`, its open branches' rows spliced
 *  in) and the open set they toggle. */
interface LazyTree {
  nodes: TreeNode[];
  open: CollapsedSet;
}

/** The rows a person has marked (`rowInteract.ts`): their keys in the
 *  entry's history state, per viz, so Back keeps them; and where a
 *  Shift+click range starts. */
interface Marks {
  keys: string[];
  anchor: number | null;
  set(keys: string[], anchor: number | null): void;
}

const NO_MARKS: { keys: string[]; anchor: number | null } = { keys: [], anchor: null };

function useMarks(run: VizRun): Marks {
  const [state, setState] = useHistoryState(`marked:${run.config.id}`, NO_MARKS);
  return { keys: state.keys, anchor: state.anchor, set: (keys, anchor) => setState({ keys, anchor }) };
}

/** The marked rows of `run`, in its order, as records. */
function markedRecords(run: VizRun, marks: Marks): Record<string, SqlCell>[] {
  const set = new Set(marks.keys);
  return run.result.rows.filter((r) => set.has(rowKey(r))).map((r) => rowRecord(run.result.columns, r));
}

const NO_OPTIONS: ActionOptions = {};

/** A row's menu entry for `action`: one that runs it, or — for an action
 *  with options — a submenu of them, the one the row is in (`current`)
 *  checked and not offered. */
function actionMenuItem(
  action: DeclaredPageAction,
  record: Record<string, SqlCell>,
  options: ActionOption[] | null,
  actions: VizActionsState | undefined,
): MenuItem {
  const id = `viz-action-${action.id}`;
  if (!options) return { id, label: action.label, enabled: actions !== undefined, run: () => actions?.run(action, record) };
  const current = action.current ? record[action.current] : null;
  return {
    id,
    label: action.label,
    enabled: actions !== undefined && options.length > 0,
    submenu: options.map((o) => ({
      id: `${id}-${o.value}`,
      label: o.label,
      checked: o.value === current,
      enabled: actions !== undefined && o.value !== current,
      run: () => actions?.run(action, record, o.value),
    })),
  };
}

/** While rows are marked: how many, the bulk actions, and Clear — in place
 *  of the viz's own buttons. */
function MarksBar({ run, actions, marks, options }: { run: VizRun; actions: VizActionsState; marks: Marks; options: ActionOptions }) {
  const marked = markedRecords(run, marks);
  if (marked.length === 0) return null;
  return (
    <div data-testid="viz-marks" style={{ display: "flex", justifyContent: "flex-end", alignItems: "center", gap: 6, marginBottom: 6 }}>
      <span data-testid="viz-marks-count" style={{ color: "var(--text-secondary)" }}>
        {marked.length} selected
      </span>
      {bulkOffers(run.config.actions, marked).map(({ action, rows }) => (
        <BulkButton key={action.id} run={run} action={action} rows={rows} actions={actions} options={options[action.id] ?? null} />
      ))}
      <button type="button" data-testid="viz-marks-clear" style={{ minHeight: "var(--hit-min)" }} onClick={() => marks.set([], null)}>
        Clear
      </button>
    </div>
  );
}

interface VizViewProps {
  run: VizRun;
  /** Where links go; without it they navigate through the route context. */
  onOpenPage?(ref: TabRef, opts?: { newTab?: boolean }): void;
  maxRows?: number;
  /** Asks for the rows past `maxRows`: a compact viz's "+N more" calls it
   *  (a rail panel grows to show them); without it, the row says how many. */
  onMore?(): void;
  streamId?: string | null;
  /** Small inline rendering for strips (a number as plain text). */
  compact?: boolean;
  /** For a `viz: custom` viz whose component can't be shown: told why,
   *  instead of the viz showing its table (a replacement falls back to
   *  the core component, outside its own frame). */
  onCustomFailure?(reason: string): void;
  /** For a `viz: custom` viz: its component said `ready`. */
  onCustomReady?(): void;
  /** For a `viz: custom` viz: its host's view, where the host shares
   *  one with its component (a replacement, a viz's own page). */
  componentView?: HostedView | null;
  /** Set one of the viz's params (a row click on a column that
   *  `select`s it, with the row it picked); without it, rows are no
   *  picks. */
  onSetParam?(name: string, value: SqlCell, row?: PickedRow): void;
  /** Its whole-viz actions (an Add…, a Clear…) as buttons closing its
   *  body, under the rows: a page's node does; a compact one has no room. */
  partButtons?: boolean;
  /** The viz is the page's own view (the whole of its body, not a snippet in
   *  another page, an embed or a row): what it shows is the page's resource,
   *  so it offers no link to open that resource. */
  isPage?: boolean;
  /** The options of each of its actions with `options_from`, by action id:
   *  the rows of the page loader it names (`actionOptionsOf`). */
  actionOptions?: ActionOptions;
}

/** Where a command's `ui.open_after` page opens from a viz: in the page
 *  the viz is on (in its place with `replace`), else the window. */
function useOpenAfter() {
  const nav = useOptionalPageNavigation();
  const { run } = useRunner();
  return {
    openAfter: commandOpenAfter,
    openPage: (page: string, replace: boolean) => void (nav?.openRef ?? openRefInWindow)(page, { replace }),
    closePage: nav?.close,
    run,
  };
}

/** Pressing a viz's actions, with the confirmation a command may ask
 *  for held until the person answers. */
/** One run of an action: the row it runs on, and where a dragged row
 *  landed. A bulk action or a drop of several rows is several. */
interface Press {
  row: Record<string, SqlCell> | null;
  drop: Drop | null;
  /** The `value` of the option pressed, for an action with options. */
  option?: string | null;
}

/** `runner`: what the actions run through, when not the one the context
 *  gives (a page file's whole-page actions, pressed outside any node). */
export function useVizActions(run: ActionTarget, streamId: string | null, runner?: VizActionRunner) {
  const openAfter = useOpenAfter();
  const fromContext = useVizActionRunner();
  const pressOnRun = runner ?? fromContext;
  const [busy, setBusy] = useState<string | null>(null);
  // A command that asks: what it asks about, and the runs that wait on the
  // answer (one confirmation for a bulk action's runs), and what those
  // before them said.
  const [pending, setPending] = useState<{ action: DeclaredPageAction; presses: Press[]; details: string[]; ran: RanToast[] } | null>(null);
  // A form action pressed: its form is open until it runs or is closed.
  const [form, setForm] = useState<{ action: DeclaredPageAction; row: Record<string, SqlCell> | null } | null>(null);
  const deps = {
    press: (
      id: string,
      action: string,
      params: Record<string, SqlCell>,
      row: Record<string, SqlCell> | null,
      stream: string | null,
      confirmed: boolean,
      drop?: Drop | null,
      option?: string | null,
    ) => pressOnRun(id, action, params, row, stream, confirmed, null, drop ?? null, option ?? null),
    // The person's click on Undo is their confirmation of it.
    undo: (commandRunId: number) => undoCommand(commandRunId, true),
    ...openAfter,
  };
  const say = (ran: RanToast[]) => {
    const all = ranTogether(ran);
    if (!all) return;
    const { message, undo, open } = all;
    showToast({ message, ...(undo ? { onUndo: () => void undo() } : {}), ...(open ? { link: { label: "Open", onClick: open } } : {}) });
  };
  // The runs in order; a run that asks stops them, the rest waiting on
  // the person's answer. What ran is said once, in one toast that undoes
  // all of it, whatever stopped the rest.
  const press = async (action: DeclaredPageAction, presses: Press[], confirmed: boolean, before: RanToast[] = []) => {
    setBusy(action.id);
    const ran = [...before];
    let asks = false;
    try {
      const skipped: string[] = [];
      for (let i = 0; i < presses.length; i++) {
        const p = presses[i]!;
        // A failure shows beside the action's button on this page (a row's
        // action has none there: it is the toast's).
        const held = {
          ...deps,
          anchor: actionAnchor(run.config.id, action.id),
          toast: (message: string, undo?: () => Promise<unknown>, open?: () => void) => void ran.push({ message, undo, open }),
        };
        const outcome = await performVizAction(action, run, p.row, streamId, confirmed, held, p.drop, p.option ?? null);
        if (typeof outcome === "object" && "skipped" in outcome) skipped.push(outcome.skipped);
        else if (typeof outcome === "object") {
          asks = true;
          setPending({ action, presses: presses.slice(i), details: outcome.confirm, ran });
          return;
        }
        if (outcome === "failed") break;
      }
      if (skipped.length > 0) showToast({ message: skipSummary(action.label, skipped, presses.length) });
      setPending(null);
    } finally {
      if (!asks) say(ran);
      setBusy(null);
    }
  };
  return {
    busy,
    pending,
    form,
    closeForm: () => setForm(null),
    /** `option`: the `value` of the option pressed, for an action with options. */
    run: (action: DeclaredPageAction, row: Record<string, SqlCell> | null, option: string | null = null) => {
      if (action.form) setForm({ action, row });
      else void press(action, [{ row, drop: null, option }], false);
    },
    /** A bulk action on the marked rows, once each, in order. */
    runMany: (action: DeclaredPageAction, rows: Record<string, SqlCell>[], option: string | null = null) =>
      void press(action, rows.map((row) => ({ row, drop: null, option })), false),
    /** A drag action for each dropped row, with where it landed. */
    runDrops: (action: DeclaredPageAction, presses: Press[]) => void press(action, presses, false),
    confirm: () => {
      if (pending) void press(pending.action, pending.presses, true, pending.ran);
    },
    cancel: () => {
      if (pending) say(pending.ran);
      setPending(null);
    },
  };
}

export type VizActionsState = ReturnType<typeof useVizActions>;

/** A part's whole-page actions as buttons: no Copy, no marks. An editor's
 *  Save is the editor's own. */
function PartButtons({ run, actions }: { run: VizRun; actions: VizActionsState }) {
  const buttons = run.config.actions.filter((a) => !a.fact && offeredWholePage(a, run.result));
  if (buttons.length === 0) return null;
  return (
    <div data-testid="viz-part-actions" className="ox-part-actions">
      {buttons.map((a) => <PartButton key={a.id} action={a} run={run} actions={actions} />)}
    </div>
  );
}

function PartButton({ action: a, run, actions }: { action: VizRun["config"]["actions"][number]; run: VizRun; actions: VizActionsState }) {
  const failure = useActionAnchor(actionAnchor(run.config.id, a.id));
  return (
    <>
      <button type="button" className="ox-button" data-testid={`viz-action-${a.id}`} disabled={actions.busy !== null || !actionEnabled(a, run.result)} title={actionHelp(a)} onClick={() => actions.run(a, drawnRow(a, run.result))}>
        {actions.busy === a.id ? `${a.label}…` : a.label}
      </button>
      {failure ? <InlineError failure={failure} testId={`viz-action-error-${a.id}`} /> : null}
    </>
  );
}

/** A bulk action's button while rows are marked; its failure beside it. */
function BulkButton({ run, action, rows, actions, options }: { run: VizRun; action: DeclaredPageAction; rows: Record<string, SqlCell>[]; actions: VizActionsState; options: ActionOption[] | null }) {
  const failure = useActionAnchor(actionAnchor(run.config.id, action.id));
  return (
    <>
      {options ? (
        // One of its options, picked: each marked row moves to it.
        <select
          className="ox-select"
          data-testid={`viz-bulk-${action.id}`}
          aria-label={action.label}
          disabled={actions.busy !== null}
          title={actionHelp(action)}
          value=""
          onChange={(e) => {
            if (e.target.value) actions.runMany(action, rows, e.target.value);
          }}
        >
          <option value="">{actions.busy === action.id ? `${action.label}…` : `${action.label}…`}</option>
          {options.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
        </select>
      ) : (
        <button type="button" data-testid={`viz-bulk-${action.id}`} style={{ minHeight: "var(--hit-min)" }} disabled={actions.busy !== null} title={actionHelp(action)} onClick={() => actions.runMany(action, rows)}>
          {actions.busy === action.id ? `${action.label}…` : action.label}
        </button>
      )}
      {failure ? <InlineError failure={failure} testId={`viz-action-error-${action.id}`} /> : null}
    </>
  );
}

function VizBody(props: VizViewProps & { actions?: VizActionsState; marks?: Marks; tree?: LazyTree | null }) {
  const { run, streamId = null } = props;
  if (run.config.viz === "form") {
    // A form over a loader with no rows (a Commit with nothing to commit)
    // says so with its `empty:` line, as any viz does, instead of its fields.
    if (run.config.empty !== null && run.result.rows.length === 0) return <EmptyLine text={run.config.empty} />;
    return <FormViz run={run} streamId={streamId} />;
  }
  return <RowsBody {...props} />;
}

/** A viz's `empty:` line; `""` is nothing to say (a hidden-title stand-in). */
function EmptyLine({ text }: { text: string | null }) {
  if (text === "") return null;
  return (
    <p data-testid="viz-empty" style={{ color: "var(--text-secondary)" }}>
      {text ?? "No rows."}
    </p>
  );
}

function RowsBody({
  run,
  onOpenPage,
  maxRows,
  streamId = null,
  compact = false,
  actions,
  onCustomFailure,
  onCustomReady,
  componentView = null,
  onSetParam,
  marks,
  tree = null,
  isPage = false,
  partButtons = false,
  onMore,
  actionOptions = NO_OPTIONS,
}: VizViewProps & { actions?: VizActionsState; marks?: Marks; tree?: LazyTree | null }) {
  const viz = run.config;
  // A finger has no Cmd or Shift: Select in a row's menu marks it, and
  // while rows are marked a tap marks or unmarks one (only where a bulk
  // action can use the marks).
  const coarse = useCoarsePointer();
  const touchMarks = coarse && marks !== undefined && viz.actions.some((a) => a.bulk && !a.drag);
  // A list may cap each group instead (`group.compact` in a panel,
  // `group.grown` in a panel grown to the rail; a page caps nothing): its
  // groups end in "+N more", and the list itself isn't cut.
  const groupCaps = viz.viz === "list" && compact ? ((maxRows !== undefined ? viz.group?.compact : viz.group?.grown) ?? {}) : {};
  const capsGroups = Object.keys(groupCaps).length > 0;
  // A tree caps the rows it shows, not the rows it has: folding frees rows.
  const capsShown = viz.viz === "tree" || capsGroups;
  // A `lanes` column draws each child before its parents.
  const ordered = useMemo(() => inLaneOrder(run.config.columns, run.result), [run.config.columns, run.result]);
  const limited = capsShown ? ordered : limitRows(ordered, maxRows);
  const past = run.result.rows.length - limited.rows.length;
  // The rows under a parent folded away (a `depth` viz: an epic's
  // children), kept in this step's history state like the groups'.
  const rowsClosed = useCollapsedSet("viz-rows.closed");
  const rowId = (row: SqlCell[]) => {
    const at = limited.columns.indexOf("uri");
    return at >= 0 && typeof row[at] === "string" ? (row[at] as string) : rowKey(row);
  };
  const folding = foldedAway(run.config, limited.columns, limited.rows, new Set(rowsClosed.ids), rowId);
  const result = folding.hidden.size === 0 ? limited : { ...limited, rows: limited.rows.filter((r) => !folding.hidden.has(r)) };
  const picks = rowPicks(run, onSetParam);
  const ctxMenu = useContextMenu();
  const refOffersFor = useRefOffers();
  const extensions = useExtensions();
  const pageNav = useOptionalPageNavigation();
  // The groups folded away, and the rows opened into their `expand` viz
  // (both this step's history state).
  const folded = useCollapsedSet("viz-groups.closed");
  const expanded = useCollapsedSet("viz-rows.expanded");
  // A drag is taken only by the view its rows came from; where one would
  // land shows on the row (or group) under it.
  const dragToken = useId();
  // Where a Shift+click range starts before anything is marked: the last
  // row clicked (kept here, so a plain click writes no history).
  const clickedRef = useRef<number | null>(null);
  const [dropHint, setDropHint] = useState<{ key: string; zone: string } | null>(null);
  // The rows in drawing order and the cursor over them: ↑/↓ move it, Enter
  // opens the row's link or runs its first row action (`useListNav`).
  let drawn: SqlCell[][] = result.rows;
  let openRow: (row: SqlCell[]) => void = () => {};
  const rowNav = useListNav({ count: result.rows.length, onPick: (i) => drawn[i] && openRow(drawn[i]!), id: `viz-rows-${viz.id}` });
  // Extensions' badges for the refs these rows link to (P6b.C5).
  const linkedRefs = result.rows.flatMap((row) =>
    viz.columns.flatMap((c) => {
      const ref = c.link ? cellLinkRef(c.link, c.key, row, result.columns) : null;
      return ref ? [linkTargetId(ref)] : [];
    }),
  );
  const badges = useDecorations("row-badge", linkedRefs);
  // A terminal viz with none is its own empty state: it opens the first.
  if (result.rows.length === 0 && viz.viz !== "terminal") return <EmptyLine text={viz.empty} />;
  const cols = displayColumns(viz, result.columns);
  // A link column's pages are one collection: Up and Down on the page a
  // row opens step through its siblings.
  const origins = new Map(
    cols.filter((c) => c.link).map((c) => [c.key, linkOrigins(viz.title, { node: viz.id, params: run.params }, c, result.rows, result.columns)] as const),
  );
  // An edit action is the markdown editor's Save, not a row's.
  const rowActions0 = viz.actions.filter(rowMenuAction);
  openRow = (row) => {
    const record = rowRecord(result.columns, row);
    const primary = rowActions0.find((a) => a.primary && actionOffered(a, record));
    if (primary) {
      actions?.run(primary, record);
      return;
    }
    for (const c of cols) {
      const target = c.link ? cellLinkRef(c.link, c.key, row, result.columns) : null;
      if (target !== null) {
        routeDispatch(target, pageNav, { onNavigate: tabNavigate(target, onOpenPage), origin: origins.get(c.key)?.(row) })(false);
        return;
      }
    }
    const action = rowActions0.find((a) => actionOffered(a, record));
    if (action) actions?.run(action, record);
  };
  // The row's menu for a link to what the row is about (`rowRef`): a
  // right-click on it offers the row's actions too (a file's Rename on the
  // Files page). `rowItems` is defined below; it is called only on a
  // right-click.
  const subjectMenu = (ref: LinkTarget, row: SqlCell[]) =>
    rowRef(viz, result.columns, row) === linkTargetId(ref) ? () => rowItems(row) : undefined;
  // `viz: icons`: a row as its first column's icon alone, its value the
  // hover and the name, its link what a click opens.
  const iconCell: CellRenderer = (row, c) => {
    const raw = row[c.index] ?? null;
    const label = String(formatCell(raw, undefined, c.format) || "");
    const spec = c.iconIndex === null ? null : cellIcon(row[c.iconIndex] ?? null, c.link, extensions);
    const Glyph = spec && "Icon" in spec ? spec.Icon : null;
    const face = Glyph ? <Glyph size={14} aria-hidden /> : <span aria-hidden>{spec && "glyph" in spec ? spec.glyph : "•"}</span>;
    const ref = c.link && raw !== null ? cellLinkRef(c.link, c.key, row, result.columns) : null;
    return ref ? (
      <RouteLink to={ref} onNavigate={tabNavigate(ref, onOpenPage)} origin={origins.get(c.key)?.(row)} rowMenu={subjectMenu(ref, row)} testId="viz-icon-item" title={label} ariaLabel={label} className="ox-icon-item">
        {face}
      </RouteLink>
    ) : (
      <span data-testid="viz-icon-item" title={label} aria-label={label} role="img" className="ox-icon-item">
        {face}
      </span>
    );
  };
  const cell: CellRenderer = (row, c, display) => {
    const raw = row[c.index] ?? null;
    const formatted = display ?? formatCell(raw, c.unitIndex === null ? undefined : (row[c.unitIndex] ?? null), c.format);
    // A timestamp keeps its full local time a hover away.
    // A highlighted column marks its param's current value in the text.
    const needle = c.highlight === null ? "" : String(run.params[c.highlight] ?? "");
    const series = c.format === "sparkline" ? sparklineValues(raw) : null;
    const itemsList = c.format === "items" ? itemList(raw) : null;
    const source = c.format === "source" ? sourceValue(raw) : null;
    const marksList = c.format === "marks" ? markList(raw) : null;
    const text = source ? (
      <SourceChip source={source} />
    ) : c.format === "markdown" && typeof raw === "string" && raw !== "" ? (
      <Markdown value={raw} inline testId="viz-markdown" />
    ) : c.format === "snippet" && typeof raw === "string" ? (
      <span data-testid="viz-snippet">
        {snippetParts(raw).map((part, i) =>
          part.hit ? (
            <mark key={i} className="ox-mark">
              {part.text}
            </mark>
          ) : (
            part.text
          ),
        )}
      </span>
    ) : marksList ? (
      <MarksCell marks={marksList} />
    ) : itemsList ? (
      <ItemsCell items={itemsList} linkStyle={linkStyle} />
    ) : series ? (
      <span data-testid="viz-sparkline" title={formatted} style={{ display: "inline-flex", alignItems: "center" }}>
        <Sparkline values={series} width={72} height={18} />
      </span>
    ) : c.format === "badge" && formatted !== "" ? (
      <span
        data-testid="viz-badge"
        className="ox-badge"
        style={toneColor(c.toneIndex === null ? null : (row[c.toneIndex] ?? null)) ? { color: toneColor(row[c.toneIndex!] ?? null)! } : undefined}
      >
        {formatted}
      </span>
    ) : isTimestamp(raw) ? (
      <span title={formatFullDateTime(raw)}>{formatted}</span>
    ) : needle !== "" && typeof formatted === "string" ? (
      markParts(formatted, needle).map((part, i) =>
        part.mark ? (
          <mark key={i} className="ox-mark">
            {part.text}
          </mark>
        ) : (
          part.text
        ),
      )
    ) : (
      formatted
    );
    // Its icon and tone, named by other columns of the row.
    const toneName = c.toneIndex === null ? null : (row[c.toneIndex] ?? null);
    const tone = toneColor(toneName);
    const icon = c.iconIndex === null ? null : cellIcon(row[c.iconIndex] ?? null, c.link, extensions);
    // An empty value is no link: there is nothing there to open.
    const ref = c.link && raw !== null ? cellLinkRef(c.link, c.key, row, result.columns) : null;
    const mine = ref ? badges.filter((b) => b.ref === linkTargetId(ref)) : [];
    const body = ref ? (
      // A right-click on the link to what the row is about is the link's
      // Open items and the row's menu; on any other link, that link's menu.
      <RouteLink to={ref} onNavigate={tabNavigate(ref, onOpenPage)} origin={origins.get(c.key)?.(row)} rowMenu={subjectMenu(ref, row)} style={tone ? { ...linkStyle, color: tone } : linkStyle}>
        {text}
      </RouteLink>
    ) : (
      text
    );
    const opens = c.expand ? expanded.has(expansionKey(c, row)) : false;
    // Its `badges`: another column's labels, as pills at the cell's end:
    // every row's text starts in one place, and a cut text can't hide them.
    const pills = c.badgesIndex == null ? [] : (markList(row[c.badgesIndex] ?? null) ?? []);
    if (!tone && !icon && mine.length === 0 && pills.length === 0 && !c.expand) return body;
    // The expand glyph leads the cell and stays on its first line: the
    // text wraps beside it, never under it.
    return (
      <span
        data-tone={tone ? String(toneName) : undefined}
        // With pills, the cell's whole width: the text from its start, the
        // pills at its end.
        style={{ display: pills.length > 0 ? "flex" : "inline-flex", alignItems: "flex-start", gap: 4, maxWidth: "100%", color: tone ?? undefined }}
      >
        {c.expand ? (
          <button
            type="button"
            aria-expanded={opens}
            aria-label={opens ? "Collapse" : "Expand"}
            onClick={() => expanded.toggle(expansionKey(c, row))}
            style={disclosureStyle}
          >
            <DisclosureGlyph open={opens} />
          </button>
        ) : null}
        {icon ? <VizIcon spec={icon} tone={tone} /> : null}
        {/* Cut, not run on: on one line (a dense row) the text shrinks
            before the badges beside it and ends in an ellipsis. */}
        <span className="ox-cell-text" style={{ minWidth: 0, overflow: "hidden", textOverflow: "ellipsis" }}>
          {body}
        </span>
        {pills.length > 0 ? (
          <span className="ox-cell-badges">
            {pills.map((p, i) => (
              <span
                key={`b${i}`}
                data-testid="viz-cell-badge"
                className="ox-badge ox-cell-badge"
                title={p.hint ? `${p.text}: ${p.hint}` : p.text}
                style={{ color: toneColor(p.tone ?? "accent") ?? toneColor("accent")! }}
              >
                {p.text}
              </span>
            ))}
          </span>
        ) : null}
        {mine.map((b, i) => (
          <RefBadge key={i} label={b.label} tone="label" color={safeColor(b.color) ?? undefined} title={`from ${b.extension}`} />
        ))}
      </span>
    );
  };
  const first = result.rows[0]?.[0] ?? null;
  const rowActions = viz.actions.filter(rowMenuAction);
  const rowItems = (row: SqlCell[]): MenuItems => {
    // The file, directory or web page the row names, outside oxplow
    // (`openIn.ts`).
    const named = rowOpenInRef(viz, result.columns, row);
    const elsewhere = named ? openInForRef(named) : null;
    const base = elsewhere ? [...rowBase(row), elsewhere] : rowBase(row);
    // The commands about what the row links to (their `ui.about`), as the
    // daemon says they apply to it now: the menu opens once it has. A row
    // that names a file asks about the file (its Open In group joins Open
    // In ▸, `withLinkOffers`), and about its own ref too when that is
    // something else (a changes row's diff).
    const ref = rowRef(viz, result.columns, row);
    if (named) {
      const own = ref && typeOf(ref) !== typeOf(named) ? refOffersFor(ref) : Promise.resolve([]);
      // The Files tree's own rows don't offer to open the Files tree.
      const inFiles = viz.id.startsWith(`${FILES_TREE_PAGE}#`);
      return Promise.all([withLinkOffers(base, named, refOffersFor, { inFiles }), own]).then(([items, entries]) => [...items, ...refCommandMenuItems(entries)]);
    }
    if (!ref) return base;
    return refOffersFor(ref).then((entries) => [...base, ...refCommandMenuItems(entries)]);
  };
  const rowBase = (row: SqlCell[]): MenuItem[] => [
    ...(marks && touchMarks
      ? [
          {
            id: "viz.select",
            label: shownMarks(marks.keys, drawnKeys).includes(rowKey(row)) ? "Unselect" : "Select",
            enabled: true,
            run: () => {
              const shownNow = shownMarks(marks.keys, drawnKeys);
              const next = marksAfterClick(shownNow, drawnKeys, drawnKeys.indexOf(rowKey(row)), null, { toggle: true, range: false });
              marks.set(next.marks, next.anchor);
            },
          },
        ]
      : []),
    ...(coarse ? touchMoveItems(row) : []),
    {
      id: "add-row-to-context",
      label: "Add to Context",
      enabled: true,
      icon: "at-sign",
      run: () => void addToContext(rowContext(viz, result.columns, row)),
    },
    ...rowActions
      .filter((a) => actionOffered(a, rowRecord(result.columns, row)))
      .map((a) => actionMenuItem(a, rowRecord(result.columns, row), actionOptions[a.id] ?? null, actions)),
  ];
  // A finger cannot drag on iPad: the drops a drag would make, by menu
  // (`movePlaces`), each where a drag action takes it. This row alone moves.
  const touchMoveItems = (row: SqlCell[]): MenuItem[] => {
    if (!actions || dragActions.length === 0) return [];
    const record = recordOf(row);
    const inGroup = drawn.filter((r) => sameGroup(r, row));
    // In a `depth` list a step is among the row's siblings.
    const list = viz.depth ? siblingsOf(inGroup, inGroup.indexOf(row), (r) => rowDepth(viz, result.columns, r)) : inGroup;
    const others = (groups ?? []).map((g) => ({ key: g.key, label: g.label, value: g.value, rows: g.rows.filter((r) => r !== row).map(recordOf) }));
    const runs = movePlaces(list.map(recordOf), list.indexOf(row), groupOf(row), others, onto).flatMap((m) => {
      const at = withOrder(m.place, result.rows.map(recordOf), [record]);
      const action = dragActionFor(dragActions, record, at);
      const step = m.id === "up" || m.id === "down";
      return action && (!step || takesSteps(action)) ? [{ ...m, run: () => actions.runDrops(action, [{ row: record, drop: at }]) }] : [];
    });
    const steps = runs.filter((m) => !m.id.startsWith("group:"));
    const away = runs.filter((m) => m.id.startsWith("group:"));
    return [
      ...steps.map((m) => ({ id: `viz.move.${m.id}`, label: m.label, enabled: actions.busy === null, run: m.run })),
      ...(away.length > 0
        ? [{
            id: "viz.move.to",
            label: "Move To",
            enabled: actions.busy === null,
            submenu: away.map((m) => ({ id: `viz.move.${m.id}`, label: m.label, enabled: true, run: m.run })),
          }]
        : []),
    ];
  };
  // Every row of every row component: focusable, with its menu from a
  // right-click or the keyboard (Menu key / Shift+F10). A table row also
  // ends in a ☰ button that opens it (`rowMenu.button`), which a touch
  // screen can reach; the other row components draw none.
  // A row that picks: a click (not on a link or control in it) or Enter
  // sets the param its column selects.
  // The row action a click or Enter runs: the viz's `primary`, where the row is offered it.
  const primaryOf = (row: SqlCell[]) => {
    const record = rowRecord(result.columns, row);
    return rowActions.find((a) => a.primary && actionOffered(a, record)) ?? null;
  };
  const rowProps = (row: SqlCell[]): RowMenuProps => ({
    tabIndex: 0,
    "data-viz-row": String(drawnAt.get(row) ?? ""),
    // The focused row is the cursor's: the keys of the list act on it.
    onFocus: (e) => {
      if (!inDetail(e)) rowNav.setCursor(drawnAt.get(row) ?? 0);
    },
    onKeyDown: (e) => {
      if (inDetail(e)) return;
      if (picks && e.key === "Enter" && e.target === e.currentTarget) {
        e.preventDefault();
        picks.pick(row);
        return;
      }
      const primary = primaryOf(row);
      if (primary && e.key === "Enter" && e.target === e.currentTarget) {
        e.preventDefault();
        actions?.run(primary, rowRecord(result.columns, row));
        return;
      }
      ctxMenu.openForKey(e, rowItems(row));
    },
    onContextMenu: (e) => {
      if (!inDetail(e)) ctxMenu.open(e, rowItems(row));
    },
    // Cmd/Ctrl+click marks the row, Shift+click the range to it; a plain
    // click clears the marks, then picks or runs the primary action.
    onClick: (e: React.MouseEvent) => {
      if (inDetail(e)) return;
      const index = drawnKeys.indexOf(rowKey(row));
      const onControl = (e.target as Element).closest("a, button, input, select, textarea") !== null;
      // The marks still shown: a row whose cells changed (a bulk action ran
      // on it) is gone from them, and with none left a tap is a tap.
      const shownNow = marks ? shownMarks(marks.keys, drawnKeys) : [];
      if (marks && touchMarks && shownNow.length > 0 && !onControl) {
        const next = marksAfterClick(shownNow, drawnKeys, index, null, { toggle: true, range: false });
        marks.set(next.marks, next.anchor);
        return;
      }
      if (marks && (e.metaKey || e.ctrlKey || e.shiftKey)) {
        e.preventDefault();
        const anchor = marks.anchor ?? clickedRef.current;
        const next = marksAfterClick(marks.keys, drawnKeys, index, anchor, { toggle: e.metaKey || e.ctrlKey, range: e.shiftKey });
        marks.set(next.marks, next.anchor);
        return;
      }
      if ((e.target as Element).closest("a, button, input, select, textarea")) return;
      clickedRef.current = index;
      if (marks && marks.keys.length > 0) marks.set([], null);
      if (picks) {
        picks.pick(row);
        return;
      }
      const primary = primaryOf(row);
      if (primary) actions?.run(primary, rowRecord(result.columns, row));
    },
    ...(picks ? { "aria-selected": picks.selected(row) } : {}),
  });
  // Whether the row's menu holds more than Add to Context: a select or move
  // on touch, a row action offered to it, or something it names (Open In,
  // the commands about its ref). A ☰ for Add to Context alone is noise on
  // every line; the right-click (a long press on touch) still has it.
  const rowMenuHasMore = (row: SqlCell[]) =>
    (marks !== undefined && touchMarks) ||
    rowActions.some((a) => actionOffered(a, rowRecord(result.columns, row))) ||
    rowOpenInRef(viz, result.columns, row) !== null ||
    rowRef(viz, result.columns, row) !== null ||
    (coarse && touchMoveItems(row).length > 0);
  const rowMenu: RowMenu = Object.assign(rowProps, {
    has: rowMenuHasMore,
    mark: (row: SqlCell[]): MarkMenu => ({
      has: rowMenuHasMore(row),
      ...ctxMenu.handlers(() => rowItems(row)),
    }),
    button: (row: SqlCell[]) => !rowMenuHasMore(row) ? null : (
      <button
        type="button"
        className="ox-icon-button ox-row-menu"
        data-testid={`viz-row-menu-${result.rows.indexOf(row)}`}
        title="Actions"
        aria-label="Actions"
        aria-haspopup="menu"
        onClick={(e) => {
          // The row's own click (pick, primary action) is not this one.
          e.stopPropagation();
          const rect = e.currentTarget.getBoundingClientRect();
          ctxMenu.openAt({ x: rect.left, y: rect.bottom + 2 }, rowItems(row));
        }}
      >
        <MenuGlyph size={14} aria-hidden />
      </button>
    ),
  });
  // A grouped list or table: its headings, each with its group's actions.
  const allGroups = rowGroups(viz, result);
  const groups = allGroups && capsGroups ? capGroups(allGroups, groupCaps) : allGroups;
  // A tree draws its rows in nesting order (a lazy tree's spliced rows too).
  const treeNodesDrawn = viz.viz === "tree" ? (tree?.nodes ?? treeNodes(viz, result)) : null;
  drawn = groups ? groups.filter((g) => !folded.has(g.key)).flatMap((g) => g.rows) : treeNodesDrawn ? drawnTreeRows(treeNodesDrawn) : result.rows;
  const drawnAt = new Map(drawn.map((r, i) => [r, i] as const));
  // Marks, drags and keys (`rowInteract.ts`).
  const drawnKeys = drawn.map(rowKey);
  const marked = marks ? shownMarks(marks.keys, drawnKeys) : [];
  const markedSet = new Set(marked);
  const recordOf = (row: SqlCell[]) => rowRecord(result.columns, row);
  const dragActions = viz.actions.filter((a) => a.drag);
  const onto = takesOnto(dragActions);
  const byIndex = viz.group ? result.columns.indexOf(viz.group.by) : -1;
  const groupOf = (row: SqlCell[]): SqlCell => (byIndex === -1 ? null : (row[byIndex] ?? null));
  const sameGroup = (a: SqlCell[], b: SqlCell[]) => byIndex === -1 || groupOf(a) === groupOf(b);
  // A marked row drags every marked row with it.
  const draggedWith = (row: SqlCell[]) => (markedSet.has(rowKey(row)) ? drawn.filter((r) => markedSet.has(rowKey(r))) : [row]);
  const carriesRows = (e: React.DragEvent) => Array.from(e.dataTransfer?.types ?? []).includes(VIZ_ROW_DRAG_MIME);
  const readDrag = (e: React.DragEvent): SqlCell[][] | null => {
    try {
      const p = JSON.parse(e.dataTransfer.getData(VIZ_ROW_DRAG_MIME)) as { token?: unknown; keys?: unknown };
      if (p.token !== dragToken || !Array.isArray(p.keys)) return null;
      const keys = new Set(p.keys as string[]);
      return drawn.filter((r) => keys.has(rowKey(r)));
    } catch {
      return null;
    }
  };
  // The drag action the drop runs, once per dragged row, each landing
  // after the one before it; its order is every row of the result.
  const dropRows = (dragged: SqlCell[][], place: DropAt) => {
    const records = dragged.map(recordOf);
    const at = withOrder(place, result.rows.map(recordOf), records);
    const first = records[0];
    const action = first ? dragActionFor(dragActions, first, at) : null;
    if (!action || !actions) return;
    actions.runDrops(action, chainedDrops(at, records).map((drop, i) => ({ row: records[i]!, drop })));
  };
  const rowDrop = (row: SqlCell[]): Record<string, unknown> => {
    if (dragActions.length === 0) return {};
    const key = rowKey(row);
    const zoneOf = (e: React.DragEvent) => {
      const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
      return dropZone(e.clientY, rect.top, rect.height, onto);
    };
    return {
      "data-drop": dropHint?.key === key ? dropHint.zone : undefined,
      onDragOver: (e: React.DragEvent) => {
        if (!carriesRows(e)) return;
        e.preventDefault();
        e.stopPropagation();
        const zone = zoneOf(e);
        if (dropHint?.key !== key || dropHint.zone !== zone) setDropHint({ key, zone });
      },
      onDragLeave: () => setDropHint((h) => (h?.key === key ? null : h)),
      onDrop: (e: React.DragEvent) => {
        if (!carriesRows(e)) return;
        e.preventDefault();
        e.stopPropagation();
        setDropHint(null);
        const dragged = readDrag(e);
        if (!dragged || dragged.some((r) => rowKey(r) === key)) return;
        const away = new Set(dragged.map(rowKey));
        const list = drawn.filter((r) => sameGroup(r, row) && !away.has(rowKey(r)));
        dropRows(dragged, dropBeside(list.map(recordOf), list.indexOf(row), zoneOf(e), groupOf(row)));
      },
    };
  };
  // A group's heading, or a board column: a drop there lands at its end.
  const groupDrop = (g: RowGroup): Record<string, unknown> => {
    if (dragActions.length === 0) return {};
    const key = `group:${g.key}`;
    return {
      "data-drop": dropHint?.key === key ? "in" : undefined,
      onDragOver: (e: React.DragEvent) => {
        if (!carriesRows(e)) return;
        e.preventDefault();
        if (dropHint?.key !== key) setDropHint({ key, zone: "in" });
      },
      onDragLeave: (e: React.DragEvent) => {
        if ((e.currentTarget as HTMLElement).contains(e.relatedTarget as Node | null)) return;
        setDropHint((h) => (h?.key === key ? null : h));
      },
      onDrop: (e: React.DragEvent) => {
        if (!carriesRows(e)) return;
        e.preventDefault();
        e.stopPropagation();
        setDropHint(null);
        const dragged = readDrag(e);
        if (!dragged) return;
        const away = new Set(dragged.map(rowKey));
        dropRows(dragged, dropInGroup(g.rows.filter((r) => !away.has(rowKey(r))).map(recordOf), g.value));
      },
    };
  };
  // A list, table or tree row: dragged only where a drag action runs (the
  // agent's context is fed by its menu's Add to Context, never a drop);
  // marked; highlighted by `emphasis`, indented by `depth`.
  const rowLook: RowLook = (row) => {
    const emphasized = rowEmphasized(viz, result.columns, row);
    const drags = dragActions.some((a) => actionOffered(a, recordOf(row)));
    return {
      props: {
        ...(drags
          ? {
              draggable: true,
              onDragStart: (e: React.DragEvent) => {
                e.dataTransfer.setData(VIZ_ROW_DRAG_MIME, JSON.stringify({ token: dragToken, keys: draggedWith(row).map(rowKey) }));
                e.dataTransfer.effectAllowed = "move";
              },
              onDragEnd: () => setDropHint(null),
            }
          : {}),
        ...rowDrop(row),
        ...(markedSet.has(rowKey(row)) ? { "data-marked": "true" } : {}),
        ...(emphasized ? { "data-emphasis": "true" } : {}),
      },
      emphasized,
      indent: rowDepth(viz, result.columns, row) * DEPTH_INDENT,
      edge: rowEdge(viz, result.columns, row),
      fold: folding.parents.has(row) ? { open: !rowsClosed.has(rowId(row)), toggle: () => rowsClosed.toggle(rowId(row)) } : null,
      picks: picks !== null,
      selected: picks?.selected(row) ?? false,
    };
  };
  const heading = (g: RowGroup) => (
    <div {...groupDrop(g)}>
    <GroupHeading
      group={g}
      open={compact || !folded.has(g.key)}
      onToggle={compact ? null : () => folded.toggle(g.key)}
      actions={viz.actions.filter((a) => a.group === g.key)}
      busy={actions?.busy ?? null}
      onAction={(a) => actions?.run(a, null)}
      onOpenPage={onOpenPage}
    />
    </div>
  );
  // Under a row: the viz each of its open `expand` columns names, run
  // with the row's values.
  const detail = (row: SqlCell[], index: number): ReactNode => {
    const open = cols.filter((c) => c.expand && expanded.has(expansionKey(c, row)));
    if (open.length === 0) return null;
    return (
      <div data-testid={`viz-row-expansion-${index}`} data-viz-detail="" style={expansionStyle}>
        {open.map((c) => (
          <RowExpansion key={c.key} target={c.expand!} params={rowRecord(result.columns, row)} streamId={streamId} onOpenPage={onOpenPage} />
        ))}
      </div>
    );
  };
  // The keys that act on the focused row (the cursor's, with the focus on the
  // list itself) or the marks; whether `e` was one.
  const rowKeys = (e: React.KeyboardEvent): boolean => {
    const index = rowIndex(e.target as Element) ?? rowNav.cursor;
    const at = drawn[index];
    // Space marks the cursor row; Escape clears the marks.
    if (marks && e.key === " " && at) {
      e.preventDefault();
      const next = marksAfterClick(marks.keys, drawnKeys, index, marks.anchor, { toggle: true, range: false });
      marks.set(next.marks, next.anchor);
      return true;
    }
    if (marks && e.key === "Escape" && marked.length > 0) {
      e.preventDefault();
      e.stopPropagation();
      marks.set([], marks.anchor);
      return true;
    }
    // A row action's key: on the marked rows when it is a bulk one and some
    // are marked, else on the cursor row.
    const keyed = e.metaKey || e.ctrlKey || e.altKey ? null : keyAction(viz.actions, e.key);
    if (!keyed || !actions) return false;
    e.preventDefault();
    const targets = keyed.bulk && marked.length > 0 ? drawn.filter((r) => markedSet.has(rowKey(r))) : at ? [at] : [];
    const records = targets.map(recordOf).filter((r) => actionOffered(keyed, r));
    if (records.length > 0) actions.runMany(keyed, records);
    return true;
  };
  // A key that isn't the row's: a nested viz's under it, an input's, or one
  // that presses the button or link it is on.
  const controlKey = (e: React.KeyboardEvent): boolean => {
    if (e.defaultPrevented || inDetail(e) || (e.target as Element).closest("input, select, textarea")) return true;
    const on = (e.target as Element).closest("button, a")?.tagName;
    return (e.key === "Enter" && on !== undefined) || (e.key === " " && on === "BUTTON");
  };
  const rowsView: RowsView = {
    groups,
    onMore,
    folded: (g) => folded.has(g.key),
    detail,
    heading,
    groupDrop,
    rowLook,
    cursor: {
      // The list takes the keys itself: a row's own (Enter that picks, the
      // menu key) and a control's (an input in a cell) go first.
      listProps: {
        tabIndex: 0,
        onKeyDown: (e) => {
          if (controlKey(e) || rowKeys(e)) return;
          rowNav.keyProps.onKeyDown(e);
          // The arrows take the focus along when a row has it.
          const step = e.key === "ArrowDown" ? 1 : e.key === "ArrowUp" ? -1 : 0;
          if (step === 0 || document.activeElement?.closest("[data-viz-row]") !== document.activeElement) return;
          const next = (rowIndex(document.activeElement) ?? rowNav.cursor) + step;
          const list = e.currentTarget;
          [...list.querySelectorAll<HTMLElement>(`[data-viz-row="${next}"]`)].find((r) => !inDetailOf(list, r))?.focus();
        },
      },
      treeProps: {
        onKeyDown: (e) => {
          // A made folder is no row: no key acts from it.
          if (!controlKey(e) && (e.target as Element).closest("[data-viz-row]")) rowKeys(e);
        },
      },
      isCursor: (row) => drawnAt.get(row) === rowNav.cursor,
      point: (row) => rowNav.setCursor(drawnAt.get(row) ?? 0),
    },
  };
  return (
    <>
      {compact ? null : <ResultCompleteness result={result} />}
      <Viz
        factButtons={(key) => {
          if (!actions || !partButtons) return null;
          const own = viz.actions.filter((a) => a.fact === key && offeredWholePage(a, result));
          return own.length > 0 ? own.map((a) => <PartButton key={a.id} action={a} run={run} actions={actions} />) : null;
        }}
        {...{ run, result, viz, cols, cell, iconCell, first, compact, streamId, onOpenPage, rowMenu, rowsView, onCustomFailure, onCustomReady, componentView, onSetParam, isPage }}
        tree={treeNodesDrawn ? { nodes: treeNodesDrawn, open: tree?.open ?? null, cap: compact ? (maxRows ?? null) : null, onMore } : null}
      />
      {compact && past > 0 ? <MoreRow count={past} onMore={onMore} /> : null}
      {ctxMenu.menu}
    </>
  );
}

/** Whether `el` is in what an expanded row of `list` shows: a viz with rows
 *  and keys of its own. */
function inDetailOf(list: Element, el: Element): boolean {
  const detail = el.closest("[data-viz-detail]");
  return detail !== null && list.contains(detail);
}

const inDetail = (e: React.SyntheticEvent): boolean => inDetailOf(e.currentTarget, e.target as Element);

/** The index of the row `el` is in, or null outside one. */
function rowIndex(el: Element | null): number | null {
  const at = el?.closest("[data-viz-row]")?.getAttribute("data-viz-row");
  return at ? Number(at) : null;
}

/** How far each `depth` level indents a row, px. */
const DEPTH_INDENT = 14;

interface RowLookOut {
  props: Record<string, unknown>;
  emphasized: boolean;
  /** Extra left padding, px. */
  indent: number;
  /** Its left edge's colour (`edge`), or none. */
  edge: string | null;
  /** A parent row folds its children away. */
  fold: { open: boolean; toggle(): void } | null;
  /** Clicking it sets a param; `selected`: it holds that param's value. */
  picks: boolean;
  selected: boolean;
}

/** The param a viz's rows set when clicked (its column's `select`), if
 *  it has one and there's somewhere to set it. */
function rowPicks(run: VizRun, onSetParam: VizViewProps["onSetParam"]) {
  const column = run.config.columns.find((c) => c.select);
  const index = column ? run.result.columns.indexOf(column.key) : -1;
  if (!onSetParam || !column?.select || index === -1) return null;
  const name = column.select;
  const current = run.params[name] ?? null;
  const cols = displayColumns(run.config, run.result.columns);
  // The row as the page's rail shows it: each column's label and text.
  const facts = (row: SqlCell[]) =>
    cols.map((c) => ({ label: c.label, text: formatCell(row[c.index] ?? null, c.unitIndex === null ? undefined : (row[c.unitIndex] ?? null), c.format) }));
  return {
    // A row with no value for the param is no control for it: picking it
    // would clear the param (a walkthrough would fall back to step 1).
    pick: (row: SqlCell[]) => {
      const value = row[index] ?? null;
      if (value !== null) onSetParam(name, value, { value, facts: facts(row) });
    },
    selected: (row: SqlCell[]) => current !== null && String(row[index] ?? "") === String(current),
  };
}
type RowLook = (row: SqlCell[]) => RowLookOut;

/** What a list, table or tree draws besides cells. */
interface RowsView {
  groups: RowGroup[] | null;
  /** Whether a group's rows are folded away under its heading. */
  folded(g: RowGroup): boolean;
  /** What a row opens under itself (its `expand` viz nodes), if anything. */
  detail(row: SqlCell[], index: number): ReactNode;
  heading(g: RowGroup): ReactNode;
  /** What a capped group's "+N more" asks for: the next size up. */
  onMore?: (() => void) | undefined;
  /** A drop target for a whole group (a board column). */
  groupDrop(g: RowGroup): Record<string, unknown>;
  rowLook: RowLook;
  /** The keyboard cursor over the drawn rows (list and table). */
  cursor: {
    listProps: React.HTMLAttributes<HTMLElement>;
    /** A tree's: the keys that act on its focused row. */
    treeProps: React.HTMLAttributes<HTMLElement>;
    isCursor(row: SqlCell[]): boolean;
    point(row: SqlCell[]): void;
  };
}

/** A group's heading, styled as the rail's sub-headings: its value
 *  (an arrow after it opens its page when the group's `link` resolves,
 *  never the text itself) and its group actions. `onToggle` folds it; none
 *  (a compact view, which what holds it folds whole): no fold. */
function GroupHeading({
  group,
  open,
  onToggle,
  actions,
  busy,
  onAction,
  onOpenPage,
}: {
  group: RowGroup;
  open: boolean;
  onToggle: (() => void) | null;
  actions: DeclaredPageAction[];
  busy: string | null;
  onAction(a: DeclaredPageAction): void;
  onOpenPage?(ref: TabRef): void;
}) {
  const ref = group.ref;
  return (
    <div data-testid="viz-group-heading" data-group={group.key} style={groupHeadingStyle}>
      {onToggle ? (
        <button
          type="button"
          aria-expanded={open}
          aria-label={`${open ? "Collapse" : "Expand"} ${group.label}`}
          onClick={onToggle}
          style={disclosureStyle}
        >
          <DisclosureGlyph open={open} />
        </button>
      ) : null}
      <span>{group.label}</span>
      {ref ? <OpenPageLink to={ref} name={group.label} onNavigate={tabNavigate(ref, onOpenPage)} /> : null}
      <span data-testid="viz-group-count" style={{ fontWeight: "normal", color: "var(--text-muted)" }}>
        {group.total}
      </span>
      {actions.length > 0 ? (
        <span style={{ marginLeft: "auto", display: "inline-flex", gap: 4 }}>
          {actions.map((a) => (
            <button
              key={a.id}
              type="button"
              data-testid={`viz-group-action-${a.id}`}
              disabled={busy !== null}
              title={a.label}
              aria-label={a.label}
              onClick={() => onAction(a)}
              style={groupActionStyle}
            >
              {busy === a.id ? `${a.label}…` : a.label}
            </button>
          ))}
        </span>
      ) : null}
    </div>
  );
}

/** How wide a page's form grows. */
export const FORM_WIDTH = "36rem";

type RowMenuProps = {
  tabIndex: number;
  "data-viz-row": string;
  onFocus(e: React.FocusEvent): void;
  onKeyDown(e: React.KeyboardEvent): void;
  onClick?(e: React.MouseEvent): void;
  onContextMenu(e: React.MouseEvent): void;
  "aria-selected"?: boolean;
};

/** A row's props (focus, keys, click, right-click): every row component
 *  spreads them. `button` is the ☰ that opens its menu, which only a table
 *  row draws, at its end. */
/** A row's menu: its props (right-click, keyboard), whether it holds more
 *  than Add to Context (`has`), its ☰ (`button`, null when it does not), and
 *  the menu alone for the chart mark that draws the row (`mark`). */
type RowMenu = ((row: SqlCell[]) => RowMenuProps) & { has(row: SqlCell[]): boolean; button(row: SqlCell[]): ReactNode; mark(row: SqlCell[]): MarkMenu };

function Viz({
  run,
  result,
  viz,
  cols,
  cell,
  iconCell,
  first,
  compact,
  streamId,
  onOpenPage,
  rowMenu,
  rowsView,
  onCustomFailure,
  onCustomReady,
  componentView,
  tree,
  onSetParam,
  isPage,
  factButtons,
}: {
  run: VizRun;
  /** The buttons that go on a `detail` fact's line. */
  factButtons: (key: string) => ReactNode;
  result: VizRun["result"];
  viz: VizRun["config"];
  /** Set one of the page's params (a terminal picked). */
  onSetParam?(name: string, value: SqlCell, row?: PickedRow): void;
  cols: DisplayColumn[];
  cell: CellRenderer;
  /** A row as its icon alone (`viz: icons`). */
  iconCell: CellRenderer;
  first: SqlCell | null;
  compact: boolean;
  streamId: string | null;
  onOpenPage?(ref: TabRef): void;
  /** A tree's nodes, the open set a lazy tree's branches toggle, and how
   *  many visible rows it shows (compact) and who to ask for the rest. */
  tree: { nodes: TreeNode[]; open: CollapsedSet | null; cap: number | null; onMore?: (() => void) | undefined } | null;
  rowMenu: RowMenu;
  rowsView: RowsView;
  onCustomFailure?(reason: string): void;
  onCustomReady?(): void;
  componentView: HostedView | null;
  isPage: boolean;
}) {
  // A page file's `custom` viz is fed its page's loaders.
  const fed = useVizPages()?.componentData ?? null;
  const nav = useOptionalPageNavigation();
  switch (viz.viz) {
    case "bar": {
      const bars = barRows(viz, result);
      return (
        <div data-testid="viz-bar">
          <DailyBarChart rows={bars} formatValue={(v) => formatMetricValue(v)} marks={chartMarks(run, onSetParam, rowMenu, bars)} />
        </div>
      );
    }
    case "line":
      return <LineViz run={{ ...run, result }} onSetParam={onSetParam} rowMenu={rowMenu} />;
    case "treemap":
    case "flame":
      return <HierarchyViz run={{ ...run, result }} kind={viz.viz} leaf={leafAct(run, onSetParam, onOpenPage, nav, rowMenu)} />;
    case "number":
      return <NumberViz value={first} compact={compact} />;
    case "markdown":
      return <MarkdownViz run={{ ...run, result }} streamId={streamId} />;
    case "tree":
      return (
        <TreeViz
          nodes={tree!.nodes}
          lazyOpen={tree!.open}
          listProps={rowsView.cursor.treeProps}
          cap={tree!.cap}
          onMore={tree!.onMore}
          problem={lazyTreeProblem(viz, result)}
          label={treeLabelColumn(viz, cols, result.columns)}
          columns={treeValueColumns(viz, result.columns)}
          cell={cell}
          rowMenu={rowMenu}
          rowLook={rowsView.rowLook}
          revealed={viz.reveal ? (row: SqlCell[]) => rowRevealed(viz, result.columns, row) : undefined}
          revealKey={viz.reveal ? JSON.stringify(run.params) : undefined}
        />
      );
    case "spans":
      return (
        <SpansViz
          run={{ ...run, result }}
          marks={(spans) => chartMarks(run, onSetParam, rowMenu, spans, (uri) => (nav?.openRef ?? openRefInWindow)(uri, {}))}
          onSelectRange={
            viz.spans?.select_range && onSetParam
              ? (from, to) => onSetParam(viz.spans!.select_range!, rangeValue({ from, to }, Date.now()))
              : undefined
          }
        />
      );
    case "timeline":
      return <TimelineViz entries={timelineEntries(viz, result)} onOpenPage={onOpenPage} rowMenu={rowMenu} />;
    case "detail":
      return (
        <DetailViz
          row={result.rows[0]!}
          cols={cols}
          cell={cell}
          rowMenu={rowMenu}
          buttons={factButtons}
        />
      );
    case "sections":
      return (
        <SectionsViz
          node={viz.slug}
          sections={sectionRows(viz, result)}
          facts={(row) => cols.map((c) => ({ key: c.key, label: c.label, value: cell(row, c) }))}
          rowMenu={rowMenu}
          navigate={(link) => tabNavigate(link, onOpenPage)}
        />
      );
    case "steps":
      return <StepsViz steps={stepItems(viz, result)} rowMenu={rowMenu} />;
    case "settings":
      return <SettingsViz run={run} />;
    case "approvals":
      // The pending proposals are read by the kit component itself; the
      // viz's rows are ignored, its params narrow the list.
      return <Approvals thread={paramText(run.params.thread)} setting={paramText(run.params.setting)} />;
    case "hunks":
      return <HunksViz rows={hunkRows(viz, result)} streamId={streamId} rowMenu={rowMenu} />;
    case "matrix":
      return <MatrixViz run={{ ...run, result }} leaf={leafAct(run, onSetParam, onOpenPage, nav, rowMenu)} />;
    case "graph":
      return <GraphViz run={{ ...run, result }} onSetParam={onSetParam} />;
    case "pager": {
      const state = pagerState({ ...run, result });
      return state ? <PagerViz state={state} onSetParam={onSetParam} /> : null;
    }
    case "walkthrough":
      return <WalkthroughViz run={{ ...run, result }} streamId={streamId} onSetParam={onSetParam} onOpenPage={onOpenPage} isPage={isPage} />;
    case "code":
      return <CodeViz rows={codeRows(viz, result)} streamId={streamId} sync={viz.code?.sync ?? false} onOpenPage={onOpenPage} isPage={isPage} />;
    case "media":
      return <MediaViz rows={mediaRows(viz, result)} streamId={streamId} onOpenPage={onOpenPage} isPage={isPage} />;
    case "diff":
      return <DiffViz spec={diffRow(viz, result)} streamId={streamId} onOpenPage={onOpenPage} />;
    case "editor":
      return <EditorViz row={editorRow(viz, result)} onOpenPage={onOpenPage} />;
    case "terminal":
      return <TerminalViz run={{ ...run, result }} onSetParam={onSetParam} />;
    case "list":
      return <ListViz rows={result.rows} cols={cols} cell={cell} rowMenu={rowMenu} view={rowsView} dense={compact} />;
    case "icons":
      return (
        <div data-testid="viz-icons" style={{ display: "flex", flexWrap: "wrap", gap: 4 }}>
          {cols[0] ? result.rows.map((row, i) => <Fragment key={i}>{iconCell(row, cols[0]!)}</Fragment>) : null}
        </div>
      );
    case "board":
      return <BoardViz rows={result.rows} cols={cols} cell={cell} rowMenu={rowMenu} view={rowsView} />;
    case "custom":
      return (
        <CustomComponentViz
          run={{ ...run, result }}
          streamId={streamId}
          fallback={<TableViz rows={result.rows} cols={cols} cell={cell} rowMenu={rowMenu} />}
          onFailure={onCustomFailure}
          onReady={onCustomReady}
          view={componentView}
          data={fed}
        />
      );
    case "table":
    default:
      return (
        <TableViz
          rows={result.rows}
          cols={cols}
          cell={cell}
          rowMenu={rowMenu}
          view={rowsView}
          header={!viz.hideHeader}
          singleLine={viz.singleLine}
          {...(viz.reveal ? { revealed: (row: SqlCell[]) => rowRevealed(viz, result.columns, row) } : {})}
        />
      );
  }
}

/** `form`: the fields of its command's input, starting from the form's
 *  values; submitting runs the command as the viz, for the person, then
 *  goes where the command says (`ui.open_after`) as the form's `then`
 *  says. */
function FormViz({ run, streamId }: { run: VizRun; streamId: string | null }) {
  const [lastHarness, setLastHarness] = useAppPreference<string | null>("session-picker.last-harness", null);
  const submittedHarness = useRef<string | null>(null);
  const [start, setStart] = useState<FormStart | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [round, setRound] = useState(0);
  // The form's start is read again (not the form restarted) when what its
  // object fields were read from changes.
  const [reload, setReload] = useState(0);
  // What a second submit carries into the next entry (its `keep` fields).
  const [carried, setCarried] = useState<Record<string, unknown>>({});
  const againSubmitted = useRef<Record<string, unknown> | null>(null);
  // What the person typed is this step of the tab's (Back, Forward and a
  // restart give it back); null is untouched: the form shows the saved
  // values, whatever they are now. A secret is never in it.
  const [draft, setDraft, clearDraft] = useDraft<Drafts | null>(`form:${run.config.id}`, null);
  const openAfter = useOpenAfter();
  const source = useFormSource();
  const paramsKey = JSON.stringify(run.params);
  // Its loader's rows: a page run re-read after a save (or a change
  // elsewhere) starts it from what is saved now.
  const rowsKey = JSON.stringify(run.result.rows);
  const again = run.config.form?.again ?? null;
  const form = useFormSubmit(
    run.config.title,
    (input, confirmed) => source.submit(run, input, streamId, confirmed),
    (outcome) => {
      if (start?.command.id === "oxplow.agent_session.open" && submittedHarness.current) {
        setLastHarness(submittedHarness.current);
      }
      // A fresh form for the next entry, started again from the current
      // values: an edit form shows what it saved.
      clearDraft();
      setRound((r) => r + 1);
      const second = againSubmitted.current;
      againSubmitted.current = null;
      // The second submit stays: it is for the next entry.
      setCarried(second ?? {});
      if (start && !second) {
        void openAfterAction({ label: run.config.title, command: start.command.id, then: run.config.form?.then ?? "open" }, outcome, openAfter);
      }
    },
  );
  useEffect(() => {
    let live = true;
    setError(null);
    source
      .start(run, streamId)
      .then((s) => {
        if (live) {
          // Remembered UI choice is only a preselection, and only while it
          // remains one of the current enabled harness choices.
          if (s.command.id === "oxplow.agent_session.open" && lastHarness
              && s.choices?.harness?.some((choice) => choice.value === lastHarness)) {
            s = { ...s, values: { ...(s.values as Record<string, unknown>), harness: lastHarness } };
          }
          setStart(s);
        }
      })
      .catch((e) => {
        if (live) setError(e instanceof Error ? e.message : String(e));
      });
    return () => {
      live = false;
    };
    // paramsKey and rowsKey stand in for `run.params` and its rows.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [run.config.id, paramsKey, rowsKey, streamId, round, reload, source, lastHarness]);
  useRerunOnChange(start?.reads ?? NO_READS, () => setReload((n) => n + 1));
  const schema = useMemo(
    () => (start ? withSubfields(start.command.input_schema as Record<string, unknown>, start.subfields ?? {}) : null),
    [start],
  );
  if (error) return <div style={{ color: "var(--severity-critical)", fontSize: "var(--text-sm)" }}>{error}</div>;
  if (!start || !schema) return null;
  const mode = run.config.form?.mode ?? "create";
  return (
    // A form reads down one column, never the page's whole width: a port or
    // an address in a field as wide as a table is hard to read.
    <div data-testid="viz-form" style={{ maxWidth: FORM_WIDTH }}>
      {form.pending ? (
        <CommandConfirm
          label={run.config.title}
          command={start.command.id}
          onConfirm={() => void form.submit(form.pending!, true)}
          onCancel={form.cancel}
          details={form.pendingDetails}
          testIdPrefix="viz-form-confirm"
        />
      ) : null}
      <SchemaForm
        key={round}
        schema={schema}
        initial={{ ...(start.values as Record<string, unknown>), ...carried }}
        fields={start.fields ?? undefined}
        fixed={start.fixed}
        choices={start.choices}
        openChoices={start.open_choices}
        serverErrors={form.serverErrors}
        schemaHelp={false}
        mode={mode}
        overInitial
        submitLabel={mode === "edit" ? undefined : (run.config.form?.submit ?? run.config.title)}
        draft={draft}
        onDraft={setDraft}
        busy={form.busy}
        onSubmit={(input) => {
          submittedHarness.current = typeof input.harness === "string" ? input.harness : null;
          void form.submit(input, false);
        }}
        again={
          again
            ? {
                label: again.label,
                onSubmit: (input) => {
                  againSubmitted.current = Object.fromEntries(again.keep.filter((k) => k in input).map((k) => [k, input[k]]));
                  void form.submit(input, false);
                },
              }
            : undefined
        }
        testIdPrefix="viz-form-fields"
      />
      {form.failure ? <InlineError failure={form.failure} testId="viz-form-error" /> : null}
    </div>
  );
}

/** A form action's form (`form: true`): its command's fields starting
 *  from the action's bound input, its fixed fields shown but not editable;
 *  submitting runs it as the viz, for the person, and closes it. A form
 *  that is one text field is a prompt strip at the top of the viz
 *  (`promptField`); any other is a slideover. */
export function ActionForm({
  run,
  streamId,
  pressed,
  subject,
  others,
  onAlso,
  onClose,
}: {
  run: ActionTarget;
  streamId: string | null;
  pressed: { action: DeclaredPageAction; row: Record<string, SqlCell> | null };
  /** The page's own title, which is what a page action is about: the
   *  subtitle of a form that has `fixed` fields (the host's ids, never
   *  drawn). A row action has none — its row isn't the page. */
  subject?: string | null;
  /** The viz's actions, where the ones the form's `also` names are. */
  others?: readonly DeclaredPageAction[];
  /** Runs one of them on the form's row, as from the row's menu. */
  onAlso?(action: DeclaredPageAction, row: Record<string, SqlCell> | null): void;
  onClose(): void;
}) {
  const { action, row } = pressed;
  const [start, setStart] = useState<FormStart | null>(null);
  const openAfter = useOpenAfter();
  const pressAction = useVizActionRunner();
  const source = useFormSource();
  const form = useFormSubmit(
    action.label,
    (input, confirmed) => pressAction(run.config.id, action.id, run.params, row, streamId, confirmed, input),
    (outcome) => {
      onClose();
      void openAfterAction(action, outcome, openAfter);
    },
  );
  const rowKey = JSON.stringify(row);
  useEffect(() => {
    let live = true;
    source
      .actionStart(run, action.id, row, streamId)
      .then((s) => {
        if (live) setStart(s);
      })
      .catch((e) => {
        recordOpError({ label: action.label, message: e instanceof Error ? e.message : String(e) });
        onClose();
      });
    return () => {
      live = false;
    };
    // rowKey stands in for `row`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [run.config.id, action.id, rowKey, streamId, source]);
  // Which shape opens is the form's to say: nothing until it is read.
  if (!start) return null;
  // A menu label's ellipsis says "this asks first"; the form that asks is
  // headed, and its button labelled, without it.
  const name = actionName(action.label);
  // Its button, unless the page names it (`submit`: an Edit… saves).
  const submit = action.submit ?? name;
  // What the form is about, in words: the row's `about` column, else — for
  // a page's own action with fixed fields — the page's title. Never an id.
  // A page's own action has no row, or the page's one row (`oneRow`, which
  // the window sends as it drew it); a row of a list is not the page.
  const aboutCell = action.about && row ? row[action.about] : null;
  const about =
    aboutCell !== null && aboutCell !== undefined && String(aboutCell) !== ""
      ? String(aboutCell)
      : (row === null || action.oneRow) && start.fixed.length > 0
        ? (subject ?? null)
        : null;
  // The actions `also` names: buttons at the left of the form's own, run
  // on its row once the form is closed (a command that asks asks there).
  const also = onAlso ? formAlso(action, others ?? [], row) : [];
  const leading =
    also.length > 0 ? (
      <span style={{ display: "inline-flex", gap: 8, marginRight: "auto" }}>
        {also.map((a) => (
          <button
            key={a.id}
            type="button"
            className="ox-button"
            data-testid={`viz-action-form-also-${a.id}`}
            title={actionHelp(a)}
            disabled={form.busy}
            onClick={() => {
              onClose();
              onAlso!(a, row);
            }}
          >
            {a.label}
          </button>
        ))}
      </span>
    ) : null;
  // The one-line strip has no room for those buttons: a form with any is the slideover.
  const field = leading ? null : promptField(start);
  if (field) {
    return <ActionPrompt label={name} about={about} start={start} field={field} form={form} submitLabel={submit} onClose={onClose} testId="viz-action-form" />;
  }
  return <FormModal title={name} subtitle={about} start={start} form={form} submitLabel={submit} leading={leading} onClose={onClose} testId="viz-action-form" />;
}

/** An action's label as a form's heading and button: the menu label without
 *  its trailing ellipsis (`Rename…`, `Rename...`). */
export function actionName(label: string): string {
  return label.replace(/\s*(…|\.{3})$/, "");
}

/** A form that is one text field, as a prompt strip at the top of the
 *  viz (the Project panel's Rename… is the same strip): the field's
 *  description is its message, the bound value is selected to type over,
 *  Enter runs, Escape cancels. A secret field is masked, and blank leaves
 *  it out (it keeps what is saved). A command that asks is confirmed above it;
 *  a refusal shows under it and the strip stays with what was typed.
 *  `testId` is the slideover's, so whoever presses the action finds the
 *  field and the submit at the same ids whichever shape opens. */
function ActionPrompt({
  label,
  about,
  start,
  field,
  form,
  submitLabel,
  onClose,
  testId,
}: {
  label: string;
  /** What it is about, in words: ahead of the field's own message. */
  about: string | null;
  start: FormStart;
  field: Field & { secret: boolean };
  form: ReturnType<typeof useFormSubmit>;
  submitLabel: string;
  onClose(): void;
  testId: string;
}) {
  const values = (start.values ?? {}) as Record<string, unknown>;
  // A secret is never required: blank keeps the saved one, so it is left out.
  const optional = !field.required || field.secret;
  const fieldSpec = start.fields ? shownFields(start.fields).find((f) => f.name === field.key) : undefined;
  const errors = form.serverErrors;
  const error = errors ? (errors[field.key] ?? Object.values(errors)[0] ?? null) : null;
  return (
    <div data-testid={testId} data-shape="prompt">
      {form.pending ? (
        <CommandConfirm
          label={label}
          command={start.command.id}
          onConfirm={() => void form.submit(form.pending!, true)}
          onCancel={form.cancel}
          details={form.pendingDetails}
          testIdPrefix={`${testId}-confirm`}
        />
      ) : null}
      <InlinePromptStrip
        message={[about, fieldSpec?.help ?? fieldSpec?.label ?? field.label].filter(Boolean).join(" — ")}
        fields={[{ key: field.key, initialValue: String(values[field.key] ?? ""), placeholder: fieldSpec?.label ?? field.label, optional, secret: field.secret }]}
        confirmLabel={submitLabel}
        busy={form.busy}
        error={error}
        onSubmit={(v) => void form.submit(field.secret && !v[field.key] ? {} : { [field.key]: v[field.key] }, false)}
        onCancel={onClose}
        testId={`${testId}-fields`}
      />
      {form.failure ? <InlineError failure={form.failure} testId={`${testId}-error`} /> : null}
    </div>
  );
}

/** A command's form in a slideover: its fields starting from `start`'s
 *  values (its fixed fields shown, not editable), a command that asks
 *  confirmed in the host. `form` is the `useFormSubmit` that runs it;
 *  `testId` prefixes the slideover, its confirm and its fields. */
export function FormModal({
  title,
  subtitle,
  start,
  form,
  submitLabel,
  leading,
  onClose,
  testId,
}: {
  title: string;
  /** What the form is about, under its title. */
  subtitle?: string | null;
  start: FormStart | null;
  form: ReturnType<typeof useFormSubmit>;
  submitLabel: string;
  /** Drawn at the left of the form's buttons (an action form's `also`). */
  leading?: ReactNode;
  onClose(): void;
  testId: string;
}) {
  return (
    <TabModal onClose={onClose} title={title} subtitle={subtitle} testId={testId}>
      {form.pending && start ? (
        <CommandConfirm
          label={title}
          command={start.command.id}
          onConfirm={() => void form.submit(form.pending!, true)}
          onCancel={form.cancel}
          details={form.pendingDetails}
          testIdPrefix={`${testId}-confirm`}
        />
      ) : null}
      {start ? (
        <SchemaForm
          schema={start.command.input_schema as Record<string, unknown>}
          initial={start.values}
          overInitial
          fixed={start.fixed}
          choices={start.choices}
          openChoices={start.open_choices}
          fields={start.fields ?? undefined}
          serverErrors={form.serverErrors}
          schemaHelp={false}
          submitLabel={submitLabel}
          leading={leading}
          busy={form.busy}
          onSubmit={(input) => void form.submit(input, false)}
          onCancel={onClose}
          testIdPrefix={`${testId}-fields`}
        />
      ) : null}
      {form.failure ? <InlineError failure={form.failure} testId={`${testId}-error`} /> : null}
    </TabModal>
  );
}

/** The column a tree's labels are drawn as: its declared column (so its
 *  link, icon and tone apply), else the plain `tree.label` column. */
function treeLabelColumn(viz: VizRun["config"], cols: DisplayColumn[], resultColumns: string[]): DisplayColumn | null {
  // A path tree's label is its path's column, drawn by its name.
  const key = viz.tree?.label ?? viz.tree?.path;
  if (!key) return null;
  const declared = cols.find((c) => c.key === key);
  if (declared) return declared;
  const index = resultColumns.indexOf(key);
  return index === -1 ? null : { key, label: key, index, link: null, unitIndex: null, iconIndex: null, toneIndex: null, width: null, format: null, highlight: null, whenIndex: null };
}

function treeValueColumns(viz: VizRun["config"], resultColumns: string[]): TreeVizProps["columns"] {
  const at = (key: string | null | undefined) => {
    const i = key ? resultColumns.indexOf(key) : -1;
    return i < 0 ? null : i;
  };
  return { value: at(viz.tree?.value), count: at(viz.tree?.count) };
}

interface TreeVizProps {
  label: DisplayColumn | null;
  /** Where a row holds its `tree.value` and `tree.count`; null when the viz names none. */
  columns: { value: number | null; count: number | null };
  cell: CellRenderer;
  rowMenu: RowMenu;
  rowLook: RowLook;
  /** The rows `reveal` names: the row to show and the folders above it. */
  revealed?: ((row: SqlCell[]) => boolean) | undefined;
  /** What asked for the reveal (the run's params): another asks again. */
  revealKey?: string | undefined;
}

/** `tree`: nested rows, each branch collapsible. A branch the result
 *  nests is open by default (the closed ones, by `branchKey`, are this
 *  step's history state); a lazy branch (`tree.lazy`) is closed by default
 *  and opens by its id (`lazyOpen`), its row's click or Enter toggling it.
 *  With a `cap` (compact) it draws that many visible rows, in order, and
 *  says how many more: folding a branch frees rows. */
function TreeViz({
  nodes,
  lazyOpen,
  listProps,
  problem,
  cap = null,
  onMore,
  ...rest
}: TreeVizProps & { nodes: TreeNode[]; lazyOpen: CollapsedSet | null; listProps: React.HTMLAttributes<HTMLElement>; problem: string | null; cap?: number | null; onMore?: (() => void) | undefined }) {
  const closed = useCollapsedSet("viz-tree.closed");
  const isOpen = (n: TreeNode, path: string) => treeNodeOpen(n, path, closed, lazyOpen);
  // `reveal`: each revealed lazy folder opens once, of itself (a folder the
  // person then closes stays closed), so the tree reaches the row to show
  // a level at a time; the deepest revealed row is marked and brought into
  // view when first drawn.
  const revealedNodes = rest.revealed ? revealedTreeNodes(nodes, rest.revealed) : [];
  const target = revealedNodes.at(-1) ?? null;
  const opened = useRef<Set<string>>(new Set());
  // The tab is reused for another reveal (Open in Files for another row):
  // the run's params then differ, and its folders open anew, even ones the
  // person closed since.
  const revealKey = useRef(rest.revealKey);
  if (revealKey.current !== rest.revealKey) {
    revealKey.current = rest.revealKey;
    opened.current = new Set();
  }
  const toOpen = lazyOpen ? revealedNodes.filter((r) => r.node.lazy && r.node.id !== null && !opened.current.has(r.node.id)).map((r) => r.node.id!) : [];
  useEffect(() => {
    if (!lazyOpen || toOpen.length === 0) return;
    for (const id of toOpen) opened.current.add(id);
    lazyOpen.set([...new Set([...lazyOpen.ids, ...toOpen])]);
  }, [toOpen.join("\n")]); // eslint-disable-line react-hooks/exhaustive-deps
  const listRef = useRef<HTMLUListElement | null>(null);
  const targetKey = target ? (target.node.id ?? target.path) : null;
  useEffect(() => {
    if (targetKey === null) return;
    listRef.current?.querySelector<HTMLElement>('[data-reveal="true"]')?.scrollIntoView?.({ block: "center" });
  }, [targetKey]);
  // The visible rows' paths, in order, each with how many of the result's
  // rows it stands for: its own (a made folder has none) and, folded, all
  // under it. "+N more" counts those past the cap, so it counts files, not
  // the folder rows made from their paths.
  const visible: { path: string; rows: number }[] = [];
  const rowsIn = (list: readonly TreeNode[]): number => list.reduce((sum, n) => sum + (n.made ? 0 : 1) + rowsIn(n.children), 0);
  const walk = (list: readonly TreeNode[], prefix: string) =>
    list.forEach((n, i) => {
      const path = prefix === "" ? String(i) : `${prefix}.${i}`;
      const open = isOpen(n, path);
      visible.push({ path, rows: (n.made ? 0 : 1) + (open ? 0 : rowsIn(n.children)) });
      if (open) walk(n.children, path);
    });
  walk(nodes, "");
  const shown = cap === null ? null : new Set(visible.slice(0, cap).map((v) => v.path));
  const past = cap === null ? 0 : visible.slice(cap).reduce((sum, v) => sum + v.rows, 0);
  return (
    <>
      {problem ? (
        <div className="ox-error" data-testid="viz-tree-problem">
          {problem}
        </div>
      ) : null}
      <ul ref={listRef} data-testid="viz-tree" style={treeListStyle} {...listProps}>
        {nodes.map((n, i) => (
          <TreeItem key={n.id ?? i} node={n} path={String(i)} closed={closed} lazyOpen={lazyOpen} shown={shown} revealAt={target?.path ?? null} {...rest} />
        ))}
      </ul>
      {past > 0 ? <MoreRow count={past} onMore={onMore} /> : null}
    </>
  );
}

/** What says which branch is closed: its id, else its path, else (a tree
 *  with neither) its place, so rows that come or go move no fold. */
const branchKey = (n: TreeNode, path: string): string => n.id ?? n.path ?? path;

/** Whether tree node `n` (at index path `path`) is open: a lazy branch by
 *  its id in `lazyOpen`, any other branch unless `closed` holds it. */
function treeNodeOpen(n: TreeNode, path: string, closed: CollapsedSet, lazyOpen: CollapsedSet | null): boolean {
  const lazy = n.lazy && lazyOpen !== null && n.id !== null;
  return lazy ? lazyOpen.has(n.id!) : n.branch && !closed.has(branchKey(n, path));
}

/** The row after a compact viz's last: how many rows it doesn't show, a
 *  button asking for them when someone can show them. */
function MoreRow({ count, onMore, testId = "viz-more" }: { count: number; onMore?: (() => void) | undefined; testId?: string }) {
  const text = `+${count} more`;
  return (
    <div data-testid={testId} style={{ padding: "2px 0 0 20px", fontSize: "var(--text-xs)", color: "var(--text-secondary)" }}>
      {onMore ? (
        <button type="button" onClick={onMore} title="Show them all" style={linkStyle}>
          {text}
        </button>
      ) : (
        text
      )}
    </div>
  );
}

/** A row that is no row of the result (a path tree's made folder): it
 *  looks plain and offers nothing. */
const NO_LOOK: RowLookOut = { props: {}, emphasized: false, indent: 0, edge: null, fold: null, picks: false, selected: false };

function TreeItem({
  node,
  path,
  closed,
  lazyOpen,
  shown,
  revealAt,
  ...rest
}: TreeVizProps & { node: TreeNode; path: string; closed: CollapsedSet; lazyOpen: CollapsedSet | null; shown: ReadonlySet<string> | null; revealAt: string | null }) {
  const { label, cell, rowMenu, rowLook } = rest;
  if (shown && !shown.has(path)) return null;
  const lazy = node.lazy && lazyOpen !== null && node.id !== null;
  const open = treeNodeOpen(node, path, closed, lazyOpen);
  const toggle = () => (lazy ? lazyOpen!.toggle(node.id!) : closed.toggle(branchKey(node, path)));
  const look = node.made ? NO_LOOK : rowLook(node.row);
  // A made folder opens and closes on a click; it is nothing to act on.
  const menu = node.made ? { onClick: toggle } : rowMenu(node.row);
  // A lazy branch's row opens on a plain click or Enter; a control or link
  // in it, and a marking click, keep their meaning.
  const props =
    lazy && !node.made
      ? {
          ...menu,
          onClick: (e: React.MouseEvent) => {
            if (e.metaKey || e.ctrlKey || e.shiftKey || (e.target as Element).closest("a, button, input, select, textarea")) return menu.onClick?.(e);
            toggle();
          },
          onKeyDown: (e: React.KeyboardEvent) => {
            if (e.key === "Enter" && e.target === e.currentTarget) {
              e.preventDefault();
              toggle();
              return;
            }
            (menu as ReturnType<RowMenu>).onKeyDown(e);
          },
        }
      : menu;
  // A path tree's row reads as its name (a made folder's as its joined
  // names); its own column, when declared, still links it.
  const text = node.made ? node.label : label ? cell(node.row, label, node.path !== undefined ? node.label : undefined) : node.label;
  const children = node.children.map((c, i) => [c, `${path}.${i}`] as const).filter(([, p]) => !shown || shown.has(p));
  return (
    <li data-testid="viz-tree-node">
      <div
        data-testid="viz-tree-row"
        className={[look.picks || lazy || node.made ? "ox-clickable" : "", look.selected || path === revealAt ? "ox-selected" : ""].filter(Boolean).join(" ") || undefined}
        style={{ display: "flex", alignItems: "center", gap: 4, padding: "2px 0", ...(look.emphasized || look.selected ? emphasisStyle : {}) }}
        {...props}
        {...look.props}
        {...(path === revealAt ? { "data-reveal": "true" } : {})}
      >
        {node.branch ? (
          <button
            type="button"
            aria-expanded={open}
            aria-label={open ? "Collapse" : "Expand"}
            onClick={(e) => {
              e.stopPropagation();
              toggle();
            }}
            style={disclosureStyle}
          >
            <DisclosureGlyph open={open} />
          </button>
        ) : (
          <span style={{ display: "inline-block", width: 16, flexShrink: 0 }} />
        )}
        <span data-testid="viz-tree-label" title={node.path} style={treeLabelStyle}>
          {text}
        </span>
        <TreeRowValue node={node} columns={rest.columns} />
        {node.marks && node.marks.length > 0 ? (
          <MarksCell marks={node.marks.map((m) => ({ text: m.letter, tone: m.tone, hint: m.status }))} style={{ marginLeft: "auto", paddingLeft: 6 }} />
        ) : null}
      </div>
      {open && node.state === "loading" ? (
        <DelayedLoading>
          <div data-testid="viz-tree-loading" style={{ ...treeNoteStyle }}>
            Loading…
          </div>
        </DelayedLoading>
      ) : null}
      {open && node.state && node.state !== "loading" ? (
        <div className="ox-error" data-testid="viz-tree-error" style={treeNoteStyle}>
          {node.state.error}
        </div>
      ) : null}
      {children.length > 0 && open ? (
        <ul style={{ ...treeListStyle, paddingLeft: 16 }}>
          {node.children.map((c, i) => (
            <TreeItem key={c.id ?? i} node={c} path={`${path}.${i}`} closed={closed} lazyOpen={lazyOpen} shown={shown} revealAt={revealAt} {...rest} />
          ))}
        </ul>
      ) : null}
    </li>
  );
}

/** A tree row's label: it gives way first, cut with "…" (its path, when
 *  it has one, on hover). */
const treeLabelStyle: CSSProperties = { minWidth: 0, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap", display: "block" };

/** A tree row's `value` (its first line, the whole on hover) and `count`,
 *  beside its label. */
function TreeRowValue({ node, columns }: { node: TreeNode; columns: TreeVizProps["columns"] }) {
  const read = (at: number | null) => (at === null ? null : (node.row[at] ?? null));
  const value = read(columns.value);
  const count = read(columns.count);
  const whole = value === null ? "" : String(value);
  const [first = "", ...rest] = whole.split("\n");
  return (
    <>
      {whole !== "" ? (
        <span data-testid="viz-tree-value" title={whole} style={treeValueStyle}>
          : {rest.length > 0 ? `${first} …` : first}
        </span>
      ) : null}
      {count !== null ? <span style={{ color: "var(--text-secondary)" }}>({String(count)})</span> : null}
    </>
  );
}

const treeValueStyle: CSSProperties = { minWidth: 0, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap", color: "var(--text-secondary)" };

const treeNoteStyle: CSSProperties = { paddingLeft: 36, color: "var(--text-secondary)", fontSize: "var(--text-xs)" };

/** A row's `expand` column, as the set of opened ones names it. */
function expansionKey(c: DisplayColumn, row: SqlCell[]): string {
  return `${c.key}:${JSON.stringify(row)}`;
}

const expansionStyle: CSSProperties = { padding: "4px 0 8px 20px" };

/** What an `expand` column's row opens: the page it names, drawn by the
 *  page host (`VizPagesContext`); outside a page node, nothing. */
function RowExpansion(props: {
  target: string;
  params: Record<string, SqlCell>;
  streamId: string | null;
  onOpenPage?(ref: TabRef): void;
}) {
  const pages = useVizPages();
  return pages ? <pages.Expansion target={props.target} params={props.params} streamId={props.streamId} onOpenPage={props.onOpenPage} /> : null;
}

/** What a link's `onNavigate` is: a page built from the row goes to the
 *  host's opener when one is given; a ref string always opens through
 *  `openRef`. */
function tabNavigate(target: LinkTarget, onOpenPage?: (ref: TabRef) => void): (() => void) | undefined {
  return typeof target !== "string" && onOpenPage ? () => onOpenPage(target) : undefined;
}

/** `timeline`: entries oldest first, each linked through its ref. */
function TimelineViz({
  entries,
  onOpenPage,
  rowMenu,
}: {
  entries: ReturnType<typeof timelineEntries>;
  onOpenPage?(ref: TabRef): void;
  rowMenu: RowMenu;
}) {
  return (
    <ol data-testid="viz-timeline" style={{ listStyle: "none", padding: 0, margin: 0, borderLeft: "2px solid var(--border-subtle)" }}>
      {entries.map((e, i) => {
        const ref = e.ref && parseUri(e.ref) ? e.ref : null;
        return (
          <li key={i} data-testid={`viz-timeline-entry-${i}`} style={{ padding: "4px 0 4px 12px" }} {...rowMenu(e.row)}>
            <div style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)" }}>{e.at}</div>
            <div>
              {ref ? (
                <RouteLink to={ref} style={linkStyle}>
                  {e.label}
                </RouteLink>
              ) : (
                e.label
              )}
            </div>
          </li>
        );
      })}
    </ol>
  );
}

/** `detail`: the first row as label/value pairs. An empty value reads
 *  "(none)", a word rather than a mark beside its label; a column with a
 *  `when` is a fact only while that column of the row is truthy. */
function DetailViz({ row, cols, cell, rowMenu, buttons }: { row: SqlCell[]; cols: DisplayColumn[]; cell: CellRenderer; rowMenu: RowMenu; buttons: (key: string) => ReactNode }) {
  const value = (c: DisplayColumn) => ((row[c.index] ?? null) === null ? <span className="ox-faint">(none)</span> : cell(row, c));
  const drawn = cols.filter((c) => c.whenIndex === null || truthyCell(row[c.whenIndex]));
  return (
    <div style={{ display: "flex", alignItems: "flex-start", gap: 8 }}>
      <div style={{ flex: 1, minWidth: 0 }}>
        <Facts testId="viz-detail" facts={drawn.map((c) => ({ key: c.key, label: c.label, value: value(c), actions: buttons(c.key) }))} {...rowMenu(row)} />
      </div>
    </div>
  );
}

const STEP_MARK: Record<StepStatus, { mark: string; color: string; label: string }> = {
  done: { mark: "✓", color: "var(--diff-add-fg)", label: "Done" },
  active: { mark: "▶", color: "var(--accent)", label: "In progress" },
  failed: { mark: "✗", color: "var(--severity-critical)", label: "Failed" },
  pending: { mark: "○", color: "var(--text-muted)", label: "Pending" },
};

/** `steps`: an ordered checklist. */
function StepsViz({ steps, rowMenu }: { steps: ReturnType<typeof stepItems>; rowMenu: RowMenu }) {
  return (
    <ol data-testid="viz-steps" style={{ listStyle: "none", padding: 0, margin: 0 }}>
      {steps.map((s, i) => {
        const m = STEP_MARK[s.status];
        return (
          <li key={i} data-testid={`viz-step-${i}`} data-status={s.status} style={{ display: "flex", gap: 8, padding: "3px 0" }} {...rowMenu(s.row)}>
            <span title={m.label} aria-label={m.label} style={{ color: m.color, width: 16, textAlign: "center" }}>
              {m.mark}
            </span>
            <span style={{ color: s.status === "pending" ? "var(--text-secondary)" : undefined }}>
              {i + 1}. {s.label}
            </span>
          </li>
        );
      })}
    </ol>
  );
}

/** `hunks`: each file and its revisions; expanding one shows its diff in
 *  the diff viewer (one at a time — each is an editor). */
function HunksViz({ rows, streamId, rowMenu }: { rows: ReturnType<typeof hunkRows>; streamId: string | null; rowMenu: RowMenu }) {
  // At most one diff is open (each is an editor); it is this step's history state.
  const openSet = useCollapsedSet("viz-hunks.open", rows.length === 1 ? ["0"] : []);
  const open = openSet.ids.length > 0 ? Number(openSet.ids[0]) : null;
  const setOpen = (next: (o: number | null) => number | null) => {
    const to = next(open);
    openSet.set(to === null ? [] : [String(to)]);
  };
  return (
    <div data-testid="viz-hunks">
      {rows.map((r, i) => (
        <section key={i} data-testid={`viz-hunk-${i}`} style={{ borderBottom: "1px solid var(--border-subtle)" }} {...rowMenu(r.row)}>
          <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
            <button
              type="button"
              aria-expanded={open === i}
              onClick={() => setOpen((o) => (o === i ? null : i))}
              style={{ ...disclosureStyle, flex: 1, textAlign: "left", padding: "6px 0", display: "flex", gap: 6 }}
            >
              <DisclosureGlyph open={open === i} />
              <span style={{ fontFamily: "var(--font-mono)" }}>{r.path}</span>
              <span style={{ color: "var(--text-secondary)" }}>
                {r.from} → {r.to}
              </span>
            </button>
          </div>
          {open === i ? (
            <div style={{ height: 360 }}>
              <DiffPane
                streamId={streamId ?? ""}
                spec={{ path: r.path, leftVersion: r.from, rightVersion: r.to, baseLabel: r.from }}
                visible
              />
            </div>
          ) : null}
        </section>
      ))}
    </div>
  );
}


/** A chart's marks as rows: each mark (of `marks`, each holding its row)
 *  picks its row the way a table row does (its column's `select`), else
 *  opens its `uri` where the chart has one (`onOpen`), and has the row's
 *  menu. */
function chartMarks(
  run: VizRun,
  onSetParam: VizViewProps["onSetParam"],
  rowMenu: RowMenu,
  marks: readonly { row: SqlCell[]; uri?: string | null }[],
  onOpen?: (uri: string) => void,
): ChartMarks {
  const picks = rowPicks(run, onSetParam);
  const opens = (i: number) => (onOpen && marks[i]!.uri) || null;
  return {
    pick: (i) => {
      const uri = opens(i);
      if (picks) picks.pick(marks[i]!.row);
      else if (uri) onOpen!(uri);
    },
    selected: (i) => picks?.selected(marks[i]!.row) ?? false,
    live: (i) => picks != null || opens(i) !== null,
    menu: (i) => rowMenu.mark(marks[i]!.row),
  };
}

function LineViz({ run, onSetParam, rowMenu }: { run: VizRun; onSetParam: VizViewProps["onSetParam"]; rowMenu: RowMenu }) {
  const series = lineSeries(run.config, run.result);
  // A drag across the chart sets its `select_range` param to the span.
  const rangeParam = run.config.chart?.select_range ?? null;
  const onSelectRange = rangeParam && onSetParam ? (from: number, to: number) => onSetParam(rangeParam, rangeValue({ from, to }, Date.now())) : undefined;
  // The window the param holds, read as the rail's range control reads it.
  const held = rangeParam ? run.params[rangeParam] : null;
  const shade = typeof held === "string" && held !== "" ? resolveRange(held, Date.now()) : null;
  return (
    <div data-testid="viz-line">
      {series.map((s) => (
        <div key={s.name} data-testid="viz-line-series" style={{ marginBottom: 12 }}>
          {s.name ? <div style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)" }}>{s.name}</div> : null}
          <TrendChart
            points={s.points}
            target={s.target}
            byDay={s.byDay}
            width={640}
            height={180}
            onSelectRange={onSelectRange}
            shade={shade}
            marks={chartMarks(run, onSetParam, rowMenu, s.points)}
          />
        </div>
      ))}
    </div>
  );
}

/** What a treemap's or flame graph's leaf does: pick its row when a column
 *  selects, else follow the viz's first column link. */
function leafAct(
  run: VizRun,
  onSetParam: VizViewProps["onSetParam"],
  onOpenPage: ((ref: TabRef) => void) | undefined,
  nav: ReturnType<typeof useOptionalPageNavigation>,
  rowMenu: RowMenu,
): LeafAct {
  const picks = rowPicks(run, onSetParam);
  const linkCol = run.config.columns.find((c) => c.link);
  if (picks) return { act: picks.pick, selected: picks.selected, live: true, menu: rowMenu.mark };
  return {
    act: (row) => {
      if (!linkCol?.link) return;
      const ref = cellLinkRef(linkCol.link, linkCol.key, row, run.result.columns);
      if (typeof ref === "string") (nav?.openRef ?? openRefInWindow)(ref, {});
      else if (ref) onOpenPage?.(ref);
    },
    selected: () => false,
    live: !!linkCol?.link,
    menu: rowMenu.mark,
  };
}

function NumberViz({ value, compact }: { value: SqlCell; compact: boolean }) {
  const title = typeof value === "number" ? formatMetricValueExact(value) : undefined;
  const text = typeof value === "number" ? formatMetricValue(value) : formatCell(value);
  // A compact strip shows it inline; anywhere else it is the place's figure.
  if (compact) {
    return (
      <span data-testid="viz-number" title={title} style={{ color: "var(--text-secondary)", fontWeight: 500 }}>
        {text}
      </span>
    );
  }
  return <Stat testId="viz-number" big value={text} title={title} />;
}

interface RowsVizProps {
  rows: SqlCell[][];
  cols: DisplayColumn[];
  cell: CellRenderer;
  /** Right-click on a row (per-row actions are right-click only). */
  rowMenu: RowMenu;
  /** Groups, emphasis, depth and dragging; absent, plain rows. */
  view?: RowsView;
  /** A table's header row; on unless the viz says `hide_header`. */
  header?: boolean;
  /** The row `reveal` names, brought into view when it is drawn. */
  revealed?: (row: SqlCell[]) => boolean;
  /** A table's rows each on one line, a long cell cut (`single_line`). */
  singleLine?: boolean;
}

/** The rows in drawing order, each with its index in the result (its
 *  test id), under their group's heading when the viz is grouped. */
function sections(rows: SqlCell[][], view: RowsView | undefined): { group: RowGroup | null; rows: [SqlCell[], number][] }[] {
  const index = new Map(rows.map((r, i) => [r, i] as const));
  const groups = view?.groups;
  if (!groups) return [{ group: null, rows: rows.map((r, i) => [r, i]) }];
  return groups.map((g) => ({ group: g, rows: view.folded(g) ? [] : g.rows.map((r) => [r, index.get(r) ?? 0]) }));
}

const noLook: RowLookOut = { props: {}, emphasized: false, indent: 0, edge: null, fold: null, picks: false, selected: false };

/** `dense` (a compact view, a rail panel): each row one tight line, its
 *  other columns small beside the headline, no divider. */
function ListViz({ rows, cols, cell, rowMenu, view, dense = false }: RowsVizProps & { dense?: boolean }) {
  const [head, ...rest] = cols;
  // One row; `nested` (inside its parent's panel): the panel insets it, so
  // it isn't indented too; `last` in a panel: no rule under it.
  const rowEl = (row: SqlCell[], i: number, nested = false, last = false) => {
    const look = view?.rowLook(row) ?? noLook;
    const indent = nested ? 0 : look.indent;
    return (
      <li
        key={i}
        data-testid={`viz-row-${i}`}
        data-dense={dense ? "true" : undefined}
        data-cursor={view?.cursor.isCursor(row) ? "true" : undefined}
        className={look.picks ? "ox-clickable" : undefined}
        onMouseMove={(e) => pointerMoved(e) && view?.cursor.point(row)}
        style={{
          ...(dense ? denseRowStyle : listRowStyle),
          ...(last ? { borderBottom: "none" } : {}),
          ...(look.emphasized || look.selected ? emphasisStyle : {}),
          ...(indent ? { paddingLeft: indent } : {}),
          ...(look.edge ? { borderLeft: `3px solid ${look.edge}`, paddingLeft: Math.max(indent, 8) } : {}),
        }}
        {...rowMenu(row)}
        {...look.props}
      >
        <div style={dense ? denseHeadStyle : undefined}>
          {look.fold ? (
            <button
              type="button"
              data-testid={`viz-row-fold-${i}`}
              aria-expanded={look.fold.open}
              aria-label={look.fold.open ? "Fold its children away" : "Show its children"}
              className="ox-link"
              style={dense ? { ...foldStyle, flexShrink: 0 } : foldStyle}
              onClick={look.fold.toggle}
            >
              <DisclosureGlyph open={look.fold.open} />
            </button>
          ) : null}
          {head ? dense ? <span style={denseCellStyle}>{cell(row, head)}</span> : cell(row, head) : null}
        </div>
        {/* A cell with no value is left out, not drawn as "—". */}
        {rest.some((c) => row[c.index] !== null && row[c.index] !== undefined) ? (
          <div style={dense ? denseRestStyle : { color: "var(--text-secondary)", fontSize: "var(--text-sm)" }}>
            {rest.filter((c) => row[c.index] !== null && row[c.index] !== undefined).map((c, j) => (
              <span key={c.key}>
                {j > 0 ? " · " : null}
                {cell(row, c)}
              </span>
            ))}
          </div>
        ) : null}
        {view?.detail(row, i)}
      </li>
    );
  };
  // A full-width `depth` list draws a parent and its children as one panel
  // (the kit's `ox-nest`; panels nest); a folded parent is its panel's top
  // line alone. A compact list (a rail panel) indents instead.
  const nests = !dense && rows.some((r) => (view?.rowLook(r) ?? noLook).indent > 0 || (view?.rowLook(r) ?? noLook).fold);
  const nodeEl = (n: RowNest, nested: boolean, last: boolean): React.ReactElement => {
    const parent = n.kids.length > 0 || !!(view?.rowLook(n.row) ?? noLook).fold;
    if (!parent) return rowEl(n.row, n.i, nested, last);
    return (
      <li key={`nest-${n.i}`} data-testid={`viz-nest-${n.i}`} className="ox-nest">
        <ul style={{ listStyle: "none", padding: 0, margin: 0 }}>
          {rowEl(n.row, n.i, true, n.kids.length === 0)}
          {n.kids.map((k, j) => nodeEl(k, true, j === n.kids.length - 1))}
        </ul>
      </li>
    );
  };
  const depthOf = (r: SqlCell[]) => Math.round((view?.rowLook(r) ?? noLook).indent / DEPTH_INDENT);
  return (
    <>
      <ul data-testid="viz-list" style={{ listStyle: "none", padding: 0, margin: 0 }} {...(view?.cursor.listProps as React.HTMLAttributes<HTMLUListElement>)}>
        {sections(rows, view).map(({ group, rows: inGroup }) => (
          <Fragment key={group?.key ?? ""}>
            {group && view ? <li style={{ listStyle: "none" }}>{view.heading(group)}</li> : null}
            {nests ? nestRows(inGroup, depthOf).map((n) => nodeEl(n, false, false)) : inGroup.map(([row, i]) => rowEl(row, i))}
            {group && !view?.folded(group) && group.total > group.rows.length ? (
              <li>
                <MoreRow count={group.total - group.rows.length} onMore={view?.onMore} testId={`viz-group-more-${group.key}`} />
              </li>
            ) : null}
          </Fragment>
        ))}
      </ul>
    </>
  );
}

/** `board`: a column per group (its `values` first, empty ones too), its
 *  heading over its cards; a card is a list row — the same marks, menu,
 *  keys and drags — and a drop on a column's empty space lands at its
 *  end. */
function BoardViz({ rows, cols, cell, rowMenu, view }: RowsVizProps) {
  const [head, ...rest] = cols;
  const index = new Map(rows.map((r, i) => [r, i] as const));
  return (
    <div data-testid="viz-board" className="ox-board" {...(view?.cursor.listProps as React.HTMLAttributes<HTMLDivElement>)}>
      {(view?.groups ?? []).map((g) => (
        <section key={g.key} data-testid={`viz-board-column-${g.key}`} className="ox-board-column" {...view?.groupDrop(g)}>
          {view?.heading(g)}
          <ul style={{ listStyle: "none", padding: 0, margin: 0 }}>
            {(view?.folded(g) ? [] : g.rows).map((row) => {
              const i = index.get(row) ?? 0;
              const look = view?.rowLook(row) ?? noLook;
              return (
                <li
                  key={i}
                  data-testid={`viz-row-${i}`}
                  className="ox-card"
                  data-cursor={view?.cursor.isCursor(row) ? "true" : undefined}
                  onMouseMove={(e) => pointerMoved(e) && view?.cursor.point(row)}
                  style={look.emphasized || look.selected ? emphasisStyle : undefined}
                  {...rowMenu(row)}
                  {...look.props}
                >
                  <div>{head ? cell(row, head) : null}</div>
                  {rest.length > 0 ? (
                    <div style={{ color: "var(--text-secondary)", fontSize: "var(--text-sm)" }}>
                      {rest.map((c, j) => (
                        <span key={c.key}>
                          {j > 0 ? " · " : null}
                          {cell(row, c)}
                        </span>
                      ))}
                    </div>
                  ) : null}
                </li>
              );
            })}
          </ul>
        </section>
      ))}
    </div>
  );
}

function TableViz({ rows, cols, cell, rowMenu, view, header, revealed, singleLine = false }: RowsVizProps) {
  // Each row with its index in the result: its test id.
  type Row = [SqlCell[], number];
  // A `lanes` column: the graph the drawn rows form, in their order.
  const lanesCol = cols.find((c) => c.format === "lanes") ?? null;
  const lanes = useMemo(() => {
    if (lanesCol === null) return null;
    const { rows: laid, width } = laneLayout(
      rows.map((row) => ({ id: String(row[lanesCol.index] ?? ""), parents: parentsOf(lanesCol.parentsIndex == null ? undefined : row[lanesCol.parentsIndex]) })),
    );
    return { byRow: new Map(rows.map((row, i) => [row, laid[i]!])), width };
  }, [rows, lanesCol]);
  const columns: DataColumn<Row>[] = cols.map((c) =>
    c === lanesCol && lanes
      ? {
          key: c.key,
          label: "",
          width: lanesWidth(lanes.width),
          wrap: "nowrap",
          render: ([row]) => {
            const laid = lanes.byRow.get(row);
            return laid ? <LaneCell row={laid} width={lanes.width} /> : null;
          },
        }
      : {
          key: c.key,
          label: c.label,
          width: c.width ?? undefined,
          wrap: columnWrap(
            c.format,
            c.unitIndex !== null,
            rows.map((row) => formatCell(row[c.index] ?? null, c.unitIndex === null ? undefined : (row[c.unitIndex] ?? null), c.format)),
          ),
          render: ([row]) => cell(row, c),
        },
  );
  // One line per row: every cell cut to its column, its whole text on hover.
  if (singleLine) for (const c of columns) Object.assign(c, { wrap: "nowrap", truncate: true });
  // The `reveal` row comes into view when it is first drawn.
  const tableRef = useRef<HTMLDivElement | null>(null);
  const revealedRow = revealed ? rows.find((row) => revealed(row)) : undefined;
  const revealedAt = revealedRow === undefined ? null : rows.indexOf(revealedRow);
  useEffect(() => {
    if (revealedAt === null) return;
    const el = tableRef.current?.querySelector<HTMLElement>('[data-reveal="true"]');
    el?.scrollIntoView?.({ block: "nearest" });
  }, [revealedAt]);
  // A row ends in its menu's button when the menu holds more than Add to
  // Context; a table none of whose rows does has no column for it.
  // The ☰'s box plus room: 36px with a mouse, a finger's size on touch.
  if (rows.some((row) => rowMenu.has(row))) columns.push({ key: "__row-menu", label: "", width: "calc(var(--hit-min) + 12px)", truncate: false, wrap: "nowrap", render: ([row]) => rowMenu.button(row) });
  const parts = sections(rows, view);
  return (
    <div ref={tableRef} style={{ display: "contents" }}>
    <DataTable<Row>
      testId="viz-table"
      header={header}
      tableProps={view?.cursor.listProps as React.HTMLAttributes<HTMLTableElement>}
      columns={columns}
      groups={parts.map(({ group, rows: inGroup }) => ({
        key: group?.key ?? "",
        heading: group && view ? view.heading(group) : null,
        rows: inGroup,
      }))}
      rowKey={([, i]) => i}
      rowDetail={([row, i]) => view?.detail(row, i) ?? null}
      rowProps={([row, i]) => {
        const look = view?.rowLook(row) ?? noLook;
        return {
          "data-testid": `viz-row-${i}`,
          "data-cursor": view?.cursor.isCursor(row) ? "true" : undefined,
          onMouseMove: (e: React.MouseEvent) => {
            if (pointerMoved(e)) view?.cursor.point(row);
          },
          className:
            [look.emphasized ? "ox-emphasis" : "", look.picks ? "ox-clickable" : "", look.selected ? "ox-selected" : ""].filter(Boolean).join(" ") ||
            undefined,
          ...rowMenu(row),
          ...(look.props as RowProps),
          ...(revealed?.(row) ? { "data-reveal": "true" } : {}),
        };
      }}
      cellStyle={([row], c, j) => {
        const look = j === 0 ? (view?.rowLook(row) ?? noLook) : noLook;
        const style = {
          // The lanes run the row's full height: no padding, the lines placed in it.
          ...(lanesCol !== null && c.key === lanesCol.key ? { padding: 0, position: "relative" as const } : {}),
          ...(look.indent ? { paddingLeft: `calc(var(--space-2) + ${look.indent}px)` } : {}),
          ...(look.edge ? { borderLeft: `3px solid ${look.edge}` } : {}),
        };
        return Object.keys(style).length > 0 ? style : undefined;
      }}
    />
    </div>
  );
}

const treeListStyle: CSSProperties = { listStyle: "none", padding: 0, margin: 0 };
const disclosureStyle: CSSProperties = {
  background: "none",
  border: "none",
  padding: 0,
  width: 18,
  display: "inline-flex",
  alignItems: "center",
  justifyContent: "center",
  flexShrink: 0,
  color: "var(--text-secondary)",
  cursor: "pointer",
  font: "inherit",
};
/** A list's rows stand apart: room above and below each, and a rule between
 *  them, so two long rows never read as one block. */
/** A parent row's fold: a bare arrow before its title, not a button. */
const foldStyle: CSSProperties = { background: "transparent", border: "none", padding: 0, marginRight: 6, color: "var(--text-secondary)", cursor: "pointer", font: "inherit" };
const listRowStyle: CSSProperties = { padding: "12px 0", borderBottom: "1px solid var(--border-subtle)" };
/** A compact list's row: one line, headline left, the rest right. */
const denseRowStyle: CSSProperties = { display: "flex", alignItems: "center", gap: 8, padding: "3px 0", minHeight: 22 };
/** Its head: the fold arrow and the cell side by side, the cell shrinking
 *  so its own text is cut. As one nowrap block, the cell (an inline box as
 *  wide as the head) ran past the arrow and the whole box, icon and title,
 *  was cut to "…". */
const denseHeadStyle: CSSProperties = { flex: 1, minWidth: 0, display: "flex", alignItems: "center", overflow: "hidden" };
const denseCellStyle: CSSProperties = { flex: 1, minWidth: 0, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" };
const denseRestStyle: CSSProperties = { color: "var(--text-muted)", fontSize: "var(--text-xs)", whiteSpace: "nowrap", flexShrink: 0 };
/** An `emphasis` row: the soft accent wash an active row gets. */
const emphasisStyle: CSSProperties = { background: "var(--accent-soft-bg)", fontWeight: 500 };
/** A group's heading: the rail's sub-heading look. */
const groupHeadingStyle: CSSProperties = {
  display: "flex",
  alignItems: "center",
  gap: 6,
  padding: "10px 0 4px",
  fontSize: "var(--text-xs)",
  fontWeight: 600,
  color: "var(--text-secondary)",
  textTransform: "uppercase",
  letterSpacing: 0.4,
};
const groupActionStyle: CSSProperties = {
  background: "none",
  border: "none",
  padding: "0 4px",
  color: "var(--text-muted)",
  cursor: "pointer",
  font: "inherit",
  fontSize: "var(--text-xs)",
  textTransform: "none",
};
const linkStyle: CSSProperties = {
  background: "none",
  border: "none",
  padding: 0,
  color: "var(--text-link, var(--accent))",
  cursor: "pointer",
  textAlign: "left",
  font: "inherit",
};

/** A viz param as text, or null when it is unset or empty. */
function paramText(value: SqlCell | undefined): string | null {
  return value === undefined || value === null || value === "" ? null : String(value);
}
