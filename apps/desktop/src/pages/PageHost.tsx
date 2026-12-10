/// A page file, open (`.context/pages-and-tabs.md` "Page files"): the
/// window holds a run of it (`usePageRun`, shared by key and kept fresh by
/// the daemon) and draws it in the page chrome — its label as the title,
/// its whole-page actions and Refresh in the nav bar, its filters and
/// `rail:` tree in the rail, its view as a `PageTree`. New params keep the
/// run on screen until the new one answers (no Loading flash).
import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react";

import { CommandConfirm } from "../components/CommandConfirm.js";
import { useSelectionContextMenu } from "../components/Context/SelectionContextMenu.js";
import { BacklinksList } from "../tabs/BacklinksList.js";
import { getPageDetailStore } from "../tabs/openPageDetail.js";
import { useBacklinks, usePageOutbound } from "../tabs/useBacklinks.js";
import { useHistoryState } from "../tabs/useHistoryState.js";
import { ContentsMenu } from "../viz/Contents.js";
import { usePageMemory } from "../prefs/remembered.js";
import { VizStreamContext } from "../viz/VizStream.js";
import type { Stream } from "../api.js";
import { identityOf } from "../uri/uri.js";
import { PageAbout, RailSeeAlso, useOutOfDate, type PickedRow } from "./railGroups.js";
import { TabModal } from "../components/TabModal.js";
import type { PageAction } from "../kit/actions.js";
import { LoadingScreen } from "../kit/Loading.js";
import { LOADING_AFTER_MS, useDelayed } from "../kit/useDelayed.js";
import { ActionForm, useVizActions } from "../viz/VizView.js";
import { FormSourceContext } from "../viz/formSource.js";
import { actionAnchor, actionHelp, drawnRow, offeredWholePage } from "../viz/vizActions.js";
import { VizActionRunnerContext } from "../viz/vizActionRunner.js";
import { useTabVisible } from "../tabs/TabVisible.js";
import { usePageRunsStore, usePageRunWith, type PageKey, type PageRuns } from "../pageRuns.js";
import { Page } from "../tabs/Page.js";
import { useOptionalPageNavigation, usePageTitle } from "../tabs/PageNavigationContext.js";
import type { TabRef } from "../tabs/tabState.js";
import type { PageParam, PageRun, SqlCell } from "../tauri-bridge/generated/bindings.js";
import { PageRail, PageRailTree, railApplied, railTreeLast, switchSections } from "./PageRail.js";
import { aloneFills, contentsHas, railHas, viewFills } from "./railHas.js";
import { expandableSections } from "./pageExpand.js";
import { ComponentPage, type ComponentPageHost } from "./PageComponent.js";
import type { BridgeHost } from "../viz/ComponentFrame.js";
import type { FrameAction } from "../viz/componentBridge.js";
import { NodeRegistryContext, PageTree, createNodeRegistry, useNodeFocus } from "./PageTree.js";
import { labelRow, openWithOf, tabLabel } from "./renderers.js";
import { useNodeActions, useNodeForms } from "./useNodeActions.js";
import { SaveTempViewForm } from "./SaveViewForm.js";
import { TEMP_EXTENSION } from "./viewActions.js";
import { DashboardTitle } from "./DashboardTitle.js";
import { useDashboardWritable } from "./dashboardAuthoring.js";
import { PageViewContext } from "./PageViewContext.js";
import { usePageReads } from "./pageReads.js";
import { ridesView } from "./pageFiles.js";
import { firstLoader } from "./firstLoader.js";
import { recordOpError } from "../opErrors.js";
import { HostedViewContext, useHostedView } from "../viz/hostedView.js";
import { copyText } from "../clipboard.js";

export interface PageHostProps {
  pageKey: PageKey;
  /** The window's runs (default); a test's fake. */
  runs?: PageRuns;
  /** The node a link lands on (`#node=<id>`). */
  focus?: string | null;
  /** The titled section filling the tab (`#expand=<id>`) and how a section
   *  asks for it or gives the page back; without `onExpand` no section has
   *  the button. */
  expanded?: string | null;
  onExpand?(id: string | null): void;
  onOpenPage?(ref: TabRef, opts?: { newTab?: boolean }): void;
  /** In a tab, a change of params (a filter, a pick, a switch) goes here:
   *  the tab's entry is what the page shows, and the run follows it
   *  (`PageFileView`). Outside a tab the open run takes the new params. */
  onChange?(patch: Record<string, SqlCell>): void;
  /** The resource URI it renders (a renderer's): what links to it and
   *  what it links to are listed. */
  renders?: string | null;
  /** The stream it runs for, whole: what a viz that needs more than its
   *  id reads (the editor: the worktree its files are under). */
  stream?: Stream | null;
}

const NO_ROWS = { columns: [], rows: [] };

export function PageHost({ pageKey, runs, focus = null, expanded = null, onExpand, onOpenPage, onChange, renders = null, stream = null }: PageHostProps) {
  const store = usePageRunsStore();
  const state = usePageRunWith(runs ?? store, pageKey, useTabVisible());
  const { error, setParams, rerun } = state;
  // A tab re-keys its run when its view changes: the last run of the same
  // page stays on screen, marked, until the new one answers.
  const held = useRef<{ runId: string | null; run: PageRun } | null>(null);
  if (state.run) held.current = { runId: state.runId, run: state.run };
  const keep = !state.run && !error && held.current !== null && held.current.run.page.id === (pageKey.page ?? held.current.run.page.id);
  const run = state.run ?? (keep ? held.current!.run : null);
  const runId = state.run ? state.runId : keep ? held.current!.runId : null;
  const stale = state.stale || (keep && run !== null);
  const streamId = pageKey.streamId;
  const nav = useOptionalPageNavigation();
  const page = run?.page ?? null;
  // A shown view is a page file on `oxplow:temp`: what Save reads.
  const viewFile = page?.origin.extension === TEMP_EXTENSION ? `${page.slug}.yaml` : null;
  const [saveAs, setSaveAs] = useState<"knowledge" | "page" | null>(null);
  // About this page opens over the page's top right, under its ☰.
  const [about, setAbout] = useState(false);
  const open = (uri: string) => {
    if (nav) nav.navigate({ id: uri });
    else onOpenPage?.({ id: uri });
  };
  // A page whose view is one component *is* that component: it says the
  // title and the actions, which core draws. One another extension stands
  // in for (`replaceable:`) is drawn as any replaced node, by `PageTree`, as
  // is one that didn't run for want of a capability.
  const whole = page?.view.kind === "component" && !run?.tree.replacedBy && !run?.inactive;
  const [frameTitle, setFrameTitle] = useState<string | null>(null);
  const [frameActions, setFrameActions] = useState<FrameAction[]>([]);
  const frameHost = useRef<BridgeHost | null>(null);
  const componentHost: ComponentPageHost = useMemo(() => ({ onTitle: setFrameTitle, onActions: setFrameActions, hostRef: frameHost }), []);
  const title = page ? ((whole ? frameTitle : null) ?? tabLabel(page, run!.params, labelRow(run!))) : "";
  usePageTitle(title || null);

  const registry = useMemo(createNodeRegistry, []);
  useNodeFocus(registry, focus);

  // The page's own actions bind its params, pressed on the run with no
  // node; a command that asks is confirmed as a page action's is.
  const target = useMemo(() => ({ config: { id: page?.id ?? "" }, params: run?.params ?? NO_PARAMS }), [page?.id, run?.params]);
  const pageRunner = useNodeActions(runId, null);
  const pageForms = useNodeForms(runId, null);
  const actions = useVizActions(target, streamId, pageRunner);
  // One that reads the page's row (`when`, `{{row.*}}`) reads the first
  // loader's one row, as the daemon does when it runs.
  const rowLoader = page ? firstLoader(page)?.name : undefined;
  const pageRows = (rowLoader ? run?.loaders[rowLoader]?.result : undefined) ?? NO_ROWS;
  const offered = (page?.actions ?? []).filter((a) => offeredWholePage(a, pageRows));
  const reads = usePageReads();
  const [copied, setCopied] = useState(false);
  const copy = () => {
    if (!runId) return;
    reads
      .text(runId)
      .then((text) => copyText(text))
      .then((ok) => {
        if (!ok) throw new Error("The browser refused to copy");
        setCopied(true);
        window.setTimeout(() => setCopied(false), 1500);
      })
      .catch((e: unknown) => recordOpError({ label: "Copy", message: e instanceof Error ? e.message : String(e) }));
  };
  const pageActions: PageAction[] = [
    // What it shows, as text, as an agent would read it.
    ...(page ? [{ id: "page-copy", label: copied ? "Copied" : "Copy", title: "Copy what the page shows, as text", standard: true, icon: "copy", run: copy }] : []),
    ...(page ? [{ id: "page-about", label: "About this page", standard: true, run: () => setAbout(true) }] : []),
    ...(viewFile ? [
      { id: "view-save-knowledge", label: "Save as knowledge page…", standard: true, run: () => setSaveAs("knowledge") },
      { id: "view-save-page", label: "Save as Page…", standard: true, run: () => setSaveAs("page") },
    ] : []),
    // A page re-runs on its own when oxplow's data changes; Refresh is for
    // one that reads outside oxplow.
    ...(page?.refresh ? [{ id: "page-refresh", label: "Refresh", standard: true, icon: "refresh-cw", run: () => void rerun() }] : []),
    ...offered.map((a) => ({
      id: `page-action-${a.id}`,
      label: a.label,
      title: actionHelp(a),
      busy: actions.busy === a.id,
      disabled: actions.busy !== null && actions.busy !== a.id,
      prominent: a.prominent,
      submenu: a.submenu ?? undefined,
      icon: a.icon ?? undefined,
      // Its failure shows beside its button (`useVizActions` runs it with this key).
      anchor: actionAnchor(page!.id, a.id),
      run: () => actions.run(a, drawnRow(a, pageRows)),
    })),
    ...(whole
      ? frameActions.map((a) => ({
          id: a.id,
          label: a.label,
          primary: a.primary,
          prominent: a.prominent,
          submenu: a.submenu,
          icon: a.icon,
          disabled: a.disabled,
          run: () => frameHost.current?.action(a.id),
        }))
      : []),
  ];

  // What an agent asking "what am I looking at" (`get_open_page`) reads:
  // the open run and the node landed on, under the id the tab shows.
  const pageId = nav?.ref?.id ?? null;
  useEffect(() => {
    if (!pageId) return;
    const store = getPageDetailStore();
    store.publish(pageId, { runId, focus: focus ? { node: focus } : null });
    return () => store.publish(pageId, null);
  }, [pageId, runId, focus]);

  // The rows picked for its selection params, kept in the entry's history
  // state so Back and a restart still show the row's facts.
  const [picked, setPicked] = useHistoryState<Record<string, PickedRow>>("picked", NO_PICKED);
  const apply = (name: string, value: SqlCell, row?: PickedRow) => {
    if (onChange) onChange({ [name]: value });
    else void setParams({ [name]: value });
    if (page?.params.some((p) => p.name === name && p.role === "selection")) {
      const { [name]: _, ...rest } = picked;
      setPicked(row ? { ...rest, [name]: row } : rest);
    }
  };

  // A `custom` viz shares the page's view: its filters and picks, which
  // it sets as the rail does (a replacement inside gives its own).
  const viewKeys = useMemo(() => pageViewKeys(page?.params ?? []), [page?.params]);
  const hostedView = useHostedView({
    keys: viewKeys,
    scope: "page",
    write: (changes) => {
      const patch = Object.fromEntries(Object.entries(changes).map(([k, v]) => [k, v ?? null]));
      if (onChange) onChange(patch);
      else void setParams(patch);
    },
  });

  // The page's URI (its tab's identity, without the view part): what text
  // selected on it is added to the context basket on.
  const pageUri = nav?.ref ? (identityOf(nav.ref.id) ?? nav.ref.id) : null;
  const pageView = useMemo(
    () => ({ streamId: pageKey.streamId, threadId: pageKey.threadId, uri: pageUri }),
    [pageKey.streamId, pageKey.threadId, pageUri],
  );
  // A page showing a resource lists what links to it and what it links to.
  const linksIn = useBacklinks({ id: renders ?? "" });
  const linksOut = usePageOutbound({ id: renders ?? "" });
  // The body, for the nav bar's Contents.
  const [body, setBody] = useState<HTMLDivElement | null>(null);
  const selectionMenu = useSelectionContextMenu(pageUri);
  const outOfDate = useOutOfDate(page?.origin.extension ?? null, page?.origin.deployment ?? null);
  const reading = useDelayed(!run && !error, LOADING_AFTER_MS);
  const dashboard = page?.category === "Dashboards" && page.view.kind === "grid" && !page.origin.bundled ? page.id : null;
  const editableDashboard = useDashboardWritable(dashboard);
  const fills = run ? whole || viewFills(run) : false;
  // The body takes the page's height whenever its viz does: also a lone
  // table, list, tree or custom component, which keeps the page's width
  // and rail (`fills` decides those).
  const bodyFills = fills || (run ? aloneFills(run) : false);
  // The nav bar carries the title, always: a switch page's is the section in
  // view, a writable dashboard's renames it in place.
  const shownTitle = run ? sectionTitle(run) ?? title : title;
  const navTitle = editableDashboard && page ? <DashboardTitle page={page.id} title={shownTitle} /> : shownTitle;
  // A rail with nothing in it is not drawn (`railHas`), and its body then
  // takes the full width.
  const openWith = useMemo(() => openWithOf(nav?.renderers, nav?.viewParams, nav?.patchViewParams), [nav?.renderers, nav?.viewParams, nav?.patchViewParams]);
  const hasRail = run ? railHas(run, { fills, saveOpen: !!(saveAs && viewFile), views: !!openWith }) : false;
  // The width the daemon derived from the views, or the page's `width:`
  // (`Page::layout`, and a wide view inside an embed): one rule, in Rust,
  // the window only draws it. `width: reading` wins even on a page that fills.
  const full = run?.page.layout === "full";
  // A full-width page's rail is a drawer, shut until the person opens it;
  // the page remembers whether it was open (page memory, every tab of it).
  const [railOpen, setRailOpen] = usePageMemory("rail-open", false);
  // The Save as form is drawn in the rail: opening it opens the drawer.
  useEffect(() => {
    if (saveAs && viewFile) setRailOpen(true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [saveAs, viewFile]);
  // A section of the page fills the tab: only one the run offers (a link
  // naming another node, or a page that changed, shows the whole page).
  const sectionFills = !!(run && onExpand && expanded && expandableSections(run).has(expanded));

  return (
    <Page
      testId="page-host"
      title={navTitle}
      width={full ? "full" : "reading"}
      contents={run && contentsHas(run, fills) ? <ContentsMenu root={body} /> : undefined}
      drawer={full && run ? { open: railOpen, onOpenChange: setRailOpen, applied: railApplied(run) } : undefined}
      fill={bodyFills}
      expanded={sectionFills}
      actions={pageActions}
      seeAlso={run && run.seeAlso.length > 0 ? { links: run.seeAlso, open: (uri) => onOpenPage?.({ id: uri }) } : undefined}
      pin={pageKey.page && page && onOpenPage ? { tile: { kind: "page", page: page.id, params: run!.params, title: page.title }, onOpenPage } : undefined}
      rightRail={
        run && hasRail ? (
          <>
            {/* The page's own rail and its Filters first: what it is and its controls, then where to go. */}
            <PageRail run={run} runId={runId} onApply={apply} picked={picked} streamId={streamId} onOpenPage={onOpenPage} />
            {fills ? null : <RailSeeAlso run={run} onOpenPage={onOpenPage} openWith={openWith} />}
            {railTreeLast(run) ? <PageRailTree run={run} runId={runId} onApply={apply} streamId={streamId} onOpenPage={onOpenPage} /> : null}
            {saveAs && viewFile ? <SaveTempViewForm key={saveAs} kind={saveAs} file={viewFile} streamId={streamId} initialTitle={title} onClose={() => setSaveAs(null)} onSaved={open} /> : null}
          </>
        ) : undefined
      }
      backlinks={linksIn.length > 0 ? { count: linksIn.length, body: <BacklinksList entries={linksIn} /> } : undefined}
      outbound={linksOut.length > 0 ? { count: linksOut.length, body: <BacklinksList entries={linksOut} /> } : undefined}
    >
      <NodeRegistryContext.Provider value={registry}>
      <PageViewContext.Provider value={pageView}>
      <VizStreamContext.Provider value={stream}>
        {about && page ? (
          <TabModal title="About this page" onClose={() => setAbout(false)} testId="page-about-modal">
            <PageAbout id={page.id} uri={nav?.ref?.id ?? null} description={page.description} origin={page.origin} params={run?.params ?? {}} outOfDate={outOfDate} onOpenPage={onOpenPage ? (ref) => { setAbout(false); onOpenPage(ref); } : undefined} testPrefix="page" />
          </TabModal>
        ) : null}
        <div
          ref={setBody}
          onContextMenuCapture={selectionMenu.onContextMenuCapture}
          data-testid="page-file"
          data-stale={stale ? "true" : undefined}
          aria-busy={stale || undefined}
          style={bodyFills ? fillStyle : undefined}
        >
          {actions.pending ? (
            <CommandConfirm
              label={actions.pending.action.label}
              command={actions.pending.action.command ?? ""}
              details={actions.pending.details}
              onConfirm={actions.confirm}
              onCancel={actions.cancel}
              testIdPrefix="page-action-confirm"
            />
          ) : null}
          {actions.form ? (
            <VizActionRunnerContext.Provider value={pageRunner}>
              <FormSourceContext.Provider value={pageForms}>
                <ActionForm run={target} streamId={streamId} pressed={actions.form} subject={title || null} others={page?.actions ?? []} onAlso={actions.run} onClose={actions.closeForm} />
              </FormSourceContext.Provider>
            </VizActionRunnerContext.Provider>
          ) : null}
          {error ? (
            <div className="ox-error" role="alert">
              {run ? "This page couldn't run again: " : "This page couldn't run: "}
              {error}
            </div>
          ) : null}
          {run && whole ? (
            <ComponentPage run={run} stream={stream} streamId={streamId} threadId={pageKey.threadId} onOpenPage={onOpenPage} host={componentHost} />
          ) : run ? (
            <HostedViewContext.Provider value={hostedView}>
              <PageTree run={run} runId={runId} streamId={streamId} onOpenPage={onOpenPage} onSetParam={apply} expanded={expanded} onExpand={onExpand} showAs={{ onSaved: nav || onOpenPage ? open : undefined, given: pageKey.params }} />
            </HostedViewContext.Provider>
          ) : reading ? (
            <LoadingScreen />
          ) : null}
        </div>
        {selectionMenu.menu}
      </VizStreamContext.Provider>
      </PageViewContext.Provider>
      </NodeRegistryContext.Provider>
    </Page>
  );
}

/** The params a page's view holds (its filters and picks): what a
 *  `custom` viz on it shares and sets. */
export function pageViewKeys(params: readonly Pick<PageParam, "name" | "role">[]): string[] {
  return params.filter((p) => ridesView(p.role)).map((p) => p.name);
}

/** The title of the section a switch page shows, which titles its body
 *  (as a view document's did); null for any other page. */
function sectionTitle(run: PageRun): string | null {
  const sw = switchSections(run);
  return sw?.sections.find((s) => s.id === sw.current)?.title ?? null;
}

const NO_PARAMS: Record<string, SqlCell> = {};
const NO_PICKED: Record<string, PickedRow> = {};
const fillStyle: CSSProperties = { display: "flex", flexDirection: "column", flex: 1, minHeight: 0 };
