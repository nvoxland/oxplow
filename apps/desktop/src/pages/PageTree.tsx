/// A page file's run, drawn (`.context/pages-and-tabs.md` "Page files"):
/// the server resolved the tree (a switch to its child in view, an embed
/// to its page's run), so this draws what `RunNode`s it was given, each
/// looked up by id in the run's page. A viz node is drawn by the page viz
/// components (`VizView`) as the `VizRun` `nodeRunOf` makes of it,
/// its actions pressed on the open run (`useNodeActions`).
///
/// Every node's root carries `data-node` with its id (an embed's nodes
/// `<embed>/<id>`, as the server names them for actions) and registers in
/// the `NodeRegistry`, so the host can land on `#node=<id>`.
import { ActionPoint } from "../components/ActionPoint.js";
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { Minimize2 } from "lucide-react";

import { Markdown } from "../components/Markdown/Markdown.js";
import { Replaced } from "../components/Replaced.js";
import { Section } from "../kit/Section.js";
import { Tabs } from "../kit/Tabs.js";
import { Tile, TileGrid, TileSlot } from "../kit/Tiles.js";
import type { PickedRow } from "./railGroups.js";
import { FormSourceContext } from "../viz/formSource.js";
import { VizActionRunnerContext } from "../viz/vizActionRunner.js";
import { ActionForm, VizView, useVizActions } from "../viz/VizView.js";
import { actionOptionsOf } from "../viz/vizModel.js";
import { CollapsibleSections } from "../components/CollapsibleSections.js";
import { actionHelp, actionEnabled, drawnRow, offeredWholePage } from "../viz/vizActions.js";
import { CommandConfirm } from "../components/CommandConfirm.js";
import { hasOpenLayer } from "../kit/openLayer.js";
import { useTabVisible } from "../tabs/TabVisible.js";
import { nodeById, nodeRunOf } from "../viz/nodeRun.js";
import { vizFills } from "./railHas.js";
import type { TabRef } from "../tabs/tabState.js";
import type { Node, Page, PageRun, RunNode, SqlCell } from "../tauri-bridge/generated/bindings.js";
import { PageActionContext, PageFormsContext, useNodeActions, useNodeForms } from "./useNodeActions.js";
import { usePageBranches } from "./pageBranches.js";
import { ComponentNode } from "./PageComponent.js";
import { pageData } from "../viz/componentBridge.js";
import { declaredParams, namedLoader, parsePageRef, usePageReads } from "./pageReads.js";
import { firstLoader } from "./firstLoader.js";
import { expandableSections, nodeTitle, subtreeHas } from "./pageExpand.js";
import { TablePresentation } from "./TablePresentation.js";
import { VizPagesContext, type ExpansionProps, type VizPages } from "../viz/vizPages.js";
import { HostedViewContext } from "../viz/hostedView.js";
import { usePageRunsStore, usePageRunWith } from "../pageRuns.js";
import { DashboardGrid } from "./DashboardGrid.js";

// --- The registry --------------------------------------------------------

/** The drawn nodes' root elements, by (prefixed) id. */
export interface NodeRegistry {
  register(id: string, el: HTMLElement | null): void;
  get(id: string): HTMLElement | undefined;
  /** Told each time a node registers; returns an unsubscribe. */
  subscribe(listener: () => void): () => void;
}

export function createNodeRegistry(): NodeRegistry {
  const els = new Map<string, HTMLElement>();
  const listeners = new Set<() => void>();
  return {
    register(id, el) {
      if (!el) {
        els.delete(id);
        return;
      }
      els.set(id, el);
      for (const l of [...listeners]) l();
    },
    get: (id) => els.get(id),
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

export const NodeRegistryContext = createContext<NodeRegistry | null>(null);

/** How long a node landed on stays marked. */
export const FOCUS_MS = 1500;

/** Land on node `focusId` (a link's `#node=<id>`): scroll it into view and
 *  mark it (`data-focused`) for `ms`, once per id — when it is drawn, or as
 *  soon as it registers. */
export function useNodeFocus(registry: NodeRegistry, focusId: string | null, ms: number = FOCUS_MS): void {
  useEffect(() => {
    if (!focusId) return;
    let landed: HTMLElement | null = null;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const unmark = () => {
      if (!landed) return;
      landed.removeAttribute("data-focused");
      landed.style.outline = "";
    };
    const land = () => {
      if (landed) return;
      const el = registry.get(focusId);
      if (!el) return;
      landed = el;
      el.scrollIntoView?.({ block: "start" });
      el.setAttribute("data-focused", "true");
      // The kit stylesheet has no rule for it yet.
      el.style.outline = "2px solid var(--accent)";
      timer = setTimeout(unmark, ms);
    };
    land();
    const off = registry.subscribe(land);
    return () => {
      off();
      if (timer) clearTimeout(timer);
      unmark();
    };
  }, [registry, focusId, ms]);
}

// --- The tree ------------------------------------------------------------

export interface PageTreeProps {
  run: PageRun;
  /** The open run its actions are pressed on; null until it opens. */
  runId: string | null;
  /** What to draw: the run's view (default) or its rail. */
  root?: RunNode;
  /** An embedded page's nodes' prefix (`<embed>/`). */
  prefix?: string;
  streamId?: string | null;
  onOpenPage?(ref: TabRef, opts?: { newTab?: boolean }): void;
  /** Set one of the page's params (a row that picks); without it rows
   *  are no picks. */
  onSetParam?(name: string, value: SqlCell, row?: PickedRow): void;
  /** Drawn small (a rail panel): its vizes compact, a few rows each. */
  compact?: boolean;
  /** Asks for the next size up: a compact viz's "+N more" calls it (a
   *  rail panel grows to the whole rail; grown, it opens its page). */
  onMore?(): void;
  /** Compact but not cut at a few rows (a rail panel grown to the whole
   *  rail): every row, except a list's groups capped by `group.grown`. */
  uncapped?: boolean;
  /** Its vizes' whole-viz actions as buttons above them; default: unless
   *  compact (an expanded row's page is compact and keeps them). */
  partButtons?: boolean;
  /** The full page shell offers a different presentation of any of the
   *  page's own tables (an embedded page's are its own page's to offer):
   *  `given` is the params the person set. */
  showAs?: { onSaved?: (uri: string) => void; inlineYaml?: string; given: Record<string, SqlCell> };
  /** The titled section filling the tab (the tab's `#expand=<id>`), and
   *  how a section asks for it or to give it back. Without `onExpand`
   *  (and in a compact tree) no section has an Expand button. */
  expanded?: string | null;
  onExpand?(id: string | null): void;
}

/** How a node sits in its parent: on its own, a stack's section, a
 *  grid's tile. */
type Placement = "bare" | "section" | "tile";

interface NodeViewProps extends Omit<PageTreeProps, "root"> {
  at: RunNode;
  placement: Placement;
}

/** What the page's sections need to fill the tab: set by the outermost
 *  tree, read by every node of it, an embed's too. */
interface ExpandState {
  expanded: string | null;
  sections: ReadonlySet<string>;
  toggle(id: string): void;
  back(): void;
}
const ExpandContext = createContext<ExpandState | null>(null);
/** Inside the expanded node: its own nodes are all shown. */
const ExpandedInsideContext = createContext(false);

export function PageTree(props: PageTreeProps) {
  const { root = props.run.tree, expanded = null, onExpand, ...rest } = props;
  const tree = <NodeView {...rest} at={root} placement="bare" />;
  const sections = useMemo(() => (!props.prefix && !props.compact && onExpand ? expandableSections(props.run) : NO_SECTIONS), [props.prefix, props.compact, onExpand, props.run]);
  const state = useMemo<ExpandState | null>(
    () =>
      onExpand && sections.size > 0
        ? { expanded: expanded && sections.has(expanded) ? expanded : null, sections, toggle: (id) => onExpand(expanded === id ? null : id), back: () => onExpand(null) }
        : null,
    [onExpand, sections, expanded],
  );
  // It ran nothing, for want of a capability or a store: it says so where
  // its body would be. On another page it has nothing to say.
  if (props.run.inactive) return props.prefix ? null : <p className="ox-muted" data-testid="page-inactive">{props.run.inactive.message}</p>;
  // Outermost only: an embed's sections fold under the page they're on.
  if (props.prefix) return tree;
  return (
    <ExpandContext.Provider value={state}>
      <CollapsibleSections testIdPrefix="page">{tree}</CollapsibleSections>
    </ExpandContext.Provider>
  );
}

const NO_SECTIONS: ReadonlySet<string> = new Set();

function NodeView(props: NodeViewProps) {
  const { run, at, prefix = "", placement } = props;
  const def = nodeById(run.page, at.id);
  const id = `${prefix}${at.id}`;
  const own = at.error ? <NodeError message={at.error} /> : def ? <NodeBody {...props} def={def} id={id} /> : <Unknown {...props} />;
  // A node another extension's page stands in for (`replaceable:
  // task.board`): the run decided whose and ran it, drawn as an embed.
  const body =
    at.replacedBy && def?.replaceable ? (
      <Replaced
        target={def.replaceable}
        extension={at.replacedBy}
        error={at.error}
        fallback={<NodeBody {...props} def={def} id={id} />}
        streamId={props.streamId ?? null}
      >
        {at.embed ? <PageTree {...props} run={at.embed} root={at.embed.tree} prefix={`${id}/`} onSetParam={undefined} showAs={undefined} /> : null}
      </Replaced>
    ) : (
      own
    );
  // A page a slot mounted, or an embed with no title, is titled by its own
  // page: an embed's heading is not drawn.
  const title = nodeTitle(run, at);
  const ex = useContext(ExpandContext);
  const inside = useContext(ExpandedInsideContext);
  // The expanded node: itself, what holds it (its heading is hidden), or
  // what is beside it (hidden, not unmounted).
  const mode: ExpandMode | null =
    !ex?.expanded || inside ? null : id === ex.expanded ? "self" : subtreeHas(run, at, prefix, ex.expanded) ? "ancestor" : "hidden";
  const frame = useRef<HTMLDivElement | null>(null);
  const was = useRef<ExpandMode | null>(null);
  useEffect(() => {
    // Back from expanded: focus returns to the button that opened it.
    if (was.current === "self" && mode !== "self") frame.current?.querySelector<HTMLElement>('[data-testid="section-expand"]')?.focus();
    was.current = mode;
  }, [mode]);
  const callout = def?.callout ?? false;
  const hideTitle = def ? def.hideTitle || (def.kind === "embed" && !def.title) : false;
  const fills = fillsNode(run, at);
  const toggle = ex && placement === "section" && title && ex.sections.has(id) ? { name: title, expanded: ex.expanded === id, onToggle: () => ex.toggle(id) } : undefined;
  return (
    <ExpandedInsideContext.Provider value={inside || mode === "self"}>
    <NodeFrame id={id} fill={fills} mode={mode} frameRef={frame}>
      {mode === "self" && ex ? <ExpandBar onBack={ex.back} /> : null}
      {placement === "section" && title ? (
        <Section
          id={id}
          title={title}
          help={def?.description ?? undefined}
          hideTitle={hideTitle}
          callout={callout}
          icon={def?.icon}
          collapsible={def?.collapsible ?? false}
          defaultCollapsed={def?.collapsed ?? false}
          // The run resolved the link with the params its page declares.
          opens={at.link ? { to: at.link, name: title } : undefined}
          fill={fills}
          expand={toggle}
          forceOpen={mode === "self" || mode === "ancestor"}
        >
          {body}
        </Section>
      ) : placement === "tile" ? (
        <Tile title={title ?? undefined} hideTitle={hideTitle}>
          {body}
        </Tile>
      ) : (
        body
      )}
    </NodeFrame>
    </ExpandedInsideContext.Provider>
  );
}

type ExpandMode = "self" | "ancestor" | "hidden";

/** The bar over an expanded section: it says what is shown and gives the
 *  page back (the button, Escape, or the section's own button). Escape
 *  closes the topmost layer only: a menu, a dialog, a popover or a field
 *  that took the key goes first. Focus starts on Back. */
function ExpandBar({ onBack }: { onBack(): void }) {
  const back = useRef(onBack);
  back.current = onBack;
  // The tabs stay mounted: a page in a hidden tab answers no key.
  const shown = useRef(true);
  shown.current = useTabVisible();
  const button = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    button.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      if (!shown.current || hasOpenLayer()) return;
      const el = e.target instanceof HTMLElement ? e.target : null;
      if (el && (el.isContentEditable || /^(input|textarea|select)$/i.test(el.tagName))) return;
      e.preventDefault();
      back.current();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  return (
    <div data-testid="section-expand-bar" className="ox-expand-bar">
      <span>Showing one section of this page</span>
      <button ref={button} type="button" data-testid="section-expand-back" className="ox-expand-back" onClick={onBack}>
        <Minimize2 size={14} aria-hidden /> Back to the page
      </button>
    </div>
  );
}

/** Keep the height chain intact through stacks and the selected switch
 * branch: terminals only start once their surface has a visible size. */
function fillsNode(run: PageRun, at: RunNode): boolean {
  const def = nodeById(run.page, at.id);
  if (def?.kind === "viz") return vizFills(run, at.id);
  // A component that declares `size: fill` takes the page's height.
  if (def?.kind === "component") return def.sizing === "fill";
  if (def?.kind === "stack" && at.children.length === 1) {
    // A stack of one is its child's height.
    return fillsNode(run, at.children[0]!);
  }
  return (def?.kind === "stack" || def?.kind === "switch") && at.children.some((child) => fillsNode(run, child));
}

/** A node's root: where `#node=` lands. */
function NodeFrame({ id, fill, mode, frameRef, children }: { id: string; fill: boolean; mode: ExpandMode | null; frameRef: { current: HTMLDivElement | null }; children: ReactNode }) {
  const registry = useContext(NodeRegistryContext);
  const ref = useCallback(
    (el: HTMLDivElement | null) => {
      frameRef.current = el;
      registry?.register(id, el);
    },
    [registry, id, frameRef],
  );
  return (
    <div data-node={id} data-testid={`node-${id}`} data-expand={mode ?? undefined} ref={ref} style={mode === "hidden" ? { display: "none" } : fill ? fillStyle : undefined}>
      {children}
    </div>
  );
}

function NodeBody(props: NodeViewProps & { def: Node; id: string }) {
  const { def, at, id } = props;
  const kids = (placement: Placement) => at.children.map((c) => <NodeView key={c.id} {...props} at={c} placement={placement} />);
  switch (def.kind) {
    case "stack":
      // Every section stays, an empty one with its viz's own `empty` line:
      // a page keeps one shape whatever its data holds.
      return <>{kids("section")}</>;
    case "grid":
      if (props.run.page.category === "Dashboards" && props.run.page.view.id === def.id && !props.run.page.origin.bundled) {
        return <DashboardGrid page={props.run.page.id} tiles={at.children.map((c) => ({
          id: c.id, size: nodeById(props.run.page, c.id)?.size ?? "small", body: <NodeView {...props} at={c} placement="tile" />,
        }))} />;
      }
      return (
        <TileGrid>
          {at.children.map((c) => (
            <TileSlot key={c.id} size={nodeById(props.run.page, c.id)?.size ?? "small"}>
              <NodeView {...props} at={c} placement="tile" />
            </TileSlot>
          ))}
        </TileGrid>
      );
    case "switch": {
      // The server resolved it: its one child in view. The page's own view
      // lists its children in the rail (`PageRail` `switchSections`); a
      // switch inside the body is tabs over the child in view.
      if (props.run.page.view.id === def.id) return <>{kids("bare")}</>;
      const setParam = props.onSetParam;
      return (
        <Tabs
          label={def.title ?? props.run.page.params.find((p) => p.name === def.param)?.label ?? def.param}
          tabs={def.children.map((c) => ({ id: c.id, title: c.title ?? c.id }))}
          current={at.children[0]?.id ?? null}
          onPick={setParam ? (child) => setParam(def.param, child) : undefined}
          testId={`switch-${id}`}
          fill={at.children.some((child) => fillsNode(props.run, child))}
        >
          {kids("bare")}
        </Tabs>
      );
    }
    case "slot":
      // What other extensions mounted here; none is nothing. A mounted page
      // with nothing to show keeps its section, as the host's own do.
      return <>{kids("section")}</>;
    case "markdown":
      return <Markdown value={def.text} />;
    case "component":
      // The page's extension's component, fed the page's loaders.
      return <ComponentNode run={props.run} def={def} streamId={props.streamId ?? null} />;
    case "actionPoint":
      // The commands that joined the point, as the shell draws them (none,
      // a button, a menu); the run bound its context.
      return at.actionPoint ? <ActionPoint point={at.actionPoint.point} context={at.actionPoint.context} /> : null;
    case "embed":
      return at.embed ? (
        <>
          {props.compact ? null : <EmbeddedActions embed={at.embed} node={id} runId={props.runId} streamId={props.streamId ?? null} />}
          <PageTree {...props} run={at.embed} root={at.embed.tree} prefix={`${id}/`} onSetParam={undefined} showAs={undefined} />
        </>
      ) : null;
    case "viz":
      return <VizNode {...props} def={def} />;
  }
}

/** An embedded page's own (whole-page) actions, as buttons above it:
 *  pressed on the host's run naming the embed's node, which the server
 *  runs as that page's action. */
function EmbeddedActions({ embed, node, runId, streamId }: { embed: PageRun; node: string; runId: string | null; streamId: string | null }) {
  const runner = useNodeActions(runId, node);
  const forms = useNodeForms(runId, node);
  const target = useMemo(() => ({ config: { id: embed.page.id }, params: embed.params }), [embed.page.id, embed.params]);
  const actions = useVizActions(target, streamId, runner);
  const first = firstLoader(embed.page)?.name;
  const firstResult = first ? embed.loaders[first]?.result : undefined;
  const offered = embed.page.actions.filter((a) => offeredWholePage(a, firstResult ?? { columns: [], rows: [] }));
  if (offered.length === 0 && !actions.pending && !actions.form) return null;
  return (
    <>
      {actions.pending ? (
        <CommandConfirm
          label={actions.pending.action.label}
          command={actions.pending.action.command ?? ""}
          details={actions.pending.details}
          onConfirm={actions.confirm}
          onCancel={actions.cancel}
          testIdPrefix="viz-action-confirm"
        />
      ) : null}
      {actions.form ? (
        <VizActionRunnerContext.Provider value={runner}>
          <FormSourceContext.Provider value={forms}>
            <ActionForm run={target} streamId={streamId} pressed={actions.form} others={embed.page.actions} onAlso={actions.run} onClose={actions.closeForm} />
          </FormSourceContext.Provider>
        </VizActionRunnerContext.Provider>
      ) : null}
      {offered.length > 0 ? (
        <div data-testid="viz-part-actions" className="ox-toolbar">
          {offered.map((a) => (
            <button key={a.id} type="button" data-testid={`viz-action-${a.id}`} disabled={actions.busy !== null || !actionEnabled(a, firstResult)} title={actionHelp(a)} onClick={() => actions.run(a, drawnRow(a, firstResult))}>
              {actions.busy === a.id ? `${a.label}…` : a.label}
            </button>
          ))}
        </div>
      ) : null}
    </>
  );
}

/** A child the page doesn't declare: what a slot mounted, an embed run. */
function Unknown(props: NodeViewProps) {
  const { at, prefix = "" } = props;
  if (!at.embed) return null;
  return <PageTree {...props} run={at.embed} root={at.embed.tree} prefix={`${prefix}${at.id}/`} onSetParam={undefined} />;
}

function VizNode(props: NodeViewProps & { def: Node; id: string }) {
  const { run, def, id, runId, streamId = null, onOpenPage, onSetParam, compact = false } = props;
  // The viz is the page's whole view: the root of its own tree, drawn at full
  // size (not a rail, an embed's page or an expanded row's).
  const isPage = props.at === run.tree && props.prefix === undefined && !compact && props.placement === "bare";
  const runner = useNodeActions(runId, id);
  const forms = useNodeForms(runId, id);
  const pages = useNodePages(run, def);
  const componentView = useContext(HostedViewContext);
  const vizRun = nodeRunOf(run, def);
  if (!vizRun || def.kind !== "viz") return null;
  const failed = def.from !== null ? run.loaders[def.from]?.error : null;
  if (failed) return <NodeError message={failed} />;
  const lead = leadOf(vizRun);
  const draw = (view: typeof vizRun) => (
    <VizView
      run={view}
      streamId={streamId}
      onOpenPage={onOpenPage}
      onSetParam={onSetParam}
      partButtons={props.partButtons ?? !compact}
      isPage={isPage}
      componentView={componentView}
      actionOptions={actionOptionsOf(view.config.actions, run.loaders)}
      {...(compact ? { compact: true, ...(props.uncapped ? {} : { maxRows: COMPACT_ROWS }), ...(props.onMore ? { onMore: props.onMore } : {}) } : {})}
    />
  );
  const showAs = props.showAs;
  return (
    <VizActionRunnerContext.Provider value={runner}>
    <FormSourceContext.Provider value={forms}>
    <VizPagesContext.Provider value={pages}>
      {lead ? <Lead id={id} text={lead} format={vizRun.config.leadFormat ?? "markdown"} /> : null}
      {showAs && def.config.viz === "table" && def.config.chartable && def.from !== null && !compact ? (
        <TablePresentation
          key={`${run.page.id}:${id}`}
          id={id}
          run={run}
          table={vizRun}
          loader={def.from}
          title={def.title ? `${run.page.title} · ${def.title}` : run.page.title}
          streamId={streamId}
          inlineYaml={showAs.inlineYaml}
          given={showAs.given}
          onSaved={showAs.onSaved}
        >
          {draw}
        </TablePresentation>
      ) : draw(vizRun)}
    </VizPagesContext.Provider>
    </FormSourceContext.Provider>
    </VizActionRunnerContext.Provider>
  );
}

/** A node's lead under its heading: Markdown (a commit message's
 *  paragraphs, lists and `code`) or, with `format: text`, the text as
 *  written with its line breaks. One paragraph reads as the muted
 *  description; more (a message's body) in the body's colour, since a
 *  long muted block is hard to read. */
function Lead({ id, text, format }: { id: string; text: string; format: "markdown" | "text" }) {
  const long = /\n\s*\n|\n\s*([-*+]|\d+\.)\s/.test(text);
  const className = long ? "ox-section-desc ox-section-lead" : "ox-section-desc";
  if (format === "text") {
    return <p className={className} data-testid={`node-${id}-lead`} style={{ whiteSpace: "pre-line" }}>{text}</p>;
  }
  return <Markdown value={text} className={className} testId={`node-${id}-lead`} />;
}

/** A node's `lead`: the first row's text of its column, a paragraph under
 *  the heading; none when the column is missing, null or empty. */
export function leadOf(run: { config: { lead?: string | null }; result: { columns: string[]; rows: unknown[][] } }): string | null {
  const column = run.config.lead;
  if (!column) return null;
  const at = run.result.columns.indexOf(column);
  const cell = at < 0 ? null : run.result.rows[0]?.[at];
  return typeof cell === "string" && cell.trim() !== "" ? cell.trim() : null;
}


/** What viz node `def` of `run` reads of pages: an `expand` column's
 *  page, its lazy branches' runs of its own page. */
function useNodePages(run: PageRun, def: Node): VizPages {
  const store = usePageRunsStore();
  const press = useContext(PageActionContext);
  const forms = useContext(PageFormsContext);
  return useMemo(() => {
    const host = { pageRun: run, node: def, store, press, forms };
    const custom = def.kind === "viz" && def.config.viz === "custom";
    return {
      Expansion: PageExpansion,
      useBranches: (vizRun, open, streamId, maxRows) => usePageBranches(host, vizRun, open, streamId, maxRows),
      // A `custom` viz is fed every loader of its page, its own rows its run.
      componentData: custom ? pageData(run, def.config.custom?.props ?? null, nodeRunOf(run, def)) : null,
    };
  }, [run, def, store, press, forms]);
}

/** What an `expand` column's row opens: the page it names (`<ext>/<page>`
 *  or `<ext>/<page>#<loader>`) as a run of its own, given the row's values
 *  it declares, its named loader's node drawn small (none draws it: the
 *  whole page). */
function PageExpansion({ target, params, streamId, onOpenPage }: ExpansionProps) {
  const { page, loader } = parsePageRef(target);
  const reads = usePageReads();
  const [def, setDef] = useState<{ id: string; page: Page | null; error: string | null } | null>(null);
  useEffect(() => {
    let live = true;
    reads.page(page).then(
      (p) => live && setDef({ id: page, page: p, error: null }),
      (e: unknown) => live && setDef({ id: page, page: null, error: e instanceof Error ? e.message : String(e) }),
    );
    return () => {
      live = false;
    };
  }, [page, reads]);
  const declared = def?.id === page && def.page ? def.page : null;
  const store = usePageRunsStore();
  const state = usePageRunWith(store, declared ? { page, params: declaredParams(declared, params), streamId, threadId: null } : null);
  const error = (def?.id === page ? def.error : null) ?? state.error;
  if (error) return <p className="ox-error">{error}</p>;
  if (!state.run) return <p className="ox-muted ox-small">Loading…</p>;
  const named = namedLoader(state.run, loader);
  const shows = named ? vizReading(state.run.page, named.name) : null;
  const root: RunNode = shows ? ({ id: shows.id, children: [], embed: null, error: null } as RunNode) : state.run.tree;
  return (
    // Its nodes are its own page's: nothing in the host lands on them.
    <NodeRegistryContext.Provider value={null}>
      <PageTree run={state.run} runId={state.runId} root={root} streamId={streamId} onOpenPage={onOpenPage} compact partButtons />
    </NodeRegistryContext.Provider>
  );
}

/** The first viz node of `page` that draws loader `name`. */
function vizReading(page: Page, name: string): Node | null {
  const walk = (n: Node): Node | null => {
    if (n.kind === "viz" && n.from === name) return n;
    if (n.kind === "stack" || n.kind === "grid" || n.kind === "switch") {
      for (const c of n.children) {
        const hit = walk(c);
        if (hit) return hit;
      }
    }
    return null;
  };
  return walk(page.view) ?? (page.rail ? walk(page.rail) : null);
}

function NodeError({ message }: { message: string }) {
  return (
    <div className="ox-error" role="alert">
      {message}
    </div>
  );
}

/** How many rows a compact viz shows. */
const COMPACT_ROWS = 8;

const fillStyle: CSSProperties = { display: "flex", flexDirection: "column", flex: 1, minHeight: 0 };
