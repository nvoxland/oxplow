# Pages and tabs


What this doc covers: the per-thread tab store, the shared `Page` chrome,
the page-ref id format, and the rail HUD that drives navigation. This is
the substrate the (completed) IA redesign was built on; the rail HUD +
pages are THE shell.

## Mental model

- **Streams** = parallel worktrees; **threads** = independent lines of
  thought within a stream. Both are rows in the far-left **Navigator**
  (`components/Navigator.tsx`), not tab rows: a stream glyph with its
  thread glyphs under it. Clicking a glyph switches stream / selects
  thread; the expanded panel's right-click menus add a thread (stream
  menu → Add thread), mark one (thread menu → Mark with…), rename,
  open settings, close or remove; `+ Add stream` at the panel's foot
  opens the `new-stream` page. The launcher's New Thread… / New Stream…
  reach the same flows. See the Navigator row in "Modules".
- **Each thread owns its own set of open tabs and an active tab, on each
  device.** The daemon keeps them per device (`tab_session`, "Persistence").
  Switching threads restores its tab set; switching streams swaps to the
  thread this device shows in the new stream. Each device shows its own
  stream and thread ([remote-daemon.md](./remote-daemon.md) "What each
  device has of its own").
- **A thread's agents are its agent sessions, one tab each.** Every open
  `agent_session` row has a pinned tab (`agent_session:ses3`) leading the
  thread's tabs, in the order the sessions opened its terminal. The tabs follow the rows — `useThreadSessions` reads
  `v_agent_session` (and is `null`, never another thread's rows, from a thread switch
  until its own read lands — otherwise the switch would close the thread's session
  tab and the active tab would fall to the MRU), and `reconcileSessionTabs` (`tabs/sessionTabs.ts`)
  keeps each open session's tab first and drops a closed one's — a
  session opened later still goes ahead of every other tab. **A new
  thread** (one this device has no stored tabs for yet) with no session opens the **session picker** (the
  `new-session` page). The picker is an ordinary tab after that: its ×
  closes it for good, and
  closing a thread's last session leaves its other tabs (or home), not
  the picker. It also lists the thread's **earlier sessions** (closed
  ones and every agent's saved conversations for the worktree), one
  column each for agent, session, status, last active, turns and size,
  each on one line (last active is relative, the exact time on hover; a
  value it doesn't have is a dash). A key under the filter names the
  status icons in use, and the rows that can't be taken (open in another
  thread) come last. The page is headed **New session**, as its tab is.
  Taking one open in the thread shows its tab and keeps the picker;
  reopening or resuming one, like **New Session**, closes the picker and
  activates that session's tab once its row is listed, unless the person
  showed another page or thread meanwhile. A closed session's ref (a search hit)
  opens its transcript page, not a missing tab. The picker says nothing
  of the thread's open sessions (its tabs show them) and has no way to
  decline one (its × closes it). The launcher's New Agent Session… opens
  the picker, and each agent's command starts a session directly. A
  process survives switches; closing a session's tab closes
  the session.
- A **page** is anything addressable inside a tab body — file, task,
  knowledge page, finding, dashboard, settings, agent session. Pages share a
  common chrome (header + collapsible Backlinks panel).

## Modules

| File | Purpose |
|---|---|
| `apps/desktop/src/tabs/tabState.ts` | `createTabStore()` — per-thread tab list + active id, with `openTab`, `ensureTab`, `activate`, `closeTab`, `subscribe`. In memory; no cross-restart persistence in v1. |
| `apps/desktop/src/tabs/useTabStore.ts` | `getTabStore()` singleton + `useThreadTabs(threadId)` hook backed by `useSyncExternalStore`. |
| `apps/desktop/src/tabs/pageRefs.ts` | Tab ids. A `TabRef` is `{ id, pinned? }`: the id is the URI the tab shows (a web page's is its URL), and there is no `kind` and no `payload`. A tab's content is read from its URI (`typeOf`, `paramOf`, `parseUri`, `fileOf(ref)`, `diffViewOf(ref)`, `resourceParamsOf(ref)`). Constructors for things are the URI builders in `uri/` (`fileRef`, `wikiPageRef`, …); route constructors are `pageTabRef(id, params?, state?)`, `extPageRef`, typed wrappers such as `newSessionRef`, `diffRef(spec)`, `endpointDiffRef`, `settingsRef`; `pagePayload(ref)` reads a route, `isPage`, `recordedPageKind`. `refFromTabId(id)` accepts every oxplow URI and every allowlisted http(s) URL, else null. `diskFilePath(id)` is the one way to ask "which working-tree file is this tab". |
| `apps/desktop/src/tabs/Page.tsx` | Shared page chrome: title + status chips + actions slot, optional **browser-style nav bar** (back/forward + bookmark + backlinks dropdown — auto-mounted from `PageNavigationContext` when present), body, collapsible legacy Backlinks region. Title can be passed as a `title` prop or registered programmatically by the page via `usePageTitle`; the chrome falls back to the context title when `title` is omitted. Every page shows the nav bar when it has a navigation context (a page outside one — a test — gets the plain header instead); a page doesn't opt out. `titleIcon` draws before the title (an agent's logo). **The nav bar names what kind of thing the tab shows**: a muted chip before the title with the label its URI's resource declares (`resources:` → `v_resource.label`: "Measure", "Task"), worked out from the tab's URI (`kindOfTab`), so every resource's page gets it with no page saying so; a page route (`oxplow/page`) names none — the page is the thing. **The title is always the nav bar's** (with `titleIcon`, truncated with an ellipsis and the full text as its hover; `page-nav-title`); the bar wraps, so on a phone the buttons that do not fit go to a second line and the title keeps at least ~120px: a page's body never draws its own title heading, scrolling or filling alike. A switch page's title is the section in view; a writable dashboard's is `DashboardTitle`, the rename in place. The tab-strip label via `usePageTitle` is the same string. **The body** takes `width?: "full" \| "reading"` and an independent `rightRail` (a 320px sticky control panel beside a body of either width); below ~960px the rail moves inline to the top of the body (`RailBody`) — "Body layouts" below. **Actions** are `PageAction[]` drawn in the nav bar, and `pin` adds Pin to Dashboard — "The nav bar is core's". Reads only semantic CSS variables (skin via theme). |
| `apps/desktop/src/tabs/PageNavBar.tsx` | Dumb nav-bar component: back/forward, the list stepper, the title, the bookmark star, the primary and prominent actions as buttons, and the ☰ (`PageMenu`). Mounted by `Page` when context or explicit `navBar` prop is present. |
| `apps/desktop/src/tabs/PageMenu.tsx`, `tabs/pageMenuItems.ts` | The nav bar's ☰: one `ContextMenu` with everything else the page can be acted on with; `pageMenuItems` (pure, unit-tested) says what and in which order, `PageMenu` draws it and the panels it opens under the button (Backlinks, Outbound, Pin to Dashboard). "The nav bar is core's". |
| `apps/desktop/src/tabs/PageNavigationContext.ts` | React context exposing `{ navigate(ref, { newTab? }), goBack, goForward, canGoBack, canGoForward, setTitle, title }` to descendants of an active page tab. Wrapped around every non-agent center tab in `App.tsx`. `BacklinksList` reads it so default-click navigates in-tab. The `usePageTitle(title)` helper registers the page's current title with the host so the same string drives the chrome header AND the tab strip label — no per-page duplicate header markup. **`useTabEditing({ dirty, save })`** tells the tab its page holds unsaved edits and how to save them (`setEditing`, on the current page only): `window/useWindowTabs.ts` keeps one setter per tab (`editingSetterFor`) and draws `WindowTab.dirty` as a ● before the label, publishes `pageDirty` (the File → Save `when`), runs the shown tab's `save` from `oxplow.editor.save` when the page isn't a file, and keeps a dirty tab from the cap's `evictions`. The editor (`FilePage`) and the `markdown` viz's editor call it. |
| `apps/desktop/src/viz/EditorViz.tsx` | The `editor` viz that draws the working tree's file (foundation's `editor` page): its buffer from `editor/openFiles.ts`, `EditorPane` over it, `useTabEditing` for its ● / Save / Find. A renderer's page (`PageHost` with `renders`) shows the resource's backlinks and outbound links in the nav bar (`useBacklinks`), so knowledge pages, tasks and commits that reference the file are listed there. `.context/editor-and-monaco.md` "The editor viz". |
| `apps/desktop/src/tabs/RouteLink.tsx` | Browser-style link button + the `useRouteDispatch(ref, { onNavigate?, pinnedSlot? })` hook that powers it; `ref` / `to` is a `TabRef` or a ref string (opened through `openRef`). Click semantics: left-click → in-tab navigate via `PageNavigationContext` (or `onNavigate` fallback when no context, e.g. rail / palette), Cmd/Ctrl-click + middle-click → new tab; right-click (or Menu / Shift+F10) opens the link's menu (`tabs/linkMenu.ts`: Open, Open in new tab, Add to Context, Open In ▸, Copy link, the commands about the target); inside a page's row, a link to what the row is about (`rowMenu`) opens the link's Open items and the row's whole menu (`rowLinkMenu`). The hook returns `{ dispatch, handlers }` so non-button rows (file tree entries, note rows, …) can adopt the same semantics without becoming a `<button>`. |
| `apps/desktop/src/components/RailHud/RailHud.tsx` | Persistent left rail HUD: a pinned search trigger at the top, then a set of **uniform collapsible panels** (every one an extension's — for example, Go To from Foundation and Work from Bundled). Each renders through the shared `RailSection` wrapper — drag handle (⠿) + expand/collapse chevron + title + optional count badge + optional header action. (What needs the person — proposals, failed operations, undelivered events, firing badges — isn't a rail section: it's the dock's Alerts panel, the Alerts page and toasts; see `.context/usability.md`.) Sections **drag-to-reorder** and between the groups (this thread's, this stream's, the project's; MIME `application/x-oxplow-rail-section`, the layout — group, order, collapsed, hidden — persisted in `panel_layout`; see "Left-nav panels" below). An extension panel with a `collapsed` page (Work) keeps that summary when collapsed; the rest hide their body. Every section **always renders** (stable list) with an empty-state line ("Working tree clean", "Nothing waiting", …) when it has no content. Passive — never auto-opens tabs. **A window narrower than 800 px hides the rail** (`useNarrowWindow` in `windowWidth.ts`) so the page keeps the room; it returns when the window grows. While narrow, `NarrowRail` (`RailHud/NarrowRail.tsx`) puts a small "Show the rail" button at the page's left edge; it shows the rail as an overlay above the page (the page keeps its width). Escape, a click outside, or opening a page from the rail hides it; widening the window resets it. There is no manual rail collapse otherwise. Go To is the `oxplow-foundation` panel `go-to` (bookmarks, then the five most recent or most visited pages — one line each, a most-visited page's count after its title; every row has an icon: a declared page that names none draws the generic page's, `DEFAULT_PAGE_ICON` (a window); a kind nothing knows draws `MISSING_PAGE_ICON` (a dashed square)). |
| `apps/desktop/src/components/Navigator.tsx` | Far-left combined **stream + thread navigator** (each stream's open threads — `get_thread_state` leaves closed ones out; they're on the Closed Threads page): a 40px always-visible strip of letter glyphs (`navigator-strip-stream-<id>` / `navigator-strip-thread-<id>`) — a stream is a tab in the guide line's grey (`--text-muted`) with dark text (`--text-on-stream-tile`), coming out of the window's left edge and rounded on the right only, with its threads as tabs under it, all flush with the left edge and butted up against each other, each filling its shorter row and stopping short of the right (in the centre tab strip's header tint, `--panel-header-bg` over `--surface-card`, like a regular tab; the selected thread's accent bar is 3px, as thick as a selected centre tab's underline and in the same `--accent`, in the dark gap against its tab's right; a marked thread shows its mark as a corner fold on its top-left in `var(--thread-mark-<colour>)` (`navigator-thread-mark`, title "Marked <colour>"), not an outline; stacked tabs are set apart by a 1px divider along each one's bottom but the last's, in the guide line's grey (`--text-muted`), so none falls under the stream's tab, and the strip's column is `--surface-app`); a grey guide line runs down the column's right, flush with the stream tab's right edge, from under the stream's tab, with a tick from each thread's tab into it, ending at the last, each thread's agent status dot a node where the tick meets the tab; a stack's corners are rounded only where no tab sits next to it (the stream's top, the last tab's bottom), the rest flat; the strip draws no line against the HUD rail; in the expanded panel, on the strip's same dark (`--surface-app`), a thread's row keeps the strip's tab for its abbreviation, squared off, then the same 5px gap (`navigator-tab-gap`, `TAB_GAP`, which the line between stacked tabs runs through), then a second tab of the same shape for the title (`navigator-tab-title`; `IconColumn wide`, `IconCell label`), so a selected thread has a bar after each and the row's end looks like the strip's; a stream's row stays one tab, curved only at the row's end, with a thin dark line in the middle of the thread rows' gap; the panel's rows draw the same icon column (`IconColumn`) so the two line up; clicking a glyph navigates directly — a thread glyph selects that thread, a stream glyph switches streams via `onSwitchStream`. **Hovering a glyph shows its full title as a native tooltip and nothing else.** The `navigator-overlay` panel (~280px, covering the strip *and* the rail HUD to its right) expands only on an explicit click: the bottom-pinned `navigator-expand` chevron, dead space in the strip (`navigator-strip-empty`, `e.target === e.currentTarget`), a stream glyph (which also switches to that stream, then shows its threads), or the already-selected thread's glyph (selecting it again would do nothing). The chevron is pinned *outside* the scroll container and is the load-bearing affordance — once the list scrolls there is no dead space left, and `+ Add stream` lives only in the panel. The open/close state machine — click-to-open, geometric pointer-leave, Escape, outside-press, background-click, and the passive-vs-explicit guard — lives in the shared `apps/desktop/src/components/useSlideoutStrip.ts` hook (chevron in `SlideoutChevron.tsx`), which the Terminal page's `TerminalTabStrip` also runs on; a new slide-out strip adopts the hook rather than re-deriving it. It dismisses on a click in its own **dead background** (anything resolving to `button/input/select/textarea/a/label/[role=button]` is left alone so controls behave normally), on the pointer leaving its bounds (180ms grace), on Escape, and on any pointerdown outside it. The last two are *explicit* dismissals and beat the mid-rename / mid-new-thread form guard; the first two don't. **Pointer departure is measured geometrically** (document `pointermove` vs. the panel's rect), never `mouseleave` — the panel covers the rail and sits in the same DOM subtree as the strip, so the pointer never "leaves" the wrapper while parked over the covered region, which is what used to strand it open on top of the rail and swallow clicks meant for it. Each overlay row (`navigator-stream-row-<id>` / `navigator-thread-row-<id>`) — and each strip glyph, with the same menu — opens its action menu on **right-click** (Menu key / Shift+F10 for keyboard), headed by the stream's or thread's name (`context-menu-header`); Rename and Add thread open the panel for their inline field. **Thread menu:** **"Mark with…"** (`menu-item-thread.mark`) opens a submenu headed by the line "A colour on the thread's tab, for grouping threads your way. It changes nothing else." (`context-submenu-header`, the generic `MenuItem.submenuHeader`) and lists `amber`, `red`, `green`, `blue`, `violet` (each with a colour chip, `MenuItem.swatch`) and None as `menu-item-thread.mark.<colour|none>`, the current one checked; picking one runs `oxplow.thread.mark` (via `onMarkThread` → `markThread` of `window/useWindowStreams.ts`). Then Rename / Settings / Close. A mark only groups threads the person's way; every open thread of a stream shares its worktree. |
| `apps/desktop/src/tabs/bookmarks.ts` | The person's bookmarks, project data (data-model.md "bookmark"): `useBookmarks(threadId, streamId)` reads `v_bookmark` — a page once, at the narrowest visibility scope the thread sees (thread / stream / project) — and `setBookmark` / `removeBookmark` run `oxplow.bookmark.set` / `oxplow.bookmark.remove`. Pages bookmark via the `PageNavigationContext.bookmark` binding (one `scope`; the star's menu moves it or, on its current scope, takes it off); the Go To page's bookmark row actions re-scope and remove. **The native menu bar's Go menu** (macOS; after File and Edit) is what the Go To pane shows: its groups (Bookmarks, then History or Most visited, as the pane's toggle is), each under a disabled heading, a separator between, or one disabled "Nothing yet — star a page or open one". `GoMenuFeed` (`components/Panels/GoMenuFeed.tsx`, inside `PanelRunsProvider`) reads the `go-to` panel's body run (`menuBar.ts` `goRowsOf`: the loader whose rows have `grp`, `title`, `uri`) and hands the rows to `App`, which passes them to `buildNativeMenuSnapshots` (`goMenuItems`), so the menu changes as the pane does; an item's id is `go.open:<uri>`, and the `menu:command` handler opens it through `handleOpenPage`. The in-window `Menubar` (non-Mac) has no Go menu. |
| ~~`apps/desktop/src/tabs/appPageBacklinks.ts`~~ | **Deleted.** Per-kind in-memory backlinks providers used to live here. Cross-page backlinks now come from the persisted `page_ref` graph (`crates/oxplow-db/src/page_ref_store.rs`) via the `list_backlinks` IPC; every page kind goes through the same code path. App pages that need their own provider would register a new `source_resource` writer in the backend instead. |
| `apps/desktop/src/components/RailHud/sections.ts` | The launcher's categories (`PAGE_CATEGORY_ORDER`, `PageDirectoryEntry`) ; every launcher page is a declared page (`components/extensionLauncher.ts`). |
| `apps/desktop/src/components/History/CommitGraphTable.tsx` | Pure presentation of the git-log graph (branch/merge dots + lines + sha + ref badges + subject + author + relative date). `indexRefsBySha(log)` exported alongside groups branch heads + tags by sha so callers feed identical maps. |
| (change analysis) | No page of its own: `crates/oxplow-app/src/change_analysis.rs` stores each change behind `v_change*`, and the oxplow-bundled `change-review` page shows it, mounted at the `oxplow/diff-view.sections`, `commit.sections` and `uncommitted-changes.sections` slots. The old per-page scope drilldown is gone; scoped tab ids reopen the unscoped page. |
| ~~`apps/desktop/src/tabs/backlinksIndex.ts`~~ | **Deleted.** The in-memory cross-kind indexer is replaced by the persisted `page_ref` table; see `data-model.md`. The `BacklinkEntry` type that renderers consume now lives in `apps/desktop/src/tabs/backlinkTypes.ts`. |
| `apps/desktop/src/tabs/useBacklinks.ts` | React hook that calls the unified `list_backlinks` IPC for a `TabRef` and maps the returned `BacklinkEdge` rows into `BacklinkEntry`s. Used by every page kind including the editor page. The sibling `usePageOutbound` hook does the same for the inverse direction. |
| `apps/desktop/src/tabs/backlinkTypes.ts` | Renderer-side `BacklinkEntry` interface (`{ ref: TabRef \| null, target, label, subtitle?, dead?, linkType? }`): `ref` is the page the row opens, null for a dead link (nothing resolves the ref; `BacklinkEdge.resolved`) or a resolved ref with no page. Decoupled from the SQLite `BacklinkEdge` shape. |
| `apps/desktop/src/tabs/BacklinksList.tsx` | Default renderer for the Page chrome's `backlinks` slot — buttons that route via `onOpenPage`; a row with no page renders muted as its raw ref (dead link). `entryMenu` supplies a row's right-click actions (a task's link rows: Unlink). |
| `apps/desktop/src/components/Analytics/DailyBarChart.tsx` | Generic daily bar chart (`{ label, value }[]`); renders `bar` vizzes. |
| `apps/desktop/src/components/CollapsibleSections.tsx` | Collapsible page sections. Two parts plus a hook: `CollapsibleSections` (state provider), `SectionCollapseControls` (the "Expand all" / "Collapse all" pair), and `useSectionCollapse`, which the kit `Section` (`collapsible`, `defaultCollapsed`; the toggle is a button inside the `<h2>`) reads. Sections register themselves on mount so the controls know what "all" means — only what's **currently rendered** counts, so a filtered-out section is never silently expanded — and the controls self-hide when nothing is registered. **The page places the controls**: Recorded Metrics renders them in the **details rail** beside its filters, which works because the provider wraps the whole `<Page>` and `rightRail` is *rendered* inside Page's subtree (context follows the render tree, not the creation site). For that to be safe the provider renders `children` **bare** — a wrapper element there would break the page chrome's `height: 100%` column. Collapsed ids are the tab entry's state (`useHistoryState`); default is expanded, and stored ids are deliberately **not** reconciled against the rendered set (a section hidden by a page's search must return still collapsed). Pure state/persistence in the sibling `sectionCollapse.ts`. **Not a `Page` prop** — see `.context/usability.md` → "Collapsible page sections". Adopters: none now. |
| `apps/desktop/src/components/TabModal.tsx` | The one dialog for anything that comes from within a tab (About this page, page/viz action forms, a custom component's forms, a command's confirmation). Drawn inside the tab's body (`CenterTabs` makes each body `position: relative`): dims only that tab, sized to its content, title + subtitle + ×, Escape/× close, focus in and back. A tab body stays mounted while another tab shows, so an open modal and a form's typed values survive switching tabs: its state is the body's own React state, no history state. |
| `apps/desktop/src/components/Slideover.tsx` | Right-edge window-level panel (~38vw, at least 360px and never past the screen; backdrop-click + Escape close) for detail openings that aren't from one tab's content (`Navigator`, `BranchPicker`, commit/snapshot detail). |

## The window's hooks

A window's logic is shell-neutral hooks in `apps/desktop/src/window/`, so
every shell (the desktop's and the tablet's, "Shells" below) draws the same
window. `App.tsx` is the window: it calls them, in this order, builds the
`ShellWindow` a shell draws, and lays out the desktop shell itself.
`useStreamThreadMenus` is the one a shell calls (the Navigator, the tablet
shell), since it draws that hook's flows where it lists streams.

| Hook | Owns |
|---|---|
| `useWindowStreams` | Every stream and its threads, the shown stream and thread, the switch, the person's stream and thread commands; loaded on mount and on every reconnect. |
| `useWindowTabs` | Every thread's session of tabs, what each tab registers (title, unsaved edits, Save, Find, actions), the shown thread's active tab and its operations, the agent sessions' tabs, a new thread's first tabs, the tab cap, the buffers the tabs keep. `HOME_TAB`. |
| `useWindowOpeners` | Where a ref opens (its tab, its file, a symbol's line, an agent session or its transcript, a thread, a stream), in-tab navigation, closing a file with unsaved edits; `handleOpenPageRef` for callers made before it. |
| `useWindowHost` | The window as the daemon's host (`clientHost.ts`), taken once the window is ready, the live tab report agents read (focus, visibility, the shown thread, page detail, runs), and the tabs agents queued while the device was away (`list_queued_tabs`, `forget_queued_tabs`). |
| `useWindowCommands` | The context keys a command's `when` reads, the person's offers, the commands the window runs itself, the keyboard shortcuts. |
| `useWindowPages` | The shown thread's tabs as `WindowTab[]` (`window/windowTab.ts`): what draws each page, each body in its navigation context. |
| `useStreamThreadMenus` | Each stream's and thread's menu and the flows they start (rename, add a thread, remove a stream), New Thread requests (`new-thread-bus`) and menus asked for from outside (`navigator-bus`); the shell draws the flows where it lists streams (`reveal`). |
| `<WindowProviders>` | What every shell's window sits in: the panels' runs and layout, the live origins of the shown thread's tabs, the alert toasts, and `useReportUse` (tells the daemon, at most once a second, that the person uses this window: the device used last). |

Each hook has its own test (`window/*.test.tsx`), and
`tests-e2e/specs/shell/window.spec.ts` pins the window's behavior across
them. What stays in `App.tsx`'s desktop branch is the desktop's: the menu
bar and native menu, the rail, the dock, the strip, the layout. The Git
dialogs and the status bar come from the `ShellWindow` in both shells.

### Shells

A window is drawn by one shell (`apps/desktop/src/shells/`), chosen by
`useShellKind` (`chooseShell`; it reads only the `shell` preference, so the
window re-renders when that changes, not on other writes; a device whose
preference differs from its default switches once it loads): a test's override first (the
page's `?shell=desktop|tablet` or the window context's `shell`), then the
device's own choice (the `shell` app preference, per device), then its
kind: a desktop gets `desktop`; a tablet, and a phone until it has its own
shell, get `tablet` once that shell is complete (`shellComplete`: no gap in
the contract below), `desktop` until then. The contract is a hand-kept list
of what a shell draws: complete means every listed contribution has a
place, not that the tablet does all the desktop does (it cannot drag tabs
or order panels, for one).

- **`desktop`** is `App.tsx`'s own layout: menu bar, title bar, Navigator,
  rail, `CenterTabs`, dock.
- **`tablet`** is `TabletShell`: one line at the top (the context: stream
  and thread, then the thread's tabs, then search), the page at full width,
  the panels' tray at the bottom. A tab's
  long press opens the window's tab menu (`buildTabMenu`).
  A tap on the context opens the **switcher** (`TabletSwitcher`, a
  `Slideover`): on a host's page the host's projects first (`/host/projects`;
  a tap on another holds it and goes to `/p/<id>/`), then the streams, each
  with its threads (a tap switches or selects; the current ones are
  `aria-current`). A row's long press or ☰ opens the window's menu for it
  (`useStreamThreadMenus`, which this shell calls itself: it has no
  Navigator), and its flows are inline there: Rename, + New thread (made, it
  is listed; a tap selects it, as in the Navigator), Remove… (the shared
  `RemoveStreamDialog`). New Thread… from anywhere opens it on the field.
  The top line's ☰ (`tablet-menu`) holds the menu bar's commands (Save,
  Find, the extensions' `ui.menu` ones) as File ▸, Edit ▸ and View ▸
  (`shellMenu`: the OS's own edit items left out; View turns panels on and
  off, and the tray shows the ones on). The top line also has the
  stream's branch (`BranchChip`) and, when other threads' agents wait on the
  person, how many (`tablet-context-waiting`). The switcher's projects link
  to the host's home (All projects…), where a project is let go and the
  device forgotten; a marked thread shows its mark; + New stream… is there
  only with git on; the new-thread field is made only by Enter, and its
  Escape closes it alone.
  The ☰ also has **Continue from ▸ <device>** when another device has pages
  open in the shown thread (`window/continueFrom.ts`, read as the menu
  opens): it opens that device's page tabs here, its shown one last. The
  two devices share nothing after; agent sessions show on both already.
  The **tray** (`shells/PanelTray.tsx`) is the rail's panels in the
  device's rail order (`usePanelLayout`), each a button with its icon, name
  and count, then the dock's bar. A tap opens the panel as a sheet (its
  choices, its body whole, Open, Pin); **Pin** keeps one panel beside the
  page as a column (`PinnedPanel`), by the device's `tablet.pinnedPanel`
  preference, until its pin is pressed again.

**A tab beside the page.** A thread's session can show one tab beside the
active one (`Session.beside`, read through `besideSlot`: none once that
tab closes or is the active one, so no closing operation needs to know;
kept in the stored session). The window maps it to tab ids
(`useWindowTabs`: `centerBeside`, `setCenterBeside`; `ShellWindow`:
`besideTabId`, `setBeside`), and `TabBodies` draws the beside body after
the active one, both shown, under a header. The tablet offers it on a
tab's menu (Show Beside / Stop Showing Beside) and the beside column's
header has its name and a ×: an agent's session beside the page it shows.
The desktop strip has no item for it yet.

**Choosing the layout.** Where a choice makes sense (a device that is no
desktop, or one that chose the tablet's), both shells offer Desktop Layout
and Tablet Layout (`layoutItems`): the tablet's ☰ under Layout ▸, the
desktop's in-window View menu at its end. A pick is the device's `shell`
preference. The Mac app offers none.

App builds one `ShellWindow` (`shells/shellWindow.ts`): the streams and
threads and their operations, the shown thread's tabs, `closeTab` (a file's
tab closes its file, a diff's its diff, a session's the session),
`reorderTabs`, opening a page and search, the menu bar's commands, the tray,
the Git dialogs and the status bar. A tablet tab's menu also has Move Left
and Move Right (no drag on a finger). Only the shown tab has its × (an
agent session's closes the session, as on the desktop): a tap on another
tab only shows it, where a short tab's × would take the tap; its menu has
Close. Tablet bodies are keyed by stream, as
the desktop's strip is. The dock's panel opens over the column a shell
marks `data-dock-column`. Both shells draw tab bodies through
`TabBodies` (`components/CenterTabs/TabBodies.tsx`: mounted when first
shown, then kept; `center-tab-body-<id>`). Toasts, confirmations, Quick
Open, the daemon-down dialogs and the connection banner are drawn outside
the shell, for both.

**The contract** (`shells/shellContract.ts`): every shell draws every
contribution the window has (tabs, tab menus, streams and threads, panels,
dock panels, panel alerts, menu commands, search, tab order, Git dialogs,
background tasks). `SHELL_PLACES` names
where; a `null` is a gap still to build, and `TabletShell.test.tsx` holds
the list of gaps so it only shrinks.

## Renderers

`PageTree` passes fill height through stack and selected switch containers
when their visible descendants contain a filling viz. Keep that flex chain
intact: the agent-session page is a stack of its terminal, and a
collapsed terminal cannot activate or resume its session (`useShown`). The
browser regression checks usable terminal height before and after reload.

A URI names a thing; a **page** is one **renderer** of it. A tab's id is
the URI it shows, and nothing in the desktop keeps a list of page kinds.

Foundation's `contribution-run` renderer reads the run ID from the
`oxplow/contribution_run` URI and embeds `oxplow/run-details`. The same
part takes a named `run_id` when embedded in a page or expanded from a row.

**Which page draws a URI** (the daemon decides which pages *can*; the
window picks among them):

*Which can.* One place, `pages/renderers.rs` `renderers_for(svc, uri, ctx,
viewer) -> Vec<Renderer { page, title, default }>`. The desktop (RPC
`renderers_for { uri, stream_id }`), an agent (the read command
`oxplow.page.renderers { uri, stream_id? }`) and `oxplow_find_page { about }`
all ask it. A page is offered for a URI when, in this order,

1. its `for` names the URI's resource (an oxplow resource
   `<namespace>/<name>`, or the scheme `https` / `http` for a web page);
2. its `accepts` hold for the URI's params: each named param `present`,
   `absent` or matching its anchored pattern (`param_pattern`); and
3. when it says `accepts: { content: <loader> }` (`Page.accepts_content`;
   at load the name must be a loader of the page, and neither it nor
   anything it reads may be a `page` loader), that loader yields at least
   one row.

The list is in the order the enabled extensions list their pages, the
pages whose step-3 chain reads the content's text (their `content:` asks
for it) after the rest; a check on the URI's params alone or on what the
file is (its stat) keeps its place. Step 3
runs only that loader's dependency chain (`Page::loader_chain`: `sql`,
`rows`, a read-only `command`, and the system's `content`) as the viewer,
for the stream the call names. Each check has 2 seconds and 1 MiB
(`ACCEPT_TIMEOUT`, `ACCEPT_RESULT_BYTES`); an error, a timeout or a
command that is not a read means the page is not offered, never an error
to the caller. The URI's `content` is resolved once per call, and only
when a page that passed steps 1-2 reads it to decide: with `text` if one
of them asks for text (`content: { text: true }`), at the largest
`max_bytes` among them. The checks of the pages run at once.

*Which one.* `pickRenderer(list, view)` (`pages/renderers.ts`), from the
daemon's list:

1. The view key `#oxplow.renderer=<namespace>/<page>` names one of them
   (a name not in the list is ignored).
2. Else the first page with `default: true`; else the first. Several
   defaults of one resource are allowed when each decides by
   `accepts.content` (`renderer_problem`): the Media page and the Editor
   both open a file, one an image or a PDF, the other a text file, and for
   a file both take (an SVG is text) the list's order decides, so the
   Editor opens it and Media is its other mode.
3. Else (an empty list) foundation's `resource` page (`pages/ResourcePage.tsx`): the
   resource's label and params, or the raw URI muted as a dead link when
   nothing declares the resource or its dataset has no row. Never an
   error, never a toast.

**See also** in the nav bar's ☰ (a submenu, `page-see-also`, right after the standard items beside About this page; each link's description is its hover, `MenuItem.hint`; none when the page has no links) lists the page's `see_also:` links on every page; a document page also draws them as the rail's group, a page that fills only here.

**Modes in the nav bar** (`tabs/PageModes.tsx`, before the action
buttons) swap between the pages that draw the URI in one click when the
daemon lists several (`PageNavigation.renderers`): two or three are a
segmented control (`page-nav-mode-<extension>/<page>`, the one drawing
`aria-pressed`), more are one button named for the current mode
(`page-nav-modes`) that opens the list (`menu-item-page-mode-<…>`, the
current checked). Cmd+Shift+V goes to the next (`nextMode`). The same
list is **View as** in the nav bar's ☰ (a submenu, `menu-item-page-open-with`,
each renderer `menu-item-page-open-with-<extension>/<page>`, the one
drawing it checked), which keyboard users and agents' text keep. All run
the same pick (`openWithOf`). Picking one is a view change
(Back returns to the first) **in this tab**: a tab that already shows the
URI in the picked mode closes, so a page shows once per mode. Picking the
default renderer drops the key rather than writing it, because an explicit
default and an absent key are different modes to the tab store (it stays
synchronous and never asks the daemon which renderer is the default); a
URI that names the default explicitly is its own mode. State (`historyState`,
`from`) carries across a filter in a mode, not across a change of mode. `App.tsx` `renderTab` draws a route
(`oxplow:oxplow/page?page=…`) through `routeTab` (its page file, else
`MissingPage`; a shown view, `page=temp/<id>`, through `TempPage`), and
anything else through the page file of the renderer
`chooseRenderer` picks from the daemon's list, else
`builtInPages.resource` (the fallback, the one built-in). Every page draws
in `PageFileView` / `PageHost`; the desktop reads every page from a
page file. A pinned renderer's tab
(`pinned: true`, the agent session) is pinned; an agent session's tab also
draws its harness's logo, its status dot and what it waits on, from the
window's session list and statuses (`centerTabs`). Page memory (history
state, scroll) is scoped by
`keyIdentityOf` for a page or metric, and `resource:<resource>`
otherwise. A tab's label and icon come from `recordedPageKind(ref)` /
`kindForTabId`: a route's page id, else the URI's resource
(`oxplow/file`), else a web page's scheme.

Foundation's page files are oxplow's renderers (`agent-session`,
`commit`, `csv` (a CSV file as a table, its first row the columns), `data-file` (a JSON or YAML file as a tree of its values), `diagram` (a mermaid file drawn), `directory`, `editor`, `file-viewer`, `markdown` (a `.md` file
drawn as a document, on any filesystem and revision: a mode beside the
Editor and the Text view, never the default; `embed` it with a `uri` to
draw a markdown file inside another page), `media` (an image or a PDF
shown as itself, the default for one anywhere; the Text view stands
aside for it), `tsv` (a TSV file as a table), `wiki-page`, `task`,
and `diff-view` for `oxplow/snapshot`, `oxplow/request` and `oxplow/turn`). An agent
session's tab follows its row (`reconcileSessionTabs`): a session closed on
another device loses its tab here too, and the thread's other tabs stay. The
tabs a device keeps per thread (`tab_session`) go with their thread. There is
no `change-analysis` page.

## Tab id format

Built only by the helpers in `apps/desktop/src/tabs/pageRefs.ts` — never
hand-format an id.

**A tab's id is the URI it shows** ([resources.md](./resources.md)),
parsed through the shared grammar (`apps/desktop/src/uri/uri.ts`), never
split by hand (`oxplow:oxplow/task?id=tsk42&provider=oxtask`). A web
page's id is its URL. A tab's view (`#lines=…`, a filter, a pick) rides in
the id after `#` but is not its identity: the `?` names what the page
shows, the `#` how it shows it, and the identity is the id without its
`#` (`identityOf`); a param a link sets to name the content is therefore
a `resource` param, in the `?`, so it opens its own tab
(extensions-pages.md "role"). A `[[…]]` link, a `page_ref` row, a backlink and a tab
all agree on one string. **Tabs match on more than identity: a tab shows
an identity in a display mode** (`modeOf`: the `#oxplow.renderer` value,
`""` when the view names none — the default). The Text view of a file and
its Definition are two tabs; a page (with its mode) shows once. Things
about the resource itself (bookmarks, backlinks, the origin's
position) stay on identity alone. Two shapes:

- **A thing** (a file, directory, knowledge page, task, commit, metric,
  web page, …): the id is the thing's URI, and a renderer draws it
  ("Renderers").
- **A route** (`oxplow:oxplow/page?page=<id>`): a page file with no
  `for` — not a thing in the graph. Its id is
  `oxplow:oxplow/page?page=<id>` plus its params for oxplow's own
  (oxplow-foundation has `namespace: oxplow`, so its pages are
  core-named as its commands are: `oxplow:oxplow/page?page=work`,
  `oxplow:oxplow/page?page=settings#area=agents`, the area in the `#`
  view) and
  `oxplow:oxplow/page?page=<namespace>/<id>` plus its params for any other
  extension's. `pagePayload(ref)` reads it back as `{ extension, page,
  params }` (`extension` null for oxplow's). Nothing
  rides beside the id: what a page shows is its params (a diff's spec,
  Settings' landing section, a new item's parent), and what only one step
  of a tab keeps (a clipboard compare's two texts) is that entry's history
  state. A `?` param names the thing shown; a view (a filter, a pick, a
  line, a mode, an open panel) is the `#`. Routes never appear
  in `page_ref`. Params are the URI's own, sorted by key, and their values escape only
  what the grammar needs (`&`, `=`, `#`, `%`, whitespace, non-ASCII),
  so `path=src/a.ts&left=git:abc` stays readable.

`refFromTabId(id)` rebuilds the tab ref from an id alone: every oxplow
URI is a tab (an agent session's is pinned). A web URL is no tab: it opens
in the system browser ([web-links.md](./web-links.md)). It returns
`null` for anything else, and callers (rail History, Go To, the
launcher's Recent) drop the row rather than open a blank tab. Whether a
page by a route's id exists is the declaration's business, and an
undeclared one draws "No such page" (once the extensions were read again:
a page just made opens before the window has heard of it); a URI nothing renders draws the
fallback `resource` page. `newTaskRef(payload)` names the `new-task`
page (an oxplow-bundled form page, `new-task`) with its `parent` param.

There are no sentinel tab ids (`HOME_TAB` in `window/useWindowTabs.ts` means "nothing
chosen", never a tab), and "is this the editor's working-tree file" is
`diskFilePath(id)` (null for a pinned revision such as
`oxplow:oxplow/file?path=src/a.rs&rev=git:HEAD`, which is a read-only viewer tab).

**No compatibility layer for old ids.** When a kind is renamed or a page
moves into an extension, its saved tabs, bookmarks and history are dropped:
a stored session (`tab_session`) of an old shape reads as none — see the decision in [resources.md](./resources.md).

| Thing | Id format | Example |
|---|---|---|
| file | `oxplow:oxplow/file?path=<path>[&rev=<rev>][#lines=N-N]` — a line is the view (`fileRefAt(path, line)`, `lineOf(ref)`); the working tree has no `rev`; `rev=git:<ref>` / `rev=snap:<id>` pin a version (`revisionSlot` in `revision.ts`); a literal `&`/`=`/`#`/`%` in a path is percent-encoded | `oxplow:oxplow/file?path=crates/oxplow-app/src/lib.rs`, `oxplow:oxplow/file?path=src/a.rs&rev=git:HEAD` |
| dir | `oxplow:oxplow/dir?path=<path>` | `oxplow:oxplow/dir?path=crates/oxplow-app` |
| knowledge page | `oxplow:oxplow/knowledge?id=<id>&store=<store>` | `oxplow:oxplow/knowledge?id=how-stop-hook-fires&store=oxwiki` |
| task | `oxplow:oxplow/task?id=<id>&provider=<provider>` — every list's item (`taskTabRef(uri)`) opens `TaskPage` | `oxplow:oxplow/task?id=&provider=oxtask`, `oxplow:oxplow/task?id=W-1&provider=fake` |
| commit | `oxplow:oxplow/commit?sha=<sha>` | `oxplow:oxplow/commit?sha=abc1234` |
| metric | `oxplow:oxplow/metric?metric=<key>[#view]` (`metricRef(key, view?)`) | `oxplow:oxplow/metric?metric=oxplow.coverage.abs_pct` |
| route | `oxplow:oxplow/page?page=<id>[&params]` (oxplow's) / `oxplow:oxplow/page?page=<namespace>/<id>[&params]` (`pageTabRef(id, params?, view?)`, `extPageRef(ext, id, params?, view?)`, plus typed wrappers: `diffRef`, `endpointDiffRef`, `duplicateBlockRef`, `settingsRef`, `newTaskRef`, …) — a route; see "Declared pages" below | `oxplow:oxplow/page?page=work`, `oxplow:oxplow/page?page=symbols&path=src/lib.rs`, `oxplow:oxplow/page?page=github/open-prs`, `oxplow:oxplow/page?page=acme/pr&ref=oxplow:acme/pr?id%3D12` |
| symbol | `oxplow:oxplow/symbol?path=<path>&symbol=<name>` (`v_symbol.uri`, `symbolRef(uri)`) — no revision in the id; never a tab: opening one (`handleOpenPage`, or in-tab navigation) resolves it (`resolve_symbol`) and opens its file at the name's line (`openSymbol`). A pinned one (`rev=snap:<id>` / `rev=git:<sha>`) opens the file viewer at that revision; if the version is gone it shows a notice and opens the current symbol | `oxplow:oxplow/symbol?path=src/lib.rs&symbol=Widget::spin` |
| agent_session | `oxplow:oxplow/agent_session?id=<ses id>` (`agentSessionRef(id)`, pinned; the one URI whose tab is pinned) — an open agent session's terminal; its tab draws its harness's declared logo (`WindowTab.icon` from `HarnessListing.icon`, `AgentIcon`; the generic robot when it declares none) | `oxplow:oxplow/agent_session?id=ses3` |

## Resource pages and standalone pages

Every page is one of two kinds, told by `for:`.

- A **resource page** (`for: <resource>`) is a *display mode* of the
  resources it names: a commit, a metric, a file. It is never opened on its
  own and never listed. The resource is what search finds and what View as
  offers modes of. So it takes no `category`, `keywords` or `badge`
  (load errors), must declare a `uri` param (the URI it shows; the host
  gives it), and the launcher, `launcher_unfilled_params`, `launcherCounts`
  and `oxplow_find_page` (without `about`) skip it. `v_page` keeps its `for`
  column.
- A **standalone page** (no `for:`) has its own loaders and is the page the
  launcher and search list.

**The system hands a resource page its content.** The first loader of every
resource page is `content`, declared by the system, never by the author
(`Loader::Content`, `pages/content.rs::resolve_content`). The page reads it
as `FROM content` or `{ from: content.<col> }`; it never queries for the
record it renders. What `content` holds, by the resource of its `uri` param:

| Resource | `content` |
|---|---|
| `oxplow/file` | one row from the filesystem's `stat`: `uri, path, filesystem, rev, kind, size, modified_at, is_text, language`; with `content: { text: true }` also `text` (NULL for a binary file) and `truncated`. No such file, or the page opened with no URI: no row, the same columns (`empty_content`), so a loader naming one still runs. |
| A resource a dataset resolves (its `resolve:`: commit, task, metric, …) | that dataset's row, every column (`SELECT * … WHERE uri = <identity>`). No row: no row. |
| Any other (a folder, a web page) | one row `{ uri }` |

The page key `content: { text: bool, max_bytes }` configures it (default:
no text, 64 KiB; `max_bytes` at most 4 MiB). Text is read with a ranged
read of `max_bytes + 1`, so a large file costs no more than a small one.
`content` is keyed by the resource's identity (the URI without its view)
and its options, so two views of one resource share one read. A file's
`content` re-runs when `v_file` changes; a dataset's row, when its dataset
does. `content` is a reserved name: an author's loader or param named
`content` is refused, and a standalone page that reads it is too. The
dry-run check (`checks.rs`) does not run loaders that read `content`.

"The page's row" (`{{row.x}}` in a `label`, a whole-page action's `when`,
the alert and a count) is the first loader its *author* declared
(`Page::first_loader`, desktop `firstLoader`), else `content`.

## Page files

The catalog's runtime activation listener also invalidates every open
page run. Reloading only the extension metadata leaves runs with no SQL
loaders (a dashboard of embeds or a markdown page) on their old definition
after deploy. The existing listener sends `page_runs.notify_everything()`
before `ExtensionsChanged`; it does not add another event-bus listener.

A page file is `pages/<slug>.yaml` (a page: a tab), `parts/<slug>.yaml`
(a part: drawn only inside a host) or `queries/<slug>.yaml` (a query: rows
only, no view; see `.context/extensions-pages.md` "Three kinds, by folder").
A page has three sections (`crates/oxplow-app/src/pages/schema.rs`). It is the one unit that
defines what the person sees:

- **Metadata**: `title`, `description`, `label`, `icon`, `category`,
  `keywords`, typed `params` (`role: resource | filter`; a `switch`'s param
  is a filter by default; a param a column `select:`s is a `selection`),
  `for` / `accepts` / `default` / `pinned` (a
  resource page, see above; it also takes `content:`), `refresh`, `needs`, whole-page
  `actions`, `alert`, `tool` (an MCP tool `<namespace>_<tool>` whose
  input is the params and whose call is `oxplow.page.run`; kept for the
  few questions agents ask every session — foundation's `thread_tasks`,
  `next_task`, `catalog` — everything else is
  `find_page` → `run_page`), `answers` (`{ question, about?, params,
  skill? }`: what agents find a page by and what `extension test`
  runs) and `badge`
  (`{ loader, column? }`).
- **`loaders:`** — named **loaders**, in order (a resource page's first is the
  system's `content`); a loader reads only the ones
  before it: `sql` (binds `:param`s; an earlier loader reads as a table of
  its name), `command` (a read-only command run as the viewer, `args`
  each `{ param }`, `{ from: <loader>.<column> }` or a literal; it must
  say `reads` (datasets) or `refresh` (`manual`, `{ every }`); `items:
  <field>` takes a list inside its result as the rows, as the `definition`
  page reads `oxplow.page.describe`'s `nodes`), `page`
  (another page's `loader`, with `params`) or `rows` (inline). A loader's
  name is a plain identifier, never a dataset's (`v_*`, `m_*`).
- **Definition in About this page** opens the page's running copy (`running_uri`) drawn
  as foundation's `definition` page, which is a display mode of a page's
  YAML file: `for: oxplow/file`, `accepts: { path: '^[\w./-]+\.yaml$',
  content: definition }` (offered only when `oxplow.page.describe` finds a
  page in the file), `content: { text: true }`. The view is
  `#oxplow.renderer=oxplow/definition&params=<the run's params
  as JSON>` (`viewActions.ts::definitionUri`); the tab reads
  `Definition: <slug>.yaml`. View as on any page file lists it beside the
  Text view, which stays the default and shows the raw YAML (Definition
  has no YAML section). A page with no running copy (an
  extension that runs from its source) has no Definition row
  (`PageHost`); there is no menu action for it. Definition reads the file once (`oxplow.page.describe`
  over the file's `content.uri` and `content.text`) and shows: where the
  page comes from (its Source is that
  same running copy, a link that opens it raw in the Text view with the
  `#oxplow.renderer=` key; never the editable worktree file), its
  description, how it is used (a line each: what it draws, that it is a
  display mode of a resource, its tab, updates, how agents read
  and find it), its
  params with this run's values, its loaders (what each runs and reads,
  its rows), its view as an outline (a node a line: its viz and loader,
  title, columns and settings; embeds and slot mounts included) and its
  actions where they sit. The offered list puts a page that opens the file
  to decide (its `accepts.content` chain reads `content`) after the pages
  that take any such file, a check on the URI's params alone among them,
  so the first (when none is flagged `default`) is the general one.
  `v_page.running_uri` (and `PageProvenance.running_uri`, in the bindings) is the file URI of the copy that runs
  (`…&rev=<hash>&filesystem=oxplow:extensions`, NULL with no deployment):
  the link to open for "the page as it runs", pinned to that deployment.
- **`view:`** (and an optional `rail:`) — a tree of nodes: `stack`,
  `grid` (children with `size`), `switch` (`{ param, children }`: the
  child whose id is the param's value), `viz` (+ `from: <loader>`, the
  viz's role block, `columns`, row `actions`, `empty`), `embed`
  (`{ page, params }`: params flow by name from the host's params and its
  loaders' first rows, `params` naming any explicitly), `slot` (a name
  other extensions mount pages at), `markdown` (static text) and
  `component` (`{ id, props }`: a custom component fed the page's data).
  Every node has an `id` (default: its loader, embedded page, slot or
  component; else `stack`, `stack-2`, …), unique in the page; `title`,
  `replaceable` and `size` are on any node.

A viz node's config is a `VizConfig` (`Viz` names the kind; `VizRun`
is what a run holds for it). Its rows are its loader's. The shape checks,
action parsing (`viz_actions.rs`), text renderers (`viz_text.rs`) and the
desktop's viz components all work from it. The YAML only binds: logic is
SQL or a read command. An **inline page** (`parse_inline_page`: a markdown
` ```oxplow-page ` block, an agent's one-off) only reads: no `command`
loaders, no actions, forms, terminals, editors, components or slots.

The shared Rust metadata types are `PageParam`, `PageColumn`, `PageAction`,
`PageAlert` and `PageProvenance`; the viewer's runtime context is
`ViewContext`.

`oxplow extension check` dry-runs every page (`pages/checks.rs`: each
page runs with its example params; layout warnings and column checks
report what would draw badly). Load checks refuse a page file whose
renderer, component, replaceable or params declarations do not hold.
A slot mount whose host page is missing is a warning.

**Shown views** are temp pages. An agent's `spec` is written as the page
file `<id>.yaml` on `oxplow:temp` (`filesystems.md`) and shown as the page
`temp/<id>` (`oxplow:oxplow/page?page=temp/<id>`), the same kind of thing
as a shipped page. `parse_temp_page(id, text)` is `parse_page("temp", …)`
plus the inline rules (it only reads: no `command` loaders, actions, forms,
terminals, editors, components or slots) and `for:` refused (a view is not a
display mode). `ExtensionCatalog::find_page("temp/<id>")` reads and parses
the file (cached by its modified time; a read counts as use for the GC), so
a run, `get_page` and `open_page { page: "temp/<id>" }` need nothing
special; the page's `PageProvenance.running_uri` is its temp file, so **Show
definition** works as for any page. The `<id>` is a hash of the YAML
(`v<16 hex>`): showing the same YAML again is the same page and refreshes
its file. The desktop routes `temp/` through `TempPage` (`pages/TempPage.tsx`):
it asks the daemon for the page (`get_page`) and draws it with
`PageFileView`; the tab is labelled "View" until the page's title is
registered. A daemon restart keeps the file, so the tab still opens. A file
the GC removed (7 days idle, 200 files, 32 MB) or that was never written
shows "This view is gone" in its place. View params live in the URI's `#`.

Every page host with a running copy has **Definition** in About this page, which opens Definition (there is no Show definition action).
A shown view (a `temp/` page) also offers **Save as knowledge page…** and **Save as Page…**.
Both read the YAML through the file read (`readAt(streamId, "<id>.yaml",
{ filesystem: "oxplow:temp" })`), so the saved page is exactly the file. The
forms live in the rail (Enter submits, Escape cancels). Saving as a knowledge page
offers the `oxplow/knowledge.new` point (each store's own command, with the
title and an `oxplow-page` fence as the body), so the saved page remains live. Saving as a page runs
`oxplow.extension.write_page { extension, page, spec, deploy: true }`,
then opens that page; the extension defaults to app preference
`pages.extension`, else `my-pages`, and a successful save remembers it.
Title edits preserve the YAML document's comments and key order.
Refused writes keep the form and source for retry. A component's shown
inline page offers Save as Page for any valid node tree,
including inline rows and multiple loaders.

**Show as** on a page table renders the same loaded rows as Table, List,
Number, Bar, Line, or Treemap. Only a table that says `chartable: true`
offers it (a table of records has nothing to chart), and only the page's
own: an
embedded page's tables (a dashboard tile, an Alerts section) are that
page's. The shell keeps the choice and its column roles in the tab entry's
history state. **Save as Page** takes the selected presentation and the
table's columns (labels, formats, links), with a loader that borrows the
original page's loader using the params the person set (the tab's, not
what the page resolved: a default such as `head_sha` stays a default, so a
page saved from Git History follows new commits). A temporary shown view
carries its original loader definitions into the saved page. Number uses
the chosen column of the first row. A view saved as a table is
`chartable` itself.

**Running one** (`pages/runner.rs`, `PageRunner::run`): params resolve in
this order (supplied, else the viewer's context, else the default;
`head_sha` the viewed stream's HEAD; a stream change re-runs a page
that declares it). A page whose `needs` (a capability such as
`knowledge`, or a shared model such as `model:oxplow/task_record`) are unmet runs no loader: its run has
`inactive` with the unmet needs and a message, and the page says so.
A `sql` loader reads the extension's settings through `config()`.
Loaders run in order: a `sql`
loader gets each earlier loader it names as a temp table of that name
(`SqlQuery.temp`, beside `metric_grid()`'s). The loaders it names and the
`:param`s it binds — what reruns it and what it waits for — are read when
the page loads with the one SQL tokenizer (`oxplow_db::sql_tokens`:
strings, comments and quoted identifiers never hide or invent a name);
SQLite judges the rest when it runs; a `command` loader runs only
a command whose access is a read (`Access::reads_only`), as the viewer
(`Actor::Page { page_id: <page>#<loader>, on_behalf_of }`), its result a `{ columns, rows }` table as is, objects a row
each, else one `value`; a `page` loader runs that page and takes its
loader. A loader that fails carries its `error` and the rest of the page
still shows. Within one run, embeds included, a loader with the same
definition and inputs (its `key`) runs once. A loader only a switch's
hidden children show doesn't run; one no node shows does (it feeds an
embed, the badge or a later loader). The tree resolves a switch to its
child in view (the param's value, else the first) and an embed to its
page's run, its params by name: the embed's `params`, else the host's
param of that name, else that column of the host loaders' first rows in
order. A `slot` node shows the parts enabled extensions mount there
(`ui.mounts: [{ page: <slug>, at: <namespace>/<page>.<name>, position?, title?,
size? }]`, loaded as `ExtensionUi.page_slots`): each runs as an embed, its
params by name from the host, its node id the mounted page's id with `.`
for `/` (`beta.extra`); by extension name; `position: start` puts it first
among the slot's siblings, `{ before | after: <sibling id> }` beside that
sibling, otherwise it sits at the slot. A **panel**'s parts (`body`,
`badge`, `collapsed`, `count`) each name one of its extension's pages
(a badge page declares `badge` or `alert`; a stream or thread panel's
pages take `stream_id` / `thread_id`), and a **replacement** names a
page (`ui.mounts: [{ page, at: <target>, version }]`,
`UiReplacement.page_id`), checked against the same props contract. Which replacement shows is decided by the page run
(`PageRunner::replacement`: the person's choice, the only candidate, the item's provider), which runs it as the node's embed. `dirty_loaders` is what a change makes run again: loaders that
read a changed dataset (a command loader's are its `reads`) or bind a
changed param, and everything downstream of them.

**Drafts** (`PageRunner::draft(svc, checkout, extension)`): the
extension's source in another stream's checkout, run over live data —
its pages found first, its datasets read through an overlay of temp views
(`extensions::draft_overlay`), its commands whatever is deployed (a
draft's code never acts). `oxplow.page.run { page, draft: true }` reads
the caller's stream's draft; its text starts `Draft of <page> (stream
strN, not deployed)` and its json carries `draft: { stream, checkout }`.

**What the person is looking at**: a window's tab report carries
`detail_json: { runId, focus }` for a page tab (`focus` is `{ node }` when
the tab's `#node=<id>` lands on a node, else null; no row focus is
reported yet), and
`oxplow_get_open_page` returns that open run as `pageRun: { page, title,
params, focus, source, text }` — the person's own run, not a re-run.

**Showing a page** (`oxplow.page.show { page, params } | { spec }`,
the agent's `oxplow_show_page`): a page by id opens at its uri; an
inline `spec` is checked (`parse_temp_page`), written to `oxplow:temp` as
`<id>.yaml` and shown as `oxplow:oxplow/page?page=temp/<id>`. It opens as a tab of the caller's thread when a
window is open (`tabs.write/open`; `opened`, else `why`) and returns the
page's text.

**Open runs** (`pages/open_runs.rs`, `Services.page_runs`): Interest starts
before the first loader read: an invalidation revision is captured before execution
and checked under the same fence as insertion. Dataset/measure invalidations which
reach the run's actual reads retry its initial execution; catalog-wide changes also
retry. Unrelated writes (including records from its own command loaders) do not
starve opening. The record keeps a change only while an open that began before it is still reading. A later change finds the published run. This closes the query/registration gap without a timed missed-event cache.
A window opens
a run (`open_page { page | specYaml, params, streamId, threadId }`
→ `{ runId, run }`; a left-nav panel's part is `open_panel_part { panel,
part, choices?, streamId, threadId }`, the daemon saying which page
and with what, and its reply and snapshots carrying the part's `panel`
view: the header's count and the toggles) and closes it (`close_page`); a pick, filter or
switch is `set_page_params`, Refresh `rerun_page`. The change loop
(`datasets_changed::spawn`) signals `PageRuns` as it tells the assets
(never a second bus listener): datasets changed, measures landed, or
everything (it lagged); the bus signals the live datasets an event changed
(`EventBus::reach_open_runs`: a keychain write, a config edit). A worker started at boot coalesces signals for
100 ms and re-runs each open run one of whose loaders (embeds included)
read a changed dataset or measure — a command loader's are its `reads` —
then emits `OxplowEvent::PageRunChanged { runId, seq, loaders, tree }`
for each that changed, as soon as that run is re-run (not after the whole pass): the loaders whose rows differ (an embed's as
`<embed>/<loader>`), never the rows. A re-run of one run that takes 250 ms or
more logs `slow page re-run` (run, page, loaders, `took_ms`): the place
to look when a page, or the window around it, lags. The window fetches what changed in
one `fetch_page_runs` batch, whose entries are `{ run, seq }` captured
under the same lock. It drops replies older than the actual snapshot
sequence it applied, not the triggering notice's sequence. Direct
parameter/refresh operations fence fetch replies at both start and finish;
an overlapping reply reconciles from a fresh snapshot instead of replacing
newer state (`apps/desktop/src/pageRuns.ts`: runs shared by key, closed
250 ms after the last host lets go, every run opened again after a
reconnect). A closed run's last rows are kept (`KEPT_RUNS`, the newest 32:
about four streams' tabs): a page opened on the same key starts on them,
marked `stale` with no run id (an action finds "The page isn't open yet"),
until its new run answers, so coming back to a stream shows the page, not
its loading screen. The window's run store publishes its whole live roster with
`runIds()` / `subscribeRunIds`, including panel and markdown subscriptions.
`TabReport.runs` carries that roster, and its heartbeat reads the ids again
instead of repeating a cached list. Reports use a single-flight writer:
while one is in flight, only the newest pending snapshot is retained, so
an older HTTP report cannot arrive after a newer roster and close its runs.
Runs belong to their window's connection (the request's caller); reports prune only that connection's
previously acknowledged runs which are now absent. The event socket's
`connection` query param (with `device`, `name` and `kind`) names the same id used by logs, reports and the
client host (`uiClientId.ts`: `con-<uuid>`, one per page load, in memory; independent of the API/transport import graph), and its
disconnect and connection expiry reclaim owned runs. The socket releases them only when it is the connection's current socket (`SocketLease`). A reconnect clears the
old roster and reopens its held runs; stale open replies are fenced out and
closed instead of resurrecting old ids. A dataset change keeps the loaders it didn't reach:
the re-run is seeded (`PageRunner::run_seeded`) with every loader run —
embeds' and mounts' too — that read none of the changed datasets or
measures and reads no loader that did (`runner::unreached`), so only the
rest query again. The runs one change re-runs also share what they run
(`PageRunner::run_in` over one memo per viewer and view context): the
Git panel's parts all borrow foundation's `worktree-files` loaders, and
each edit used to run them once per part. A memo key names the loader, its
bound params, the stream, its inputs and the reading extension, so two
extensions' identical loaders don't share an answer. A param change or
Refresh runs the page whole. Per-run request revisions fence
asynchronous completions: a slow older refresh cannot replace newer params or rows.
The desired request is recorded before execution so concurrent invalidation uses it.

Each returned run has a shared **5 MiB serialized loader-result budget**, including
embeds, rail trees and slot mounts. Admission preserves a prefix of whole rows,
marks cropped results `truncated`, and keeps read/coverage provenance. Downstream
loaders see only admitted rows. Memo entries are independently bounded and every
retained copy counts against the shared budget. This bounds loader results, not
page definitions, params or tree metadata; metadata which cannot fit produces a
bounded diagnostic rather than silently losing provenance.

**Actions** (`pages/actions.rs`, `run_page_action { runId, node?, action,
row?, input?, drop?, confirmed }`): pressed on an open run. A whole-page
action binds the run's params; a node's row action runs on the row the
presser names, which must be one the run holds (matched on the columns
given: a row that changed under the press is refused); a holds-one-row
action on its node's one row, read by the server. The checks and input
binding are `viz_actions::prepare_resolved`, and it runs as the page
acting for the presser (`Actor::Page`). An agent presses with
`oxplow.page.run_action { page, params, node?, action, row? }`, which
holds a run of its own for the press. Forms: `page_form { runId, node }` is a
form node's start (its defaults with params bound, its loader's first
row, its `choices` and object fields' `from` read from the pages they
name: `<namespace>/<page>` takes its first loader, `<namespace>/<page>#<loader>`
that one), `submit_page_form` submits it as the page for the person, and
`page_action_form { runId, node?, action, row? }` is a form action's
start. A whole-page action may read `{{row.x}}` / `when:`: the first
loader's one row.

**The renderers cache** (`pages/useRenderers.ts`). The window asks
`renderers_for` once per identity (the URI without its `#` view) and
stream and keeps the promise (`createRenderersCache`, the window's
`renderersCache`); a failed ask is an empty list (the fallback page draws
the URI) and is recorded as an operation error. The cache is keyed with
the extensions: whenever `useExtensions` loads a new array (a deploy, a
reconnect) every list is asked again, and an answer from before the reload
is discarded. The old list stands until the new one arrives: treating it as
still pending would draw `TabLoading`, unmounting every open tab with its
terminal session and any open menu. A list is *not* refreshed when a file's
content changes, so a page with `accepts.content` is judged on the
content as of the first ask until the extensions reload. Routing stays
synchronous: `App.tsx` lists the URIs of the thread's tab bodies
(`drawnByRenderer`: not a route or a symbol) and
`useRenderers` fetches them in an effect; `renderTab` reads the settled
list (`renderersOf(uri)`), and a tab whose first ask is still pending
draws a brief "Loading…" (`TabLoading`) until it settles, which
re-renders the tabs (the lookup is a new function). `openRef`'s `open`
starts the ask before the tab exists, so a link usually opens on an
answer. The tab's nav context carries the list as `renderers` for Open
With.

**The desktop host** (`apps/desktop/src/pages/PageHost.tsx`). `App.tsx`
draws a tab from its page file first (`pages/pageFiles.ts`):
`chooseRoute` finds a route's page by id (`pageFileOf`: oxplow's — the
`oxplow` namespace, `CORE_NAMESPACE` — by its slug, any other's by
`<namespace>/<slug>`), `chooseRenderer` a resource URI's: the page file
named by `pickRenderer` over the daemon's `renderers_for` list
("Renderers"; `pages/useRenderers.ts`). Nothing else
draws a tab (a page's slot shows only the pages mounted there). Everything oxplow
ships has `namespace: oxplow`, so its pages share the core page names
(`oxplow/<slug>`, `page=<slug>` in a URI; `page=oxplow/<slug>` names the
same page): an id one of them declares the others may not (the
descriptor registry's id check, `descriptor.collision`: the later in load
order loses it with a load error). View as lists the same daemon list. The tab body is `PageFileView`: its run's
params are the entry's URI (`pageRunParams`: the `?` params — a
renderer's `uri` and its resource's own — and the `#` params the page
declares as a filter, a selection or a view param; a param with no role is a
resource; `ridesView(role)` / `ParamRole::rides_view` is the one test),
so a view change is a new key and Back/Forward show each entry's run; the
host keeps the last run of the same page on screen, `data-stale`, until
the new key answers. A change the page makes goes back through the tab
(`pageViewChange`: a filter replaces the entry, a pick or
a switch's section pushes, another resource navigates —
`withRenderedParams` for a renderer, `withResourceParams` for a route);
`#node=<id>` is the host's `focus`; `#expand=<id>` is the section filling the tab (below). Outside a tab (`onChange` absent) the
run takes new params itself (`setParams`). `PageHost` takes a `PageKey`,
holds its run (`usePageRunWith` over `usePageRunsStore()`: the
`PageRunsContext`'s store, else the window's; `RunState` carries the
`runId`, `rerun` is Refresh) and draws the `tabs/Page.tsx` chrome:
the rail's groups, top to bottom: `PageRail` first (Filters, the `rail:` tree, Selection), then See also (the page's `see_also:` links, then one `View as <renderer title>` link per other renderer of the tab's URI, `RailSeeAlso`; the view links come from the same `openWithOf` list as the nav bar's View as and run the same pick, so the default renderer drops the key; none for a route or a single renderer; not in the ☰ See also submenu, View as is there); every group's body sits a little in from its heading, the same in each (`.ox-rail-group > :not(.ox-rail-group-head)`)
in the
rail (`pages/railGroups.tsx`), which `railHas` (`pages/railHas.ts`) decides
from the run: with nothing in it (no root switch, `filter` param other than
a switch's, or `selection` param,
`rail:` node, `see_also` link or another view of the item (a page that fills doesn't count them) or open save form; Contents is not in the rail) `rightRail` is undefined,
`Page` draws no Details card and the body takes the full width. On a
full-width page (the daemon's `Page.layout`, from the views or the page's
`width:`) the rail is not a column but a drawer over the body's right side
(`RailDrawer` in `tabs/Page.tsx`): a pinned panel, open until the nav bar's Details button
(`DetailsToggle`, drawn only when the rail has content, never greyed, badged with the
filters changed from their defaults and the rows picked (`railApplied` in
`pages/PageRail.tsx`)), its × or Escape closes it (no press-outside close). It stays
mounted while shut (`display: none`) so a half-typed rail field survives; whether it is open is page
memory (`usePageMemory("rail-open")`), and `PageHost` opens it when a Save as form is
drawn into the rail. The width is the daemon's one rule: `Page::layout_for` over
`Page::wide_by` (a grid, a one-component page, a wide or filling viz, a custom viz whose
component sizes `fill`, re-derived once sizes are known) and, in a run, a wide view
inside an embed (`PageRun::wide_by`); the window draws `layout` only. **Expand**: every titled section a reading-width page has more than one of
(`expandableSections`, `pages/pageExpand.ts`: not a full-width page, a tile, a hidden heading, a page that fills or is one
component) has an Expand button (`kit/Section.tsx`'s `expand`, drawn by `PageTree`'s `NodeView`).
The expanded node's id is the entry's view param `expand` (`#expand=<id>`, `PageFileView`; a link
opens a section expanded): expanding pushes an entry, so Back returns; Back to the page removes
`expand` from the entry now shown (a replace, never history Back, which would land on an older
entry and lose a pick or filter made meanwhile); a filter or pick set meanwhile keeps `expand`. Outside a tab it is local state. `PageTree` marks each node's frame `data-expand`
(`self`, `ancestor` for what holds it, `hidden` for the rest: `display: none`, never unmounted)
and draws the bar (`ExpandBar`, which owns Escape and the focus); `Page`'s `expanded` prop hides
the rail and Contents and drops the reading width. A name no
expandable section has shows the whole page. Contents is a menu button in the nav bar, before the title
(`ContentsMenu`, `viz/Contents.tsx`; `Page`'s `contents` prop), automatic only for a page that does not fill: two or more titled
sections (`CONTENTS_FROM`; a page with one gets none) or markdown that may
have headings. A `sections` viz's subsections are sections too (all of them
count), listed one level in under their parent, the first
`CONTENTS_SUBSECTIONS_MAX` (10) and then one "… N more" entry that scrolls to
the parent (the cap is per container: per group too, and `sections.group` /
`group_link` make group sections, three levels in Contents, `h2`/`h3`/`h4`;
a row without a group stays at the groups' level); `railHas` counts the same
sections, groups included. A section heading is never a
link: a thing with a page of its own (a `sections` row's `link`, a group's
`link`) gets the `OpenPageLink` arrow (`kit/OpenPageLink.tsx`, lucide
`SquareArrowRightEnter`, used for nothing else, "Open <heading>") right
after the heading text. A column's `format: items` draws a JSON array of
items (`ItemsCell`: a string or `{text, hint?, uri?}`) inline separated by
" · ", the hint a tooltip, the uri a link, in a detail, sections, table or
list; About this page in the ☰ (the tab's
modal, `components/TabModal.tsx`, titled About this page: the page's `description`, then `PageAbout`'s
facts — Id, Definition (a link: `runningUri` drawn as Definition with the
run's params), origin, what runs (no Title or Extension row: the nav bar
and Definition have them) and the tab's URI — and out
of date; the description is never drawn in the body); a renderer's backlinks and outbound links; the stream as
`VizStreamContext` (`viz/VizStream.ts`); its width: `PageHost` draws `Page.layout` (full when a view is wide: a grid, matrix, graph, walkthrough, spans, treemap, flame, code or board viz, or the page says `width: full`; `Viz::wide` in Rust is the one rule); and
the open page's detail `{ runId, focus: { node } }` for
`get_open_page`. A page node's link column's live origin
(`<page>#<node>`) runs the page and reads that node (`liveOriginRun`).
The chrome: the title is `tabLabel` over the run's params and `labelRow(run)`
(the first declared loader's first row), whole-page actions and Refresh
(`page.refresh`) are page actions, pressed through `useVizActions` with
a runner that calls `run_page_action` with no node, so a command that
asks is confirmed. **Copy** (standard, `page-copy`) puts the open run's
text on the clipboard (`page_text(runId)`, through `PageReads.text`);
Add to Context is the ☰'s own. After a press or a form submit on a run
ran, the window runs that run again (`PageRuns.refresh(runId)`, from
`useNodeActions` / `useNodeForms`): a command may change what no dataset
change announces (a keychain entry: a credential, an AI provider's key).
An embedded page's own whole-page actions are buttons above its tree
(`EmbeddedActions`, `viz-action-<id>`), pressed on the host's run naming
the embed's node; an `expand`ed row's page keeps its vizzes' buttons
(`partButtons`, buttons under the rows, closing the section) though it is drawn compact. A page a slot mounted is a
section titled by the mounted page's title. A `custom` viz shares the
host's view (`HostedViewContext` from `PageHost`: its filter and selection
params, `pageViewKeys`; a change is the rail's `onChange`), as a
replacement's shares its target's. `PageRail` lists the filter
params (`ParamList`; a change is `setParams`) and draws `run.rail`.
`PageTree` draws a `RunNode` tree (`compact` in a rail panel): a node
another extension's page stands in for (`replacedBy`) draws its embed in `Replaced`; stack → `Section`s, grid → `TileGrid`
at each child's `size`, switch → its one child (under a `Tabs` strip when it
is inside the body, not the page's view), viz → `VizView`
(`viz/VizView.tsx`, the one component that draws a viz) over
`nodeRunOf` (`viz/nodeRun.ts`, the server's `node_run`), embed → a
nested tree with ids `<embed>/<id>`, slot → its children, markdown → the
`Markdown` component, component → its extension's component in a frame
at its content's height (`pages/PageComponent.tsx` `ComponentNode`), a
node or loader error → an inline `ox-error`. A component is fed its
page's data over the bridge (protocol 12, `.context/extensions-components.md`
"Custom components": `pageData` — every loader's rows by name, the
params, its props — and an `update` naming the loaders that changed); a
`custom` viz is fed the same (`VizPages.componentData`), its own rows also
its `run`, and in a page replacement shares the view its target lists
(`HostedViewContext`). A page whose `view:` is one component node *is* the
component (`ComponentPage`, drawn by `PageHost` in place of the tree):
it fills the page, its `setTitle` / `setActions` are the tab's title and
nav-bar actions, the tab entry's whole `#` is its view, and what it hands
over with `showView` (an inline page's YAML) opens as a run of its own and
is drawn under it; its `rail:` is drawn
in the rail as any page's. Every node's root
has `data-node` and registers in a `NodeRegistry`; `useNodeFocus` lands
on `#node=<id>` (scroll, `data-focused` for 1.5 s; a shown view's run
never takes `node` as a param). Viz components press
their actions through `VizActionRunnerContext`
(`viz/vizActionRunner.ts`; outside a page run it refuses); `PageTree`
provides `useNodeActions(runId, nodePath)` per viz node. Forms go the same way: `FormViz` and `ActionForm`
start and submit through `FormSourceContext` (`viz/formSource.ts`;
outside a page run it refuses), which
`PageTree` sets per viz node to `useNodeForms(runId, nodePath)`
(`page_form`, `submit_page_form`, `page_action_form`; a form action's
submit is a press with its `input`); `PageHost` draws a whole-page form
action's `ActionForm` with no node. A form's draft is keyed by its node's
id, so a re-read of the run keeps it. What a viz reads of *other*
pages comes from `VizPagesContext` (`viz/vizPages.ts`, set per viz node
by `PageTree`): an `expand` column's row opens the page it names
(`<namespace>/<page>`, its first loader, or `<namespace>/<page>#<loader>`) as a run of
its own — the row's values it declares (`get_page`; the server refuses an
undeclared param), the named loader's viz node drawn compact — and a lazy
tree's open branch is a run of the node's own page with the lazy param
set to the branch's id (`pages/pageBranches.ts`, `usePageRunsFor`), whose
rows press on that run (`BranchRun.runner` / `forms`: the server only
takes a row its run holds). A filter's `options_from` is resolved by the daemon
(`pageOptionsSource` over `PageReads.options` → IPC `page_options`,
`OptionsSourceContext`): the rail sends the page, the param and the run's
values, and gets the query's (or the page's own loader's) `value` /
`label` / `group` rows, re-read when what they read changes. A live origin (Up and Down through a page node's link column,
`<page>#<node>`) holds the producing page's run (`LiveOriginResolver`
over the window's runs) and reads that node's rows (`liveOriginNodeRun`). Other pages are read through `PageReadsContext`
(`pages/pageReads.ts`), a test's fake in place of the daemon. New params keep the old run on screen
(`data-stale`), and Loading shows only after 150 ms without a run.

## Declared pages

Every page the desktop draws, lists or names is a page file
(`Extension.pageFiles`). A page file with no `for`
is a **route** (`oxplow:oxplow/page?page=<slug>` for oxplow's,
`page=<namespace>/<slug>` for any other's); one with `for` is a
**renderer** of a resource ("Renderers"). Its `label` is what its tab says
(`{{param.<name>}}` over what it shows, `{{row.<column>}}` over its first
loader's first row once it has run, filters `|short` and `|basename`;
none: the title); `icon`, `title`, launcher `category` (none: not in the launcher — a page only opened from elsewhere),
`keywords` and `badge` (the launcher's count, one `run_page` when the
launcher opens: `launcherCounts`, its `run.badge`). The launcher lists
the page files with a category (`launcherPages`, by
`pageFileUri`); a page whose view is a switch also lists each of its
other sections (`<page>: <section>` at `#<param>=<id>`).

`App.tsx` `renderTab` draws a route through `routeTab`: its page file in
`PageFileView`; `PartNotAPage` when the file is a part or a query (no tab
of its own: the tab says what it is and, for a part, the pages, panels and
slots that draw it — `hostsOf`, the daemon's `hosts_of`); `MissingPage` when no enabled extension has it, nothing
while the extensions load. The one built-in is `builtInPages.resource`
(`pages/builtInPages.tsx`), the fallback renderer; it is a
`(ctx) => WindowTab | null` over `{ ref, params, nav }`, `nav` the slot's
`SlotNav` (`pages/slotNav.ts`). A page whose `view:` is one component node
*is* that component (`ComponentPage`): a component may own its window
as its view params, written on every change (not its opening default) and followed on
Back/Forward; a frame's `setViewParams` reaches the tab as
`patchViewParams` (null drops a key). Icons and labels: `kindForTabId`
gives a route's page id (`tasks`, `gh/open-prs`) or a URI's resource as
its kind, which is also what visits and bookmarks record
(`recordedPageKind`), and `PageKindIcon` / `vizIcon` (`viz/vizIcons.tsx`) / `pageKindLabel`
resolve it to the page file's icon and title. A declared page that names
no icon draws `DEFAULT_PAGE_ICON` (`AppWindow`). A kind nothing knows (a
page an extension no longer declares, still in visits and bookmarks)
draws `MISSING_PAGE_ICON` (`SquareDashed`: `pageKindIconOrDefault` in
`PageKindIcon`, `cellIcon` in a column that links to a page), so it
never shows without an icon and still reads as gone.

oxplow's pages (`extensions/oxplow-foundation/pages/*.yaml`; a view is a
`stack` of nodes drawn as sections unless noted; every section has a
`title` (the page loader refuses one without, naming the node), a
`description` is the ⓘ after the heading (the kit `Section`'s `help`: the
sentence is its hover and accessible name, and the page text prints it
under the heading; the Alerts sections each carry one), and
`hide_title: true` keeps its heading out of sight — a `Section` whose
heading is visually hidden (`ox-sr-only`) for Contents, screen readers and
the agent text — while a hidden-title section that draws nothing takes no
space and a filling one (the terminal) takes the page's height with no
margin; an embed or a slot takes its title from the page it shows):

- **Renderers.** `knowledge-page` (`for: oxplow/knowledge`, default, tab label
  the page's title, ): a `markdown` viz over
  `v_oxplow_knowledge_page`, a `detail` of last edit and freshness, a `table`
  of the cited files with Mark verified, and a `sections` slot a store mounts
  its Edit part into. `editor` (`for: oxplow/file`, `accepts: { rev: absent, filesystem: absent }`,
  default, label `{{param.path|basename}}`): an `editor`
  viz of the working file, `#lines=` landed on — the editor edits only
  the local working tree, so a URI naming a revision or a filesystem
  never routes to it
  (`.context/editor-and-monaco.md` "The editor viz"). `file-viewer`
  (`for: oxplow/file`, no `accepts`, so it is offered for every file URI
  and View as lists it beside the Editor on a local file; params `uri`,
  `path`, `filesystem`, `rev`, `lines`): a `code` viz of
  the file on that filesystem at that revision, `#lines=` marked, a
  binary or over-5-MiB file shown as a placeholder. Its label is computed
  in its loader's `suffix` column, `{{param.path|basename}}{{row.suffix}}`:
  nothing for the working tree, ` (<rev>)` for a local revision, ` (<filesystem>
  <rev>)` for another filesystem (a hash cut to 7). `fsRevLabel` in
  `filesystem.ts` is the desktop's own twin for the `code` viz's header. `directory` (`for: oxplow/dir`, default,
  label `{{param.path|basename}}`; params `uri`, `path`, `filesystem`, `rev`, `stream_id`,
  filters `scope` and `compare`, view `folder`): a lazy `tree` viz of a
  folder of any filesystem at any revision (`v_file WHERE filesystem =
  :filesystem AND rev = :rev AND parent = :path`; the defaults are
  `oxplow:local` and `''`, the files now), folders first. A folder opens in
  place (the `folder` param is the lazy branch's); a file row links to its
  `uri`, which carries the filesystem and rev, so an extension's filesystem
  gets the same tree. Show (`scope`: changed files nested in their folders)
  and Compare with (`compare`: files open a git diff) read git (`v_change`,
  `v_change_file`), so they apply only at `oxplow:local` with an empty `rev`;
  elsewhere the loader ignores them (`row.is_local`) and their choice queries
  (`files-scopes`, `files-refs`, which take `filesystem` and `rev`) offer
  only "all files" and "no comparison". Row actions: New File, New
  Directory, Rename, Delete, Add to .gitignore, Rollback, Add, Mark as
  Generated and Show History are `when:` the row is local (`can_write`,
  `is_local_file`...), so a read-only filesystem gets only Open Folder and
  Find Usages. `files` (launcher, Code) is a stand-in: its view is an `embed`
  of `directory` at `oxplow:local`, path `''`, with the same two filters
  declared so the launcher page's rail draws them (a resource page cannot
  be listed in the launcher). `commit` (`for: oxplow/commit`,
  default, label `{{param.sha|short}}`): a row from `v_change WHERE kind =
  'commit' AND target = :sha` feeds a `detail` over `v_commit` (Cherry-pick
  and Revert through `oxplow.git.cherry_pick` / `revert`) and a `tree` over
  `v_commit_file` with status icons linking each file's diff, then the
  `sections` slot; any sha git knows reads. `diff-view` (the Changes page;
  `for` `oxplow/snapshot`, `oxplow/request` and `oxplow/turn`, default;
  params `uri`, `start`, `end`, `stream_id`; each of `start` / `end` is
  `''`, `none`, `working`, `snap:<id>` or `git:<rev>`; a picked point is a
  pushed view change): an `embed` naming the change's owner when it has one, a `detail` of
  the range, the description, a `list`
  of concurrent work, a `tree` of files and a `table` of extensions,
  then the `sections` slot. `request-summary` (no `for:`; param
  `request`, `req3`; the agent's `oxplow_request_summary`) is a request at
  a glance: a `detail` over `v_request` (its Changes row a `request`
  link), its timeline (the part `request-timeline`: a `spans` viz of its
  turns with their tool calls, its subagents with theirs, the top-level
  `v_contribution_run`s its turns set off and its `v_test_run`s, a call
  with no `started_at` a moment at `at`), where its time went (the part
  `request-time`: a `flame` of its turns by how long each took, its calls
  and subagents under them), then tables of its tasks (`v_oxplow_request_link`, the strongest basis
  per task), its files (`v_turn_file` claimed or sole, through
  `v_agent_turn.request_id`), its runs (`v_request_observation`), its
  metric changes (`v_request_metric_delta`, `changed = 1`) and its commits
  (`v_commit_request`).
  `task` (`for: oxplow/task`) has the `task.detail` and
  `task.detail.state` replaceables and a `sections` slot.
  `agent-session` (`for: oxplow/agent_session`, pinned) is a `terminal`
  viz. `resource` is the built-in
  fallback, not a page file.
- **Routes with a diff or code viz.** `diff` (params `path`, `left`,
  `right`, `label`, `base`, view `lines`; label `{{param.path}}
  ({{param.label}})`; `diffRef` always sets `label`, "diff" by default):
  a `file-header` slot, then a `diff` viz of one file between two
  revisions filling the page. A diff of literal text (Compare with
  Clipboard) keeps its sides in the entry's history state, which
  `DiffViz` reads. `duplicate-block` (params `left`, `left_lines`,
  `left_at`, `right`, `right_lines`, `right_at`; label `{{param.left}} ↔
  {{param.right}}`): a `code` viz of two rows with `sync: true`, the
  ranges marked.
- **Lists and boards.** oxplow-bundled's `tasks` (view params `show`,
  `priority`, `q`; `thread_id`, `stream_id`): a custom page, its `board`
  component node (the `task.board` replaceable) drawing its own
  toolbar, a column per stage of the list (but backlog and canceled) and each
  card's menu; no rail. `task-list` (every item, whoever it's assigned to,
  each row naming its assignee; filters `state`, one of the list's stages,
  `todo` (its first to-do stage) by default, `priority`, `q`): its `rail:` a quick add (the `oxplow/task.new` point's node, drawn at the rail's bottom: the store's own form), its view a
  `list` (the `task.list` replaceable; drag to reorder or nest; marked rows
  get bulk Mark (a select of the stages), priority, Assign to (the threads
  and You), Unassign and Delete) and New Task… in the nav bar. Both read
  bundled's `task-rows` query and its stages from `task-stages`. `alerts`: `approvals`, `hints`,
  `operations` (with an `expand` into `alerts-operation`) and `extensions`
  nodes, with `embed`s of `alerts-deliveries` and `alerts-reactions`.
  `git-history` (params `stream_id`, `q`, `author`, `branch`, `head_sha`,
  `reveal_sha`, `limit`): a `table` with a `lanes` column while no filter is
  set, a `table` of the matches while one is. `local-history` (params `stream_id`, `mode` `recent` |
  `by-commit`, and `all`, which lifts the caps — the rail's, so no "View
  all" step to go Back from): two `table`s. `uncommitted-changes` (param
  `stream_id`; the working change, `kind = 'working' AND target = ''`):
  a commit `form` over `oxplow.vcs.commit` and a `tree` over
  `v_change_file`, then its `sections` slot. `problems` (`stream_id`,
  `severity`), `symbols` (`stream_id`, `path`, `filter`), `closed-threads`,
  `go-to`, `dashboards`, `hook-events`, `catalog` (foundation's);
  oxplow-bundled adds `wiki-index` and `wiki-freshness` (`slug`).
- **Forms and settings.** `new-stream` (a `switch` on `tab` inside its
  body, so tabs: New Branch, a create form of a branch name and a start
  point offered from branches, remote branches and tags, the stream named
  for the branch (`submit: Create Stream`); From Worktree, the working copies no
  stream uses; From Branch, the branches a stream can start on — local ones no
  stream has out, remote ones with no local copy as `origin/<name>`. Both
  are `single_line` tables with each one's last commit, and a click on a
  row is its `primary` form action, Create Stream…, its pick fixed and the
  stream's name starting as the branch's or folder's), bundled's `new-task`,
  `stream-settings` (param `stream`) and `thread-settings` (param
  `thread`; label `{{row.title}} settings`): a hint, the open sessions and
  the prompt as an edit `form` over `v_stream` / `v_thread` with
  `oxplow.*.set_prompt`. `settings`: a `switch` on the `area` param
  (`overview`, `agents`, `lsp`, `extensions`, `data`, `integrations`,
  `ai`) with the overview's `q` search; `#section=<id>` lands inside an
  area; each area is a stack of nodes drawn with the kit `Section`.
- **Component and terminal pages.** `terminal` (a `terminal` viz over
  `v_terminal`, the picked one the `terminal` selection, `new` / `rename`
  / `close` actions over `oxplow.terminal.*`; `terminal.md` "The terminal
  viz and its host").

New Session (the `new-session` page) has two nodes, `start` and
`earlier`, then a `sections` slot. **Start a new session** is a form over
`oxplow.agent_session.open`: the person chooses a registered, enabled
harness from `v_agent_harness`; there is no implicit default.
**Earlier sessions** is a table (a `q` search in the rail; ↑/↓/Enter on the focused table; a row's
Reopen/Resume action, `then: replace`, or its link to a session already
open here — `terminal.md` "Earlier sessions"). A diff's `revealLine` is not in its
id, so re-clicking reuses the tab.

## Left-nav panels (P6.G1)

The rail's sections are **panels** (`components/Panels/panelLayout.ts`):
every enabled extension's `panels:` — core has none of its own since Go
To moved into `oxplow-bundled`; with it disabled the rail is
the search box alone
(`ext:<namespace>/<id>`, rendered by `ExtensionPanelSection`). Every
panel's parts (`body`, `collapsed`, `badge`, `count`) are pages:
`useExtensionPanelRuns` holds one open page run per part (params its
scope's, the body's and the collapsed page's with the viewer's picks,
the header's toggles), the body and collapsed
pages drawn compact by `PageTree`, the header count the count page's
`badge` (else its first loader's rows) or the badge page's alert count
while it fires (else its `badge`), and the badge page's alert an Alerts
row whose Review opens that page (`PanelAlert.open`, a URI); the header
ends with the open-page arrow every heading uses (`OpenPageLink`), to the
panel's `open` page, else its body page (`panelOpenRef`).
A compact viz keeps its `group` headings and group actions; its rows
offer Add to Context on right-click, as every page row does. Every
disclosure (a row's `expand`, a group's fold, a tree's branch, a hunk, a
collapsible section's toggle) draws the one `DisclosureGlyph`
(`kit/Disclosure.tsx`, a 16px chevron), and a cell's expand glyph leads
its first line with the text wrapping beside it, never under it.
The rail's panels are extensions' (`go-to`, `uncommitted` and `waiting` are foundation's;
`work` is bundled's): pages over the existing views and commands. One owner
holds every panel's runs — `PanelRunsProvider`
(`components/Panels/PanelRunsContext.tsx`, around the app),
read by the rail, the status bar's bell and the Alerts page — through
`components/Panels/usePanelRuns.ts` → `useExtensionPanelRuns`: it opens each
part through `open_panel_part`, and the daemon binds the scope's id from the
stream and thread it shows (`pages/panels.rs`), and each part's run says
what it gives the panel (`PartView`: the header's count, the toggles); it opens new runs when either changes (the daemon re-runs them when
a read changes), and hands each section its runs. The firing badges come from the same runs
(`panelAlerts`), so a badge never runs twice. What needs the person —
proposals, failed operations, undelivered events — isn't a rail panel: it's
the status bar's bell and the Alerts page (see usability.md); a firing badge
shows in its panel and a toast, not on the page. A
layout stored before a core panel existed gets it appended at the bottom.
The set of extension panels (like extension pages and slot mounts)
reloads on `rerun.extensionsChanged`: a deployment changed (`oxplow.extension.deploy`, `rollback`, `enable`,
`disable`), or the config did — enabling or disabling
an extension is a `configChanged`, so its panel appears or leaves at once.

The person's layout — order and group (drag the ⠿ handle), collapsed (the
chevron), hidden (right-click a header → Hide Panel, or drop it on Remove;
View ▸ Sidebar Panels brings one back) — is in the local table `panel_layout` (never the repo;
data-model.md): three lists, the selected thread's, its stream's and the
project's, and the rail draws them in that order, top to bottom. Each
panel is in one of them for a viewer; a drop beside a panel puts it in
that panel's group (`movePanelBeside`), and `movePanelToGroup` puts it at
a group's end. A new thread or stream has no list of its own: it shows
the project's.

**The groups show only while a panel is dragged**: a divider above each
group the viewer has ("This thread", "This stream", "This project",
`rail-group-divider-<group>`; no thread, no thread divider), each a drop
target that moves the panel to that group's end, and a **Remove from the
rail** zone at the bottom (`rail-remove-zone`, `hidePanel`); both
highlight while a drag is over them and go when it ends. A drag held near the rail's top or bottom edge (48 px, or just past it)
scrolls the rail, faster closer to the edge (`RailHud/dragAutoScroll.ts`
`useDragAutoScroll`), so a group or the Remove zone out of view can be
reached. At rest a thread's
or stream's panel says so with a small icon after its title (a speech
bubble or layers, hover "Only in this thread" / "Only in this stream",
`rail-section-shown-in-<id>`); a project's says nothing. A header's
right-click menu has **Show in ▸** This thread / This stream / This
project (the current one checked; `movePanelToGroup`), then Hide Panel.
**View ▸ Sidebar Panels** (`menuBar.ts` `viewMenu`, the OS's menu bar and the
in-window one) lists every rail panel: the shown ones checked in rail
order, each group's under its heading (a disabled line, "This thread" /
"This stream" / "This project", `view.rail.heading:<group>`; a group with
no panels has none), then a separator and the rest by title
(`railPanelItems`); picking one hides it, or
shows it at the end of the project's group. `RailMenuFeed`
(`components/Panels/RailMenuFeed.tsx`) hands the list up to `App`, and a
right-click on the rail's own space (`rail-panels`, not a panel) opens the
same list. A checked item is the native menu's check item
(`CheckMenuItemBuilder` in `oxplow-tauri-ipc` `menu.rs`), and
`menuItemById` finds an item in a submenu, so the native click runs it.

`PanelLayoutProvider` (`components/Panels/PanelLayoutContext.tsx`,
inside `PanelRunsProvider`) owns the viewer's layout for the rail; it reads
and writes it through the UI RPCs `get_panel_layout` / `set_panel_layout`
with the selected stream and thread, and a new viewer is a new
`layoutSync`. `resolveLayout` reconciles it with the panels available
now: each list's stored order, ids that are gone dropped, a panel no list
names appended expanded to the project's, and a panel the project's list
has hidden (hidden, or placed on another thread or stream) hidden. The old `oxplow.rail.*`
localStorage order and expanded keys are gone. The stored layout loads
after the first render: an edit made before it arrives (a chevron, a
drag) shows at once and is queued, then replayed on the loaded layout and
saved — nothing is written over a layout not read yet, and a late load
never undoes an edit. So every edit means the same on any base:
absolute (`setCollapsed(panel, collapsed)`, not a toggle) or relative to
a panel (`movePanelBeside(panel, target, side)`, not an index). One
`layoutSync` (`panelLayout.ts`) owns the round trip: a **failed
load** is reported and shows the defaults, but saves nothing over the
layout it couldn't read — the next edit loads again and is replayed on
what it finds; saves go **one at a time, the latest last**; and an edit
**keeps the placement of a panel not available yet** (an extension's,
before extensions load) where it is: every edit changes the stored lists
in place.

## Page archetypes and the kit

Core owns the look; a page, core or extension, fits one of three shapes
and draws it with the **component kit** (`apps/desktop/src/kit/`, one
export point `kit/index.ts`). The kit's parts render the classes of one
stylesheet, `crates/oxplow-app/assets/component/oxplow-kit.css`, which the app
imports (`main.tsx`) and custom components link, so a core page, a page
file and a sandboxed component look alike. A page composes the kit; a new local
section, table, filter list or "Loading…" line is a review finding.
Settings, Stream and Thread settings, Alerts, Go To and the knowledge page list
draw their parts with the kit `Section` (no local copies): a page's action
is a `PageAction` on its section (Alerts' "Clear failed operations" is
`action-clear-ops`), and the Settings index scrolls to a section by its
`data-section` id.
Core tables are `DataTable` too (AI usage, Data entities, the Metrics list
and a metric's recordings, a dataset's documented columns). A row built in a
loop that opens a page takes its click from `routeDispatch(ref, ctxNav,
options)` + `routeHandlers(dispatch)` (`tabs/RouteLink.tsx`, the same
dispatch `useRouteDispatch` memoizes), not a hook per row.
Every list driven by ↑/↓/Enter/Escape uses `useListNav` (usability.md
"Keyboard"): the conversation picker, the dashboard's metric picker, the
Plan keyboard value picker and the launcher. The launcher adds Tab (next
section), Home and End to it and leaves out the pointer-moves-the-cursor
part (it scrolls the cursor's row into view, which a hovering pointer would
fight). The New Session page's earlier-sessions list is the one remaining
copy.
A time said as "how long ago" is `formatRelative` (`components/format.ts`;
`formatRelativeSeconds` for a unix time): the launcher, the knowledge page list and the task panel use it, not their own copies.

| Archetype | When | Core form | Extension form |
|---|---|---|---|
| **Document** (the default) | reading, picking, small forms, lists | `PageHost` / `PageTree`: a reading column (the title is the nav bar's), then a `stack`'s children as `Section`s (a heading over a rule, no boxes) | `view: { stack: [...] }` |
| **Dashboard** | many numbers and charts at a glance | `TileGrid` / `TileSlot` / `Tile` at full width | `view: { grid: [...] }` (a page in `category: Dashboards`: `DashboardGrid`) |
| **Board** | cards by group, dragged across columns | (none) | `viz: board` + `group: { by, values }` and a `drag: true` action |
| **Document with an edited body** | a knowledge page, a task's body: markdown read and written, with the nav bar's Contents menu | the `Markdown` component (`.context/markdown.md`) | `viz: markdown` + `markdown: { text }` and an `edit: true` action (its Save) |
| **Reader** | one file, two files side by side, or one diff, at the page's whole size | `Page` with `fill` (the body stretches to the page's height) | `viz: code` / `viz: diff` |
| **Custom** | what the kit can't express: editors, terminals, boards, git flows | a React page on `Page`, using kit parts where they fit | `viz: custom` (the sandboxed component), or a page whose `view:` is one `component` node (`PageComponent`) |

A cell's match is drawn with the kit class `.ox-mark` (a column's
`highlight`; `VizConfig` in `crates/oxplow-app/src/pages/spec.rs`).

The kit: `Section` (`id`, `title`, `description`, `actions`, `collapsible` / `defaultCollapsed` — a toggle in the heading, remembered per page, see usability.md "Collapsible page sections" — `source` —
the extension that added it), `DataTable` (a table's first column names the row, so its words never
break inside while the other columns' long words break anywhere; fixed `<col>` widths,
`numeric` and `truncate` columns, groups, per-row props — the `table`
viz draws through it), `Toolbar` (a core list's filter and actions; a
page file has none; `useSearchFilter(key, …)` builds its `filter` on the `key` view
param) with `useListNav`
(the one ↑/↓/Enter/Escape contract, usability.md "Keyboard"; a list that
holds focus itself spreads its `keyProps`), `Stat` (a figure; `big` when
it is its place's whole — the `number` viz), `Facts` (labels beside
values — the `detail` viz, a metric's definition; in the `detail` viz an
empty value reads "(none)" and never links: a word, not a dash beside its
label),
`TileGrid` / `TileSlot` / `Tile`, `Loading`, `ActionButtons`, and
`EmptyState` (re-exported; it lives beside the agent prompts it offers).
Lengths come from the spacing and radius tokens (theming.md).

**Extensions add to a page through its `slot` nodes** (a `slot` node named
`sections` in the foundation's `changes` page is
`oxplow/changes.sections`; the id is `<namespace>/<page>.<name>`).
An extension lists `ui.mounts: [{ page, at, position }]` in its manifest. It
mounts one of its own pages there, placed (`position`) at the start, the end, or beside
a node by its stable id. A mount whose host slot is missing is a load
warning. extensions-slots.md "Slots".

## Body layouts

`<Page>` takes two independent props: `width?: "full" | "reading"`
(default `"full"`) and `rightRail?: ReactNode`. The tab-level chrome
(nav bar, header, legacy backlinks footer) is the same either way — only
the body region differs.

- **Full, no rail** — the body region is `flex: 1; overflow: auto` with
  no width cap and no padding; children own their own padding. Lists,
  history tables, the agent terminal, file/diff editors, dashboards and
  anything that wants every available pixel.
- **Reading** — a padded (`24px`) body whose center column carries the
  `.oxplow-reading-column` class (defined in `index.html`), which owns the
  measure: `max-width: 78ch; margin-inline: auto`. The layout owns the
  width so **children just fill it and don't manage their own** — that
  class also cancels the per-leaf self-cap on `.oxplow-md` /
  `.oxplow-rt-field` (which otherwise self-center at `78ch` for
  unbounded contexts), so the title, description, and activity share one
  left edge and width. Reuse `.oxplow-reading-column` for any bounded
  reading area.
- **The rail** is the page's control panel (params, filters, collapse
  controls, a contents list): a `320px` sticky column beside a body of
  **either** width (the body is padded then), titled by `rightRailTitle`
  ("Details" by default). A long rail scrolls within the height the body
  shows (`RailBody` measures its scroll body — never `100vh`, which counts
  the app's chrome above the page), under an opaque sticky title band
  (`--surface-chrome`). A page's rail is `PageRail` — Filters, its
  `rail:` tree, Selection, built from `RailGroup` and `ParamList`
  (usability.md "A page's controls are in its rail").
  It is orthogonal to the archetype — a dashboard may have one for its
  filters, Git History's holds its find, author and branch.

The rail is **purely responsive — no user toggle**. A `ResizeObserver`
on the body watches its width; below `960px` the same panel moves to the
top of the center column (`RailBody`). A page with no rail content for
some condition passes `rightRail={undefined}`.

**Which width:** detail pages (single record — knowledge page, task, …) and
Document pages use `width="reading"`; lists, dashboards and editors stay
full.

## The nav bar is core's

The bar above every page (`tabs/PageNavBar.tsx`) is laid out and drawn
only by core. Left to right: back/forward, the list stepper (↑ ↓ "N of
M"), the title, then the bookmark star, the page's
**primary and prominent actions** as buttons, and one **☰ menu**
(`tabs/PageMenu.tsx`, `page-nav-menu`) holding everything else the page
can be acted on with — so the bar shows how a page is navigated, and what
it is acted on with is in one place. The ☰'s order is fixed
(`tabs/pageMenuItems.ts`), sections split by separators, an empty one left
out and the ☰ itself hidden when it would be empty:

1. **oxplow's own, always first and in their own order**, so they sit in
   the same spot on every page: **Add to Context** (the page's ref and title go in the selected
   thread's basket; `menu-item-page-add-to-context`), then the page's
   `standard` actions (a page's Refresh when it declares `refresh: true`,
   Copy);
2. **the page's and its extensions' own, sorted by label** (case and
   accents aside): each other action (`menu-item-action-<id>`; a busy one
   says `label…` and is greyed), each command about the page's resource
   that applies to it now (`menu-item-ref-command-<id>`, at the top
   level: its `ui.group` is the palette's heading and a row menu's
   submenu, not one here; one whose `ui.about_when` the page's row fails
   is not listed — the menu asks the daemon, `ref_commands`, as it opens),
   and each submenu by its name (`menu-item-page-submenu-<name>`) that
   an action's explicit `submenu` makes, holding those actions sorted;
3. **View as** (when two or more pages render the URI; the same list the
   bar's modes control swaps in one click);

A right-click on the page's body opens no menu of the page's: this ☰
and each row's menu (its right-click, a table row's ☰) hold everything
(usability.md "Per-row actions"). Selected text keeps its own right-click
menu (Add Selection to Context).
4. **Backlinks (N)…**, **Outbound (N)…** and **Pin to Dashboard…**, which
   open their panel under the ☰ (`page-nav-backlinks-popover`,
   `page-nav-outbound-popover`, `page-pin-menu`) rather than a submenu.

The tab strip right-click menu manages tabs. It closes tabs and, on
tablet, moves them or shows them beside the active tab. Page and
resource operations live in the nav bar.

An item may draw an icon (`MenuItem.icon`, a name in `src/icons.ts`'s
`ICONS`) before its label; a bar button with one (`PageAction.icon`) is
the icon alone, its label the hover (`title`) and its accessible name.

A page says **what** goes in the bar, as data:

- `title` / `usePageTitle`, `chips: PageChip[]` (a chip with `onClick`
  is pressable — a knowledge page's freshness opens its report);
- `actions: PageAction[]` (`kit/actions.ts`: `id`, `label`, `run`,
  `primary`, `prominent`, `standard`, `submenu`, `icon`, `disabled`,
  `busy`, `title`). In the bar a
  `primary` or `prominent` action is a button (`ActionButtons`, test id
  `action-<id>`) and the rest are ☰ items; a page that shows no bar draws
  them all in its header, never in the rail. A page's own action
  is `prominent`, in a `submenu` or drawn with an `icon` when its page file
  says so, a custom component's when its `setActions` does; only oxplow
  marks an action `standard`;
  a page action may `open: <column>` instead of running a command: pressing
  it opens the URI that column of the page's row holds (the Text view's
  Open current version, offered `when: current_uri`, a local file at a past
  revision); `PageTree` also tells a viz it is the page (`isPage`: the root
  of the run's own tree, full size) so a viz that links to its own resource
  (the code viz's Open file) hides that link there;
- `pin: { tile, onOpenPage }`: what the page would add to a dashboard —
  the ☰'s Pin to Dashboard… (`menu-item-page-pin`). A page file pins as an
  `embed` node of itself (`PagePin`, `pages/PagePinMenu.tsx`): the menu lists
  the writable pages in the Dashboards category (`v_page`) and adds the
  embed to the one picked, through `dashboardEdits.ts` and `write_page`
  ("Writing a page"). "New dashboard…" runs
  `oxplow.extension.new_dashboard` with the embed as its one tile.

**A pinned tab has no history:** it leads the strip and is always itself,
so its bar leaves out back and forward (`PageNavigation.pinned`, set from
the tab's `pinned` in `App.tsx`; `PageNavBar history={false}`). Today only
an agent session's tab is pinned.

## Rail HUD contract

The rail is **read-only with respect to tabs** — it never auto-opens a tab.
Every rail click goes through a single `onOpenPage(ref: TabRef)` callback
that the host wires to its own routing. Sections are a flat stack (no
zone grouping); each appears only when it has content:

1. **Search trigger** — opens the launcher (`QuickOpenOverlay`), the
   single discovery surface. Always visible.
2. **Work** — an `oxplow-bundled` panel, thread-scoped, over
   its dataset `thread_tasks` (one row per line, per thread), which reads the
   task model (`v_oxplow_task`): whichever store holds the tasks, nothing
   with none. Its header opens the `work` page, the same list in a tab,
   every row. The body part `work-panel` groups the lines (`group`): "In
   progress" (the thread's in-progress tasks: each epic's header followed
   by its open children — done and canceled ones are left out; a child in
   progress on another thread is shown, not active — then the stand-alone
   tasks; an epic the thread has in progress itself is a header too, and
   active; each task says what the thread's
   latest request is doing now), "Up next" (the ready and blocked tasks
   assigned to the thread, in its queue's order) and "Finished" (the last
   20 done tasks the thread worked, `v_oxplow_request_link` basis assigned or
   transition, and knowledge pages it touched, newest first; `oxplow.tasks.clear_finished` records an
   event and the `finished_cleared` dataset hides what finished before
   it, though the panel has no button for it). The headings have no
   arrow and no buttons. In the rail, In progress shows whole and Ready
   and Finished two rows each (`group.compact`), each with "+N more",
   which grows the panel; grown, ten each (`group.grown`), and "+N more"
   opens the Work board, as the header does. Status and kind show as row icons. Collapsed, the
   `work-line` part: the active item (with its epic), else the last
   finished. The header has no count. Rows link (Cmd-click opens a new
   tab) and offer Add to Context on right-click.
3. **Git** — an `oxplow-foundation` panel, stream-scoped, its header
   opening Git Status. Its header toggle (`show`, declared by every part)
   picks one of three views. **Uncommitted and untracked** / **Uncommitted**:
   the working change's stage-one file list (`v_change_file` /
   `v_change.conflicted` / `in_progress`, kept current by `change.analyze`
   on every move — the app no longer polls git for it), read through
   foundation's `worktree-files` query, which the Uncommitted page and
   Directory read too: a path tree (`tree: { path, status }`), each file
   linking to itself with its coloured mark at the row's end (A M D U),
   each folder the marks under it, a chain of lone folders one row.
   **Overview**: the changes in one line (the collapsed line's, with the
   untracked files: `4A 5M · +179 −175 · 2U`), then
   foundation's `git-branch` part, the one Git Status shows: a line for
   the upstream (`Remote  origin/main ↑5 ↓0`, or "Not pushed yet" / "No
   remote"; Push, Pull, Fetch on it once it has an upstream, Publish
   before) and, on a worktree, one for
   the default branch it is a worktree of (`Worktree of  main ↑1 ↓1`;
   Merge out, Merge in, Rebase on it). The panel passes `with_branch: '0'`,
   so the part leaves out the branch's name, and `publish_worktree: '0'`,
   so a worktree not pushed yet offers no Publish there (Git Status does). The body draws its buttons;
   the collapsed line draws none. Body `git` and collapsed `git-line` are
   each a `switch` on `show`. Collapsed: `3A 2M 1D · +10 −4` as coloured
   marks, and a merge or rebase or conflicts as a red line, opening the
   Uncommitted page; in the Overview, only the branch's ↑/↓ (`origin/main
   ↑5 ↓0`, "worktree of main ↑1 ↓1"), plain text. The count (`git-count`)
   is the uncommitted files the toggle shows (the Overview counts the
   untracked ones).
4. **Go To** — an `oxplow-foundation` panel (`oxplow/go-to`, beside its `go-to` page):
   the thread-scoped body page `go-to-panel` shows one kind at a time,
   picked by the header's icons (the page's `mode` choice param): the
   bookmarks the thread sees (the `thread-bookmarks` query), its 20 most
   recent pages, or its 20 most visited over 30 days with their counts,
   from `v_page_visit` (foundation's `thread-go-to` query, `limit` 20),
   each row with its page's icon. Past 8 rows its "+N more" grows the panel
   to the whole rail. Collapsed, `go-to-icons` shows the first 6 of the same
   kind as icons (`limit: '6'`). The macOS Go menu reads the body's rows.
   There is **no "Pages"
   section**: the launcher is the one discovery surface for all pages,
   and users pin what they want always-visible by starring (the ☆ on each
   page's nav bar, scoped thread / stream / project).
   The launcher's page list is the declared pages with a `category`
   (`launcherPages`; Work / Code / Git / Activity / Knowledge / Data /
   System) plus the Settings areas, so the launcher empty state reads
   like a start menu. The ↗ opens the **Go To** page
   (`goToRef()`, the `go-to` page) for the full hub + bookmark management.
   With a query, pages rank by `pageRank`: every token starting
   a word of the title, then the title as a subsequence, then the id, then
   the `keywords` — where each token must start a word, since a page's
   keywords can hold its whole description and a short subsequence ("todo")
   is in almost any description.

**A panel grows to the whole rail.** A panel's body shows 8 rows per viz;
past them its "+N more" (`viz-more`) is a button that fills the rail with
that panel (`RailHud` `filled`): the other panels are hidden (`display:
none`, still mounted, still in the layout), the body shows every row
(`PageTree` `uncapped`) and scrolls (`overflow-y: auto`). Its header has
no drag handle, and its chevron is the shrink icon ("Shrink"); it and Escape (the card takes focus,
the rail's `keydown` hears it) put the rail back, with its order and
collapsed panels as they were. A panel whose rows fit has no "+N more", so
nothing grows it. A list that caps its groups (`group.compact` /
`group.grown`) has a "+N more" per capped group instead of one for the
list: in the rail it grows the panel, grown it opens the panel's page
(`open`, else its body): "+N more" always asks for the next size up. It
is the window's state only, never `panel_layout`; one
panel at a time. The change runs as a view transition
(`document.startViewTransition`) where the webview has it, at once
elsewhere. Each section carries its own `view-transition-name` only while
the transition runs (`morphing`): a name makes the section the box its
`position: fixed` descendants place against, so at rest a row's
right-click menu would be clipped by the rail.

## The dock

The dock is the row of panel icons justified to the right of the bottom
bar, as a tray's; the background-task indicator sits at the left. An icon
opens its panel above the bar, headed by that icon and its title; a press
outside the dock, Escape, _ (hide: the panel stays docked in the bar) or the icon again closes it. The Alerts bell
is the Alerts panel's icon.

- **Code:** `apps/desktop/src/components/Dock/`. `Dock.tsx` is the bottom
  row plus the panel. `DockBar.tsx` draws the icons. `DockPanel.tsx` draws
  the open panel. `dockStore.ts` holds the state. `dockPanels.tsx` holds
  the registry.
- **Store:** `{ open: id | null }`. At most one panel is open.
  `toggle`, `open` and `close` change it. The height is an app preference
  (`useDockHeight`, key `dockHeight`), so each device has its own. It is
  clamped to 160px or more. The panel also keeps it within the column height
  minus 80px.
- **Registry:** a `DockPanelDef` is `{ id, title, icon, useBadge, Body, Header?, Collapsed?, page? }`.
  `icon` is a name from `ICONS`. `useBadge` is a hook that returns a count
  and an optional `danger` tone, or null; the bar draws it as a count pill
  on the icon's top-right corner, overlapping it and ringed in the bar's
  color (Context's counts what the thread's next prompt sends). `Body` is mounted only while the
  panel is open. `page` is the page the panel's things are on (Alerts,
  Context, an extension panel's `open` else its body page): the header
  draws the open arrow (`OpenPageLink`, "Open <title> page") after the
  title, as a section heading does, and no body draws its own link. Core panels call `registerDockPanel`. Their order is
  `CORE_ORDER` (alerts, the leftmost icon, then context). Extension panels with
  `dock: true` follow, sorted by title. Their body is the panel's `body`
  page and their badge is its `badge` or `count` page. `useDockPanels()` returns the whole list.
  An extension panel draws its parts as a rail panel does, from the one
  `Panels/PanelParts.tsx` (`PanelBody`, `PanelCollapsed`, `PanelChoiceToggle`;
  the rail and the dock pass a `testIdPrefix`, `rail-panel` or `dock-panel`).
  Its `Header` holds the body's choice toggles (`dock-panel-choice-<name>-<value>`
  in the open panel's header). Its `Collapsed` is the collapsed page, drawn in
  the bar beside the icon while the panel is closed (`dock-panel-collapsed`)
  and gone while it is open. The badge on the icon is the count: a firing
  badge page's alert count, else the count page's number. A body's "+N more"
  opens the panel's page.
- **Layout:** the panel is absolute and anchored above the bar, inside the
  center column. The page does not reflow. Undo toasts sit above an open
  panel. It is a popover, so it wears the elevated tier
  (`--surface-elevated`), a strong top edge and a deep shadow: it stands
  off a page of any darkness, a terminal's black included. A panel's actions sit on its toolbar (`Dock/DockToolbar.tsx`:
  `DockToolbar`, the page nav bar's tint under the header, and `BarButton`,
  the nav bar's quiet buttons — no face at rest, a soft tint under the
  pointer); the Context and Alerts panels both use them.
- **Alerts rows** (`alertRows` in `alertsModel.ts`): decisions, then
  failures, then notices, each newest first; failed operations that say the
  same thing (label and message) are one row with ×N. A row is a chevron,
  the kind's icon (decision `CircleHelp` accent, failure `CircleAlert` red,
  notice `Info` grey), the title, what it says on one line, ×N, its short
  age and, when it can be put away (a failed operation, a notice), a × at
  the far right. Its click opens it in place, as a Context row does: the
  whole message, the command and time, a failed operation's captured
  output (read when it opens), and what can be done about it: a decision's
  Approve / Decline (`InlineConfirm` for a destructive one), undelivered events' Retry All /
  Discard All (`delivery.retry_all` / `discard_all`, which asks first),
  failed reactions' Retry All (`effect.retry_all`, which asks first), an
  extension problem's Repair with the Agent (`insertIntoAgent`, then the
  dock closes); Open (only an item with a page of its own) and Copy. The toolbar holds **Clear All** and the counts per kind.
- **Rail:** a panel with `dock: true` is not in the rail.
- **Test ids:** `dock-bar`, `dock-<id>`, `dock-<id>-badge`, `dock-panel`,
  `dock-panel-<id>`, `dock-panel-icon`, `dock-panel-title`,
  `dock-panel-open-page` (holding the `open-page-link`), `dock-panel-resize`,
  `dock-panel-close`. The Alerts body has `alerts-panel`, `alerts-toolbar`,
  `alerts-panel-item` (with `alerts-panel-dismiss`, `alerts-item-details`,
  `alerts-item-open`, `alerts-item-approve`), `alerts-panel-empty` and
  `alerts-panel-clear`. The Context body's rows (`context-panel-item`) end
  with their `context-panel-remove` ×, and `context-panel-clear` is its Clear.
- **Clear:** both core panels have Clear on their toolbar (a `BarButton`,
  off while there is nothing to clear). The Context panel's empties This
  Thread's basket (`oxplow.context.clear`). The Alerts panel's (Clear All) puts away
  what a person can put away: the notices (`oxplow.hint.dismiss_all`) and
  the failed operations (`oxplow.op_error.dismiss_all`); `clearable` in
  `alertsModel.ts` says when it shows. A decision is made, not cleared; an
  undelivered event or failed reaction is retried or discarded on the
  Alerts page (discarding asks first); an extension's problem is fixed.

## History: the IA redesign (complete)

The web/Linear-style IA redesign shipped in full: theme foundation, tab
store + page chrome + refs, rail HUD, every dock panel migrated to a
page, record pages + backlinks, modals replaced by inline edits /
slideovers / page forms, the selection action bar, and density polish.
Both the left and bottom docks are **gone** — the rail HUD is the only
left chrome and pages are the only center surface. One reversal stuck:
per-row actions are **right-click only** (the kebab `⋯` migration was
undone; see [usability.md](./usability.md) → "Per-row actions").
Git history has the phase-by-phase detail if you need it.

A later scope change moved analytics pages out of core into the
`oxplow-bundled` extension as page files mounted through slots
([extensions.md](./extensions.md)).

## The title bar

`components/TitleBar.tsx` spans the top of the window, over both the left
nav and the content (decided 2026-10-07): `stream › thread` at the
start, and at the right end the stream's branch (`BranchPicker`) with the
global search field just after it. The stream and thread names open the
navigator panel (`navigator-bus.ts`, `requestNavigatorOpen`); right-clicked,
they ask the Navigator for that stream's or thread's menu at the pointer
(`requestNavigatorMenu`) — the same menu as its rows, which the Navigator
owns. The branch opens the branch picker (`BranchPicker`, its branches
from `readRefGroups` over `v_branch` and `v_stream`): Recent (the local
branches with the newest commits), Local, Remote and Tags, one section
open at a time as in the launcher, every section with a match open while
searching. A row's click or Enter checks it out; its ›, a right-click, a
long press and Menu / Shift+F10 open its menu (the shared row menu,
`useRowContextMenu`): Checkout; Pull and Push on the current branch;
Compare with the current branch (foundation's `branch-divergence`: how far
apart, and the commits only on each side); Show History (`git-history`
filtered to it); Open in New Stream (`oxplow.stream.create` on it, then the
stream) or, for a branch another stream has, Go to Stream; New Stream from
Here… (`new-stream` with its `start_point` view param); Copy Name; Merge,
Rebase, Rename…, Delete. It marks the
current branch, names the stream that has a branch checked out (git keeps
a branch in one working copy, so that row's click opens its menu instead),
and shows its upstream counts (↑ ahead ↓ behind) and its last commit's
age. Escape closes the row menu first, then the picker. On macOS it *is* the window's top (an
Overlay titlebar): its start leaves 78 px for the floating traffic lights,
and its empty space carries `data-tauri-drag-region` (Tauri drags only from
elements that carry it, so the controls stay clickable). Elsewhere it sits
under the menu bar. The bottom bar keeps only the alerts bell and the
background-task indicator (`StatusBar.tsx`). Testids: `title-bar`,
`title-bar-stream`, `title-bar-thread`, `title-bar-search`.

## One Search — the single discovery surface

There is exactly **one** way to discover and reach pages: the launcher
(`QuickOpenOverlay`). It is opened by **Cmd+P** (the `file.quickOpen`
menu command) and the title bar's **Search…** field (`title-bar-search`,
`SEARCH_TRIGGER_TESTID`; the overlay opens over it). Cmd+K and
Cmd+Shift+F are kept only as **aliases** that open the same launcher, so
the old command-palette / find-in-files reflexes still land somewhere
useful — there is no separate command palette or search overlay anymore
(`CommandPalette.tsx` and `SearchPalette.tsx` were deleted).

The launcher does everything in one box:
- **Empty input** → start-menu: a **collapsible tree** led by a **"Recent"**
  section, then the page `category` headers (Work / Code / Git / Activity /
  Knowledge / System). **One section is open at a time**: opening a
  section closes the one that was open, and toggling the open one closes
  it (`toggleSection`). **Recent is the one open at first** (it exists to
  *show* the recent pages), so the empty launcher is a short list of
  sections rather than all ~21 pages. The open section shows its pages
  (indented). The tree assembly is the pure
  helper `buildLauncherTree(recent, pages, open)` in
  `quickOpenResults.ts`; section rows and page rows share one navigable
  `Row[]` so the keyboard cursor and render can't drift (Enter toggles a
  section, opens a page).
  - **Recent** = the 10 most recently visited pages for the selected thread
    (`listRecentPageVisits({ dedupeByRef, excludeKinds:
    RAIL_HISTORY_EXCLUDE_KINDS })`, the same source as the rail History
    block), kept live via `subscribePageVisitEvents`. Visit rows keep
    only the id, so `buildRecentEntries` rebuilds each openable
    ref with `refFromTabId` and `recent:`-prefixes the id to avoid colliding
    with a static directory page. `LauncherSection = PageCategory |
    "Recent"`; recent rows are the lighter `LauncherPageEntry` (no static
    category). The section only renders when there are visits, and self-hides
    while searching (recent entries never enter `buildQuickOpenResults`).
  - **Persistence:** the open section is an app preference
    (`quickOpen.openSection`, `"Recent"` until the person picks another,
    null when they closed it).
- **Typing** → fixed groups, in this order (`SearchGroup`,
  `buildQuickOpenResults` in `components/quickOpenResults.ts`, a pure
  helper unit-tested without React), each under a small header:
  **Pages** (up to 5; a hit is the directory's page, its badge and ref),
  **Actions** (up to 5 commands that can run now: the bus's offers,
  `commandOffers` passed in as `offers`, through `searchableCommands`; the
  same offers feed the menu bar, `menuBar.ts`), **Files** (up to 5 of this
  stream's files whose *name* matched, `tier < 5`, each row just its
  path: no snippet, as what a file says is Search's to show) and **Search** (up to 8
  of every other kind — tasks with their comments, knowledge pages,
  threads, agent sessions, turns, requests, commits, files by their
  contents, every extension's searchable kind; by tier, the files found
  only by their contents coming from the Files search, after its names),
  then a **More results…** row. Each group is its own
  `searchSite` call (`resources` for the first three, `exclude_resources:
  [oxplow/page, oxplow/command, oxplow/file]` for Search, so file names never
  fill it; `GROUP_FETCH` asks for more
  than a group shows), so one kind never crowds the others out of the
  index's candidates; inside a group the backend's ranking holds
  (`ipc-and-stores.md` "Search index"). An empty group shows no header.
  The cursor starts on the **best-tier** row (`firstPick`: an exact file
  name beats a page that only holds the word), so Enter takes the best
  match whichever group holds it. Each row leads with its kind's icon
  (`pageKindIconComponent`); a content hit's kind name (`pageKindLabel`)
  is its icon's hover text; a hit is a ref, opened through the ref opener
  (`openSearchHit` → `openRef` → `tabs/refOpener.ts`), which may select a
  thread or switch stream.
- **More results…**, or **Cmd/Ctrl+Enter** in the box at any time, opens
  foundation's **Search** page (`pages/search.yaml`, `page=search&q=…`):
  every hit of every kind in the one ranking, 20 a page, each its icon,
  title, kind and where it matched (`format: snippet`), with a `pager`
  under them. `q` is a `resource` param, so a new search is a new entry.
  Each run (each page of its pager too) asks `oxplow.search.find` for up
  to 1500 hits (`refresh: manual`: the index changes on no dataset) and
  slices them in SQL; the total is capped by the index's candidates. An
  empty `q` is an empty search (its `text` loader), never a null one. A
  command hit there opens the command's page; it doesn't run it.

Because the launcher lists every page (including Code Quality, Hook
Events, Local History), no page needs a bespoke `CommandId` to be
reachable — that supersedes the old "wire each page as a menu command"
approach.

The rail no longer has a "Pages" section (the `rail-page-*` / `rail-pages`
testids are gone); Go To's bookmarks are the always-visible curated nav. E2e
probes that used to click `rail-page-*` should drive `title-bar-search` → the
launcher (type, then assert `page-<kind>` on the body).

**The task pages** (oxplow-bundled; extensions-bundled.md "The task
screens"). **Work** is the board, a custom page whose component draws
its filters, so it takes the whole width with no rail; the Work panel's
header opens it. **Task List** is one state's items at a time, the
backlog's too, with a quick add in its rail, for triage, finding and what was
finished. Both read `v_oxplow_task` and offer
only what the item's store answers (its commands joined to the task
points): Delete when a store answers `oxplow/task.delete`, epics when one
answers `oxplow/task.unparent`; reordering and assignment are bundled's,
for every store. There's no Archived page:
oxplow's archived tasks are done or canceled, as the interface states
them.

## Navigation model: a tab is a session of entries

A thread's center tabs are one pure model, `tabs/session.ts`, as a
browser keeps its session history. The window holds a `Session` per thread
(`useTabSessions`, through `window/useWindowTabs.ts`) and draws everything tab-shaped from it: the strip,
the bodies, Back/Forward, Up/Down, the star, Ask, what agents read.

| Browser | oxplow |
|---|---|
| a tab's session history | `Tab { slot, entries, at, pinned? }` — `slot` a stable name (`t3`), never an id |
| URL = path + query + fragment | an entry's `ref`: identity (the `?`, what it shows) and view (the `#`, how it shows it); `PagePayload.params` holds only the `?` params |
| `history.state` | `Entry.historyState` (persisted when it is JSON) |
| the page you came from a list of | `Entry.from: Origin { title, items: [{ ref, label }], index }` |
| pushState / replaceState | one `navigate(s, slot, entry, { replace })` |
| back-forward cache | `bodies(tab)`: hidden bodies stay mounted, keyed by identity and mode; `CenterTabs` draws them in key order, never the strip's, because a body React moves reloads its iframes (a custom component reads that as navigating away) |
| a SPA re-rendering on popstate | **every page is live**: one body per page identity and mode, keyed `slot/identity` (`slot/identity\nmode` in a mode), so entries that differ only in the `#` re-render it — no remount, no Loading |

**Operations** (pure, tested in `session.test.ts`): `open` (finds the tab
showing that **identity in that mode** (`showingOf`), else a new tab; active.
The same page at another view — a diff at another line, Board with another
filter — moves the tab showing it to that view; opening Definition of a file
opens or focuses a Definition tab and leaves its Text view tab alone), `navigate` (the one move: pushes and clears
forward; `{ replace: true }` takes the current entry's place. The same
identity and mode in another view keeps the page: its state, origin and
mounted body; a change of mode is a new page in this tab (no state carries). A same-page `replace` rewrites the entry in place and keeps forward
history, so a typed filter leaves Back and Forward alone. A page shown in
another tab in the same mode closes there; in another mode it stays), `setHistoryState`, `patchHistoryState`,
`back`, `forward`, `stepOrigin` (Up/Down in place, history untouched),
`close` (the most recent other tab becomes active, as a browser does),
`dropCurrent` (the page's record was deleted: back, dropping the entry,
else close), `setStrip` (the strip as a list of refs: agent-session
reconcile, a new thread's tabs, an agent's `oxplow.tab.*` in another
thread), `reorder`, `activate`, `evictions` (`MAX_PAGE_TABS` = 15;
never the active, a pinned or a dirty file's tab). There is no
`setView`: a view change is a `navigate` to the same identity.

**A page changes its view through `PageNavigation.setViewParams(view, { push })`**
(the whole set, defaults left out) or `patchViewParams(patch, { push })`
(a merge; `undefined` drops a key). Both write the `#` of the tab's
current entry through `navigate` (`withViewParams`, any kind of ref) and
`PageNavigation.viewParams` reads it back (`viewParamsOf(ref)`). They
replace unless `push`: a filter replaces (typing a search adds nothing to
Back); a selection — a param a column `select`s — pushes, so Back
un-selects and Forward re-selects. Core decides by the param's role; no
page chooses. A change of what the page shows — another `?` — is
`withResourceParams(ref, params, view)`: another resource of the same page.
Only the body drawing the tab's current entry gets these.
`PageNavigation.ref` is the entry's ref the body draws.

**Names say the scope**, the same in core, `PageNavigation`, the
component bridge, the docs and the skill: **view params** (the `#`: how
this tab shows the page), **history state** (this step of this tab's history), **page
memory** (this page, for this person, every tab) and **app preference**
(the whole app, for this person).

**Origins.** A list passes an `origin: Origin` (`{ title?, items:
[{ ref, label }], index }`) to `useRouteDispatch` / `navigate`; the host
stores it as the entry's `from` (`originOf`: the index snapped to the
destination's id), and the nav bar's Up/Down and "N of M" read it back
through `PageNavigation.origin` and `stepOrigin(index)` (the nav bar's
test ids stay `page-nav-sibling-*`). A diff item's ref is `diffRef(spec)`,
which carries its spec. New-tab paths drop it. Back/Forward restore each
entry's own origin. Adopted lists: `BacklinksList`, `CommitList` / `CommitGraphTable`
(`CommitRowDispatcher`), and every page table or list's link column
(`viz/linkOrigin.ts`). That one is **live**: the origin keeps no items, only
`live: { node, params, column }` (`LiveOrigin` in `tabs/session.ts`; `node` holds
`<page>#<node>`, the page and the viz node), and `LiveOriginResolver`
(`tabs/liveOrigin.tsx`) holds the producing page's run (kept fresh by the
daemon, as the page itself is) and hands App the node's column pages in row
order (`liveOriginNodeRun`, `resolveLiveOrigin`). `resolvedOrigin` finds the current page in that list for the nav bar and the
keys; `stepOrigin(s, slot, index, items)` steps through the resolved list. A page
the node no longer lists has no Up/Down. `WorkGroupList` rows open an edit
modal, not a page, so they don't adopt.

**Keys.** The global handler in `App.tsx` (`tabs/navigationKeys.ts`):
Cmd+[ and Cmd+] are Back and Forward of the active tab, Alt+ArrowUp and
Alt+ArrowDown step its origin (`stepOrigin`, history untouched), and
Cmd+Shift+V picks the next of its modes (the nav bar's `PageModes`). None
fires while focus is in an input, textarea, select, contenteditable or
Monaco — those keys are the field's.

**What is keyed by what.** Active, MRU and eviction by slot; the strip,
`center-tab-<id>` / `center-tab-body-<id>` test ids, titles
(`pageTitles`), bookmarks and the tab report by the current ref id;
visits by the page's **identity** (`identityOf`: the id without its
`#…`) — a filter or a pick isn't a new visit, so Recents lists the page
once (V102 emptied `page_visit` when the identity rule changed). A
bookmark is of the full URI, view included: change a filter and the star
goes off; set it back and it's on. The same page
(`identityOf`) starred at another view shows a coloured outline star ("Bookmarked
at other values") whose popover offers **update that bookmark**
(`bookmarkedElsewhere`, `moveBookmark`: one `oxplow.command.sequence` of remove +
set at the same scope, so one undo).

**Persistence.** The daemon keeps each device's tabs of each thread
(`tab_session`, `.context/data-model.md`): `useTabSessions` reads them at
start (`list_tab_sessions`; until they load no thread is known to be new, and
a change made before they arrive stays), and saves each thread's session as it
changes (`save_tab_session`), one save at a time per thread, each giving the
revision the last one answered. A save refused as stale takes the daemon's copy
of that thread. While a change is not yet stored (a step queued, in flight or
failed) the page's `<html>` has `data-oxplow-tabs-saving`: what a reload would
lose. The e2e `reload` waits until it is gone. A thread's text that isn't a session reads as none. The browser
keeps nothing of the tabs, so two projects never mix theirs, and another device
of the same person has its own. A session holds every tab's history and the
active tab, so a restart comes back to the same pages at the same params. A diff's spec rides in
its ref (`diffRef`), so diffs survive too. An open file's buffer is
read again when its tab's page mounts; unsaved edits don't outlive the
window (`editor/buffers.ts`).

## What agents see of the tabs

A device's tabs are its stored ones (`tab_session`, "Persistence"): the
daemon reads them directly, so an agent sees a device's tabs while the
device is away. The strip's label of each tab of the **shown thread** is
kept in its current entry's `label` (`useWindowPages`), a field of its own:
`title` stays what the page registered, which the strip prefers, so the label
never feeds the label it came from. Nothing is stored while the extensions
load (the labels are placeholders), and an agent session's tab follows the
session's name. A tab of another thread keeps the label it had until that
thread is shown. Rust reads `label`, then `title`, then the kind. A tab's `kind` is
`recordedPageKind` ported to Rust (`client_reports/stored_tabs.rs`): a
page's route, else the resource, else `http`/`https`, else `link`. `back`
and `forward` are the ids of the entries before and after the current one,
oldest first, and `origin` is the title of the collection the entry was
opened from. A session is read as loosely as the window reads it: a tab
that does not read (no `slot`, an entry with no `ref.id`, an `at` that is not
a position) is left out and the others stay; an origin needs no title. A
stored session that is not JSON of tabs is skipped with a warning.

Each window also reports what is live (`report_tabs`, debounced 300 ms from
`window/useWindowHost.ts`, built by the pure `tabs/tabReport.ts`): the
thread it shows, whether it is focused and visible, its page runs, and the
detail the shown page publishes through `tabs/openPageDetail.ts` (a page
file's `{runId, focus: {node}}`, published by `PageHost`; an editor's
`{path, caret, selection}`). The report holds no tabs, so it changes only
when one of those changes. A window is a page load, named by its renderer's `getUiClientId()` (`con-<uuid>`). The
backend keeps the reports in memory (`oxplow_app::client_reports`): a window
not heard from for 5 minutes is forgotten, a report older than a minute is
listed as stale.

- `oxplow_list_tabs { scope?, thread? }` lists the tabs of a thread
  (default the caller's), its stream's threads or every thread, on every
  device that has tabs stored for them, connected or not, the device used
  last first: `tab` (a ref), kind, title, thread, stream, agent session for a
  session tab, `selected` (the tab the device shows in that thread: its active tab, else its home tab, as `StoredThread::selected` reads it),
  `visible` (selected, and the device's window shows that thread and is
  visible), `device`, `deviceName` (null when the device is away) and
  `connected`. A connected device adds `client` (its connection, the page
  load); a device with a live report adds `reportedAt` and `stale`.
  `unreported` names the threads no device has tabs stored for. A window's
  report is keyed by its page load, comes from the request's caller (the
  report itself names no window), and is dropped when the window's event
  socket closes; the window sends it again as soon as its socket is back
  (`tabs/useTabReportRepeats.ts`), as well as on its minute heartbeat.
- `oxplow_get_open_page { thread_id, tab? }` is the tab selected in the
  thread on the device the person used last (`ClientDevices::last_used`),
  else on the next device with one, with `others` (each other device's), or
  the listed `tab`: its `pageId`, its `page` (the identity, the id without
  its `#`) and `view` (the `#`, decoded — `OxplowUri::view`; an agent
  never parses an id), its tab's `back`, `forward` and `origin`, its device
  facts as in the list, and, for a page file, its tree and run as text
  (`pages/text.rs`). `detail` comes from the device's live report, only for
  the page its window shows in that thread. Two devices never collapse into
  one "open page". With nothing open, `reason` says why and `shown` lists
  what the live windows look at.

Both are read-only: nothing an agent reads activates a tab or a window.

## Linking between tabs — single chokepoint rule

**A URI opens as itself; how is the click's.** `tabs/refOpener.ts`
(`refTarget`; `refTargetNow` when no row is needed) is the one function
that decides: a stream's or thread's URI selects it, every other URI
opens as itself (a tab whose id is the URI, drawn by its renderer), and
a string that is no URI errors ([resources.md](./resources.md) "The
desktop"). A URI nothing renders opens on the fallback `resource` page. **A link to a URI opens it at the click**
through `tabs/openRef.ts`: `openRef(ref, how, host)` resolves it with
`refTarget` and does what it says through the window's `RefHost` — a tab
(in the page's tab or a new one), a thread to select, a stream to show,
or an error naming why not. `PageNavigation.openRef` is that for a link
inside a page (`App` builds it per tab); outside a page (the rail, the
palette) it is the window's opener, `openRefInWindow`. Wikilinks
(`linkRef`), page links (a column's `link`), timeline entries, backlink rows, a component's
`navigate`, search hits and `oxplow_navigate` all take this path.
`refFromTabId` parses a **tab id** (history, bookmarks, a restored tab)
and returns null for text that is neither an oxplow URI nor an
allowlisted URL. Never add a per-surface switch on a URI's type to
decide where it opens, and never build a `TabRef` from a string of
unknown origin: hand the string to
`<RouteLink to={ref}>` or `openRef`.

**Browser-tab semantics are non-negotiable: plain-click navigates
in-tab; only Cmd/Ctrl-click + middle-click (and the link menu's Open in new tab) open a new
tab.** This rule has regressed several times — every regression has
the same root cause: a list/tree row called `onOpenFile` /
`onOpenPage` directly instead of dispatching through the page-
context chokepoint, and the host's callback always opens a new tab.

**Any clickable row that targets another page (a `TabRef`, or a ref
string — `to` takes both) MUST go through `RouteLink` or
`useRouteDispatch`.** Don't write raw
`onClick={() => onOpenPage(...)}` / `onClick={() => onOpenFile(...)}`
on rows: that path always opens a new tab and never gets right-click
or modifier-click semantics.

When `useRouteDispatch` isn't structurally available (e.g. the row
is built inside a `useMemo` where hooks can't be called), grab the
nav context once at the top of the host component
(`const ctxNav = useOptionalPageNavigation()`) and have the row's
`onClick` call `ctxNav.navigate(ref, { newTab })`. (`navigate(uri, { newTab, replace })`
is the one move; the default is the shown tab, pushed.) Falling back to
the host's `onOpenFile` / `onOpenPage` callback is **only**
acceptable when no PageNavigationContext is present (rail HUD,
palette) — those callbacks always open new tabs and that's correct
for those surfaces.

The pattern, depending on the row's markup:

- Plain link (a button): use `<RouteLink ref={someRef(...)}>`.
- Existing `<div>`-based row that needs to keep its other event
  handlers (drag, double-click, right-click menu): call
  `const { handlers } = useRouteDispatch(someRef(...), { onNavigate });`
  and spread `onClick={handlers.onClick}`,
  `onAuxClick={handlers.onAuxClick}` onto the row (a right-click's menu
  is `linkMenuAtOpen(ref, dispatch)` from `tabs/linkMenu.ts`, opened with the
  context-menu hook).

The hook reads `useOptionalPageNavigation()` and **prefers the
context** when it's present — that's how plain-click does in-tab
navigation inside a page. The optional `onNavigate` prop is a
**fallback** used only when no context exists (rail HUD, palette,
non-page surfaces). Rail callers pass `onNavigate` so the same row
keeps its "always-new-tab" behavior outside a page.

Reference implementations:

- `apps/desktop/src/components/Notes/NotesPane.tsx` — `NoteRow` and `SearchRow`
  use the hook with `knowledgePageRef(store, id)` and a `() => onOpenNote(slug)`
  fallback.
- `apps/desktop/src/tabs/BacklinksList.tsx` — rows open a ref string
  through `ctxNav.openRef` with per-event new-tab branches (outside a page,
  the window's opener). `useRouteDispatch` is preferred for new code.

If you're adding a new index/list page and find yourself threading an
`onOpenPage` / `onOpenFile` / `onOpenNote` callback all the way down
to a row's `onClick`, **stop and use the hook instead**. The callback
should only survive as the rail-side fallback.

## Live by default: a page is a function of its entry

`CenterTabs` mounts a body when its tab is first shown and keeps it mounted
after (a window arriving on a stream draws one tab, not all of them: the others
cost 200-400 ms of a stream switch), and is keyed by the stream, so a switch
starts over with the selected tab. A tab not yet shown is named by the title
its entry kept (`Entry.title`, written when the page registers it: the session
is stored), else the fallback; its agent status dot and badge come from the
window's session statuses, never from the body, so they update unmounted. A tab keeps **one mounted body per page identity and mode** (`bodies(tab)`), so a
change of the `#` — a filter, a pick, Back or Forward between them —
re-renders the page and never mounts it again: its state, its scroll and
its loaded data stay. A page therefore reads its view from its props or
`PageNavigation.viewParams` on every render; a `useState(fromProp)` seeded
once is a bug.

**A page's identity is its ref without its `#`** (`identityOf`). One rule
for every page, with no table: the `?` is identity, the `#` is view.
`BUILT_IN_VIEW`, `pageIdentity` and `withView` are gone. A built-in page
that has a filter (Tasks' scope and chips, Metrics' range, Git History's
`q`, Files' `filter`) keeps it in the `#` — and so does a custom page
(the Work board's `show`, `priority`, and `q`); its
`?` is only what it shows (a diff's path and sides, a dashboard's id, a
metric's key), so two diffs in a tab are two pages. A param written in
the wrong place is not read from there. A page param's `role`
(`resource` by default, `filter`, `view` — state the page or system sets,
in the `#` like a filter but never drawn in the rail — or a column's
`select`) says where its value rides (docs/guide/pages.md "Where a param lives in the address").
Page memory is scoped by `keyIdentityOf` (the
identity without its `?` params: `oxplow:oxplow/page?page=work`) for
a page, or `resource:<namespace>/<name>` for a resource page.

## Page state: four homes, one name each

Every piece of state a page keeps has one home, and its name says its
scope — the same name in core, `PageNavigation`, the component bridge,
the docs and the skill:

| Name | Scope | Home | API |
|---|---|---|---|
| **view params** | this tab's view: shareable, bookmarkable, agents see it; a filter replaces the entry, a pick pushes one | the `#` of the entry's ref | `nav.viewParams`, `nav.setViewParams(view, { push })`, `nav.patchViewParams(patch, { push })` |
| **history state** | this step of this tab's history: scroll, open sections, a draft | `Entry.historyState` | `useHistoryState(key, initial)` |
| **page memory** | this page, for the person on this device, every tab of it, across restarts | `ui_preference` (by device), scoped by `keyIdentityOf` (the page's URI without its view and its non-key params: `oxplow:oxplow/page?page=work`, `oxplow:oxplow/page?page=x/y`) or `resource:<namespace>/<name>` | `usePageMemory(key, initial)` (scope from the page) |
| **app preference** | the whole app, for the person on this device | `ui_preference`, scope `app` | `useAppPreference(key, initial)` |
| (a panel's memory) | a left-nav panel, for the person on this device | `ui_preference`, the panel's ref | `usePanelMemory(panel, key, initial)` |
| **extension state** | shared with the team, read by scripts | the extension's state | commands |

`prefs/remembered.ts` holds page memory and app preferences: one store
loads everything (`get_ui_preferences`: the device's own rows and every
component's memory) and reads it again on a reconnect and when
`v_ui_preference` or `v_component_memory` changes, a change shows at once and
is written after a pause per key (`set_ui_preference`), a value waiting to be
written, or whose save failed (sent again after a delay and at each read),
wins over a reloaded one, a value equal to what's there writes
nothing; tests give it a backend
(`RememberedContext`). **Nothing touches the browser's storage but
`shellStorage.ts`**, which holds only the shell's own keys (the
remote daemon and its token, the recent remotes, this browser's device id); `no-direct-storage.test.ts` holds
every other file to it.

**One hook per kind, as easy as `useState`** (`tabs/useViewParam.ts`);
outside a tab each is the component's own state:

| Hook | Kind | Writes |
|---|---|---|
| `useViewParam(key, initial)` | a filter (a range, a search, a mode) | the `#`, replacing the entry; typed back by `initial`'s type; dropped at `initial` |
| `useViewSelection(key)` | a pick (a row, a commit) | pushes when set (Back un-selects), replaces when cleared |
| `useViewList(key)` | several values (authors, states) | comma-joined, as a filter |
| `useCollapsedSet(key, initial?)` | open/closed groups (`ids`, `has`, `toggle`, `set`) | history state |
| `useDraft(key, initial)` | an unsaved form | history state; `clear` on submit |

A filter inside a part that many pages host (the changed-files tree's
search, `HierarchyView`) is history state, not a view param: it is a small
narrowing inside the page. New Session's `q` is a view param because it is a
built-in page whose list is the page.

They read `nav.viewParams` and write through
`nav.patchViewParams(patch, { push })`, which merges into the tab's
*current* entry inside the session update (`undefined` drops a key), so
two changes in one tick both land. A key goes to the `#` and never
changes the identity, so nothing is refused. A list's cursor (↑/↓ before a
pick) is the list's own (`useListNav`); only a pick is a selection, and
`useListNav`'s `selected` puts the cursor on a kept pick.

**A component inside a page shares the page's view only where its host
says which keys** (`viz/hostedView.ts`; `.context/extensions-components.md` "Whose
view a component has"): a replacement the keys its target's contract
lists (the board: the Work page's `show`, `priority`, `q`, the same
ones oxplow's own board reads), a page's own component all of
the page's params (`"all"`). Its history state is its own object in the entry
(`component:<scope>`). A tile or a slot gives none.

**A page never navigates to itself, and a mode is a param, not a page
name.** Settings' areas, Diff View's endpoints and Local History's
grouping and "Show every snapshot" are view changes on one page (pushed when Back
should return), so the page stays mounted and its other state stays.

Core pages follow the same rule: the Tasks page's scope and filter chips
are its view params (`components/Plan/tasksView.ts`: `scope` with
`stream`/`thread`, one `f.<field>` per filtered field), so two Tasks tabs
can differ, a scope or chip change replaces the entry, and a reload or a
bookmark keeps it.

## Every tab holds a Page

When a page is current in one tab and also appears in another tab's Back
history, the current entry supplies its mounted body and navigation
context. The hidden history copy must not win the body's deduplication:
its links would navigate the older tab's current entry instead. The
Dashboards browser test covers creating a page, reopening the index and
following its link back to that existing page.

Every tab is a session tab, whatever it shows (a knowledge page, a file, a
diff, a task, a page file, a commit, an agent session, a web page, …). The
builder in `window/useWindowPages.tsx` (`windowTabs`) takes each tab's `bodies`, draws
each with `renderTab` — a route through `routeTab`, anything else
through its renderer ("Renderers"), so there is no per-kind table to
extend — and wraps it in a `PageNavigationContext`. `nav` is the
slot's (`navOpen`, `navOpenFile`, `navOpenDiff`, `navRevealCommit`), so
a hidden back page that navigates moves its tab as the visible one
would. `handleOpenPage` special-cases `agent_session` (activate its tab,
else its transcript), `symbol` (its file at its line), the working
tree's `file` (its buffer read first, so a path that isn't a file opens
no tab and says so) and the diff page carrying a spec; every other URI
is `open`.

- A working file's content and unsaved edits are its **buffer**
  (`editor/openFiles.ts`), shared by every tab of every thread showing
  it; the tab is the session's. A buffer lives while some tab's history
  holds the file (`buffers.retainOnly`), so closing one thread's tab
  keeps another's edits.
- Agent sessions' tabs are **pinned** session tabs (`TabRef.pinned`):
  they lead the strip, are never dragged or dropped on, the bulk closes
  skip them, and the cap never counts or evicts them; `reconcileSessionTabs`
  keeps them in step with the open `agent_session` rows (`setStrip`).
  Their nav bar has no Back/Forward. Their × runs
  `oxplow.agent_session.close` with an Undo toast. The page menu offers
  Rename… and, while the terminal is running, Restart Terminal. When no
  tab is active, a thread shows its home tab — its first session's, else
  the picker (`homeTabOf`, `HOME_TAB`).
- `closeOrGoBackPageTab` (a deleted knowledge page or task) is `dropCurrent`.

The rule for new pages: a page is a `pages/<slug>.yaml` file (see "Adding a
page"); a new kind of thing is a resource plus a page file with `for:`.
**Don't** add a parallel tab track or keep tab state outside the
session.

**History state is `Entry.historyState`, through `useHistoryState(key, initial)`**
(`tabs/useHistoryState.ts`): one JSON value under `key` in the entry's
history state, as a browser's `history.state`. It comes back with Back
and Forward and across a restart, each entry its own. The host gives the
body `PageNavigation.historyState` and, to the tab's current page only,
`setHistoryState(patch)` (`patchHistoryState` in the model, which ignores
a write that changes nothing). Outside a tab it is local state. Used by the editor
and the diff pane (Monaco's view state, `useMonacoViewState`), a knowledge page (scroll, and its unsaved edit: `editing`, `draft`), the collapsed sections
(`CollapsibleSections`), a page tree's closed branches and open diff, a commit's expanded message, and the rows a page picked (`picked`, in `PageHost`); and the unsaved forms (`useDraft`): New item,
New stream, the stream and thread prompt, the Settings-area forms (Agents, Integrations, Language servers; a secret such as an API key is never kept), the changed-files search, the
uncommitted commit message and a task's title. Keep values JSON: one
value that isn't drops the entry's whole state from storage.

## Adding a page

A page is a file, not core code:

1. Add `pages/<slug>.yaml` to the extension (oxplow's own:
   oxplow-foundation's) with its `title`, `icon`, `category` (or
   none, if it's only opened from elsewhere), `params`, its `loaders:`
   (named loaders) and a `view`. Nothing in the desktop changes: the launcher, icons,
   labels, tab titles, visits and bookmarks all read the page file. The
   manifest lists no pages.
2. Open it with `pageTabRef(slug, params)` (oxplow's) or
   `extPageRef(ext, slug, params)`; a typed wrapper in `pageRefs.ts` is
   worth it only when the params are typed.
3. Where the kit can't draw it yet, grow the kit, or ship a custom
   `component` node.

A new **kind of thing** (its tab id is its URI) is a resource plus a
page file, with no desktop code:

1. Declare the resource in the extension (`resources:`,
   [resources.md](./resources.md)), so its URI has a type, params and a
   label.
2. Add a page file with `for: <namespace>/<name>`, optional
   `accepts`, `default: true` (the extension's own resource; one page
   per resource, or several that each decide by `accepts.content`) and
   `pinned`. Such a page declares a `uri` param
   and is run with the URI; its other params that the URI carries get
   their values from it. [extensions-pages.md](./extensions-pages.md) "Pages" has
   the rules.
3. Plumb any list rows that target the thing through
   `useRouteDispatch` / `RouteLink` so plain-click navigates in-tab.
4. Backlinks come from the persisted `page_ref` graph; nothing to
   register.

Do **not** introduce a parallel state slot for the new tabs
(no `fooTabs` array, no look-aside registry): what a page needs rides
in its URI or its entry's `historyState`, and its tab is a
session tab (`tabs/session.ts`).

## When to update this doc

- Add a kind of thing: declare its resource and a `for` renderer; add a
  row to the id table above only if it has a notable id format. A
  declared page needs no change here unless it's oxplow's own (list it
  under "Declared pages").
- Add a new rail HUD section: document the data source and trigger
  conditions.
- Replace a legacy panel with a Page-wrapped renderer: tick the
  migration status row above and link the new page module.

## Writing a page

`oxplow.extension.write_page { extension, page, spec, deploy? }` is how the
app saves a page (Save as Page, Pin to Dashboard, a dashboard's reorder,
rename, tile removal and new dashboards). `spec` is the page's YAML text,
kept as written so comments and key order survive. It goes to
`pages/<page>.yaml` in the extension's source in the primary checkout
(`extension_deploy::write_page`), after `pages::schema::parse_page` accepts
it and the extension still loads with it; the extension is created with a
scaffolded manifest when it is missing (the app's default is the personal
`my-pages`). An existing page is replaced. A bundled extension is refused,
and so is a caller in another stream when the source is inside the project
(`refuse_draft_deploy`). `deploy: true` deploys it right away; otherwise
the page waits for a deploy like any source edit.
