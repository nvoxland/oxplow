# Usability rules


Things I keep forgetting. Read this before adding any UI.

> **IA redesign — phases 0–7 fully shipped.** Modal `ConfirmDialog`
> and `PromptDialog` chrome was retired in favor of inline patterns;
> per-row actions live on **right-click** menus (the redesign's kebab
> `⋯` buttons were reverted — see "Per-row actions" below); per-stream
> and per-thread settings
> ship as Page tabs (the `stream-settings` and `thread-settings` pages); new-
> stream and new-task flows ship as Page tabs (the New Stream and New Item
> page forms); snapshot- and commit-detail Slideover wrappers
> (`SnapshotDetailSlideover`, `CommitDetailSlideover`) cover the
> cross-page open path. The rules below describe the redesigned
> target. Phase 7 (density + visual polish) details live in
> `.context/theming.md`'s Density section; the per-phase migration log
> lives in `.context/pages-and-tabs.md`. Plan:
> `/Users/nvoxland/.claude/plans/the-ui-is-very-delightful-badger.md`.

## Pages are informational: a wiki-like web of information

oxplow's pages read like a wiki, not like an admin console or a
spreadsheet. A page is a document about something: headed sections of
facts and prose in the reading column, and every thing it names (an
extension, a page, a commit, a file, a task, a thread) is a link to
that thing's own page, so a person moves through the project by following
links. Concretely:

- **A thing gets a section, not a row.** A page about several things
  (every extension, every failing contribution) gives each its own headed
  section with its facts in words — `viz: sections` over the loader draws
  one subsection per row (a heading, facts, a markdown body, row
  actions), in Contents up to 10 of them, then "… N more"; a wide table of ids and codes is the
  exception, kept for data that is really tabular (a page's params, a
  diff's files).
- **A heading is never a link; a heading whose thing has a page gets the
  arrow.** An arrow icon (`OpenPageLink`, `kit/OpenPageLink.tsx`) right
  after the heading text — the same icon everywhere, used for nothing else,
  link-coloured, a button named and titled "Open <heading>" — opens that
  thing's own page. Never turn the heading text into the link.
- **A list of small things is items, inline.** A fact or cell that holds
  several short things (an extension's permissions) is a column with
  `format: items`: drawn inline separated by " · ", each item's `hint` its
  hover text, its `uri` a link. Not a comma-joined string, not a table.
- **What a thing is, is a paragraph above its facts,** not a "What it is" row:
  the About `detail` takes `lead: description`, a paragraph under its heading,
  then the facts (no section of its own, so Contents doesn't list it).
- **Say it in words.** "may run its own SQL over your data", not
  `sql` or `1`; "ships with oxplow", not `bundled`.
- **Link everything that has a page,** and give a thing that is named
  often a page of its own (a resource page) rather than repeating its
  details where it is named.
- **Problems and work to do get their own page** that collects them,
  linked from where they show as a one-line summary; an informational
  page carries no repair buttons.
- **Related pages go in "See also", not in a section.** A page's `see_also:`
  names the pages that are about the same thing or the list it belongs to (a
  commit → Git History, a collector → Collectors, a contribution → its
  extension). It is the rail's "See also" group after Filters and Selection (the rail runs Filters, Selection, See also) and, on
  every page, a "See also ▸" submenu of the ☰ beside About this page; a page
  that fills (a file, a diff, a terminal) has no rail for it, only the ☰,
  and none for a selection either: its viz draws the picks (the terminal
  page's tab strip), so a terminal is the whole body. The
  rail's group also ends with "View as …" links for the other renderers of the same item;
  the shell adds them, a page never declares them. A
  section is the page's own content. A link that belongs to a fact stays a link in
  that fact.
- **No layout rules that widen data.** The reading column is the
  default; a page doesn't turn into a wide grid because it holds a table.

## Markdown is one component

Wherever markdown is read or written — a knowledge page, a task's body,
a form's markdown field,
a page's `markdown` viz — it is the one `Markdown` component
(`.context/markdown.md`), so links, mermaid, code blocks with Copy,
tables behave the same everywhere. A surface never renders
markdown itself, nor edits it in a `<textarea>`.

## Forms

- **A form that edits what is saved saves only when changed.** Save is
  disabled until a value differs from the saved one; Discard (and
  Escape) puts the saved values back. What the person typed is a draft
  in the tab's history state (`useDraft`; a page form keeps it as
  `form:<page id>`), so Back, Forward and a restart give it back, and a
  re-read of the saved values never wipes it. The draft holds only the
  fields the person changed: any other shows, and is submitted, as it is
  saved now, so a Save never writes back an old value over someone else's.
  An emptied field that had a value is submitted as null where the schema
  takes it, else as an empty text or list: left out, it would be kept. A
  field hidden by `visible_if` is left out, so a command behind an edit form
  keeps what it isn't given. A secret (a key, a token)
  is masked, never kept in a draft (history state is written to disk),
  and blank means "keep the saved one". `SchemaForm`'s `mode: "edit"`,
  `draft` / `onDraft` and `fields` specs do all of this; a page form
  declares it (`form: { mode: edit }`, `fields: [{ name, secret }]`).
- **Edit-X-in-place actions are inline, not modal.** Click the
  displayed value to swap to an input; Enter commits, Escape reverts,
  blur commits unless Escape was pressed. The shared helper is
  `apps/desktop/src/components/InlineEdit.tsx`; `TaskDetail`'s
  `EditableField` and `WorkGroupList`'s `InlineItemRow` are older
  hand-rolled equivalents — copy whichever is closest. The cancel
  latch must be a `useRef` (state updates are async; the blur fires
  on the same tick). Use `multiline` for textareas (Cmd/Ctrl+Enter
  commits; Enter inserts newline). Use `allowEmpty` to permit
  clearing.
- **Tiny prompt strips render inline at the top of the owning
  panel** for "+ New file" / "+ New folder" / Rename flows where the
  trigger comes from a row's right-click menu rather than a row that
  already shows the editable value. See `InlinePromptStrip`
  (`components/InlinePromptStrip.tsx`: one or more fields, a field may be
  `multiline` — Cmd/Ctrl+Enter submits there; the owner dismisses it, so
  a failed run keeps what was typed, and `error` is why, under the
  fields). A page's form action whose form, less its `fixed` fields, is
  one text field is one too, at the top of the page (the action prompt strip): a Rename… on a Files
  page is the Project panel's strip, never a one-field slideover. Same Enter-submits / Escape-cancels contract;
  the strip is dismissed by the panel's local `pendingPrompt` state.
- **A dialog from a tab is the tab modal, and there is one kind**
  (`components/TabModal.tsx`): About this page, every page/viz action
  form (`FormModal`), a custom component's forms (`frameForms.tsx`) and
  the confirmation a command asks for in a tab (`CommandConfirm`). It
  docks at the right of the page's area under its nav bar, covering only
  that page's body (the nav bar, tab strip, rail and other tabs stay
  usable), is as tall as its content, wears the nav bar's background so
  it reads as chrome, and has a title, an optional subtitle (what it is
  about, in words, never an id) and a ×. Escape, × and Cancel close it,
  and so does a click outside it — until something in it was typed or
  changed: then a click outside keeps it open, flashes its edge in the
  accent and says why ("You changed something here…"), so a stray click
  never loses a half-filled form. Focus goes into it and back on close.
  That "changed" is a ref set in the input's capture phase, never state:
  state set there renders before React has compared a controlled field's
  value with what it last saw, takes a waiting page update with it, and
  the render puts the draft back over the typed text (a fill that
  vanished, about 1 run in 80 under load).
  It is the tab body's own state, and tab bodies stay mounted while
  another tab shows, so it is still open, typed values kept, when the
  person returns. Window-level dialogs that are not about one tab's
  content stay `Slideover` (`Navigator`, `BranchPicker`) and
  `PersonCommandConfirm` (a command run from the menu, outside any tab,
  `ConfirmBox`). `viz/EditorViz.tsx`'s "File changed on disk" is a
  blocking choice (no ×/Escape), so it keeps its own overlay. Extensions
  and custom components never draw a dialog: forms are declared in YAML
  and drawn by core.
  The documented kinds of dialog are three: the **tab modal** (anything
  from a tab), the **dock panel** (the bottom bar's popups, closed by a
  press outside the dock as a menu is,
  `components/Dock/`: `DockBar`, one `DockPanel` host, panels registered
  through `dockPanels.tsx`, extension panels with `dock: true`) and the
  **window-level** ones (branch picker, Quick Open, Navigator forms, the
  media lightbox; `Slideover` for the detail openings). The tab modal
  copies the dock panel's chrome (surface, border, header rule; its × is the
  dock's _, since a dock panel hides rather than closes; the dock's header
  wears the rail panels' header blue, `--rail-panel-header-bg`) so the
  two look alike; they are separate components because one anchors to the
  bottom bar and resizes, the other covers a tab.
- **An action form is for a person** (rules for every `form: true`
  action, in `SchemaForm`/`FormModal`): heading and submit are the
  action's label without its `…` — a button names what it does ("Add
  Provider", "Rename"), never "OK" or "Submit" — except a form that
  changes something that exists, whose submit is Save (the action's
  `submit:`; its Edit… saves, it doesn't edit); the submit is the primary button,
  right-aligned beside Cancel, disabled only while a required field is
  empty (hover says which), Enter submits, Escape cancels; `fixed` fields
  are never drawn (the subtitle says what the form is about); labels come
  from the action's `fields` (`label`), else the schema title, else the
  humanized name; help only from `fields` (`help`) — the schema
  `description` is agent-facing and hidden (`schemaHelp={false}`);
  booleans are a checkbox with the label to its right and help under it;
  a choice shows labels and sends values, starting on the bound value;
  the first editable field has focus.
- **Form-shaped flows that warrant a focused workspace use a page tab
  or a slideover, not a centered modal.** The "+ New" flows ship as
  Page tabs (the New Stream and New Item page forms, the `Stream/Thread`
  settings pages); cross-page detail openings (snapshot, commit,
  branch rename, file commit) ship as Slideovers. Do not
  add new modal call sites; route new flows through pages or
  slideovers. The page pattern to copy is
  `apps/desktop/src/pages/PageHost.tsx` (a page file) — full Page tab, no backdrop.
- **A long page splits into pages, and a link lands on its section.**
  Settings has a registry-driven category index (`settings.yaml`) with search
  results linking to `settings-category` with `category` and `setting` view
  params. A category uses the native `settings` visualization: effective source
  and value stay separate from the level a change goes to. A non-secret
  boolean, choice, number or one-line text is edited in its section (no editor
  to open; Save writes it), with "Saves to" beneath as the secondary choice;
  anything else has a View/edit level selector and "Edit value: <level>".
  Levels read the same everywhere (`levelName`): "Just me in this project",
  "This project", "All my projects", "The default" — never `local`/`global`.
  All levels is initially collapsed. A search matches a setting's key, title,
  description and values (effective and per level; secret values are never in
  the dataset); `show: changed` lists the settings some level overrides, which
  the index links to with their count, and a changed setting says "Changed for:
  <levels>". The page's query is the one filter (the viz shows every row). Each setting saves or discards explicitly,
  ordinary drafts live in tab history per key and level, and secret drafts live
  only in memory. Structured controls edit collections as whole values; there
  is no raw serialization editor. Operational setup lives on `management`
  (language servers, AI providers and roles, data delivery and integrations),
  linked from Settings; old Settings area links remain compatible aliases.
  A page of
  two sections or more (a `sections` viz's rows count) lists them in its
  nav bar (the Contents menu, see below; a single section gets none), those whose heading is
  hidden (`hide_title`) too; a `sections` viz's rows are listed under
  their parent, the first 10, then one "… N more" that scrolls to the parent
  (`CONTENTS_SUBSECTIONS_MAX`). Scrolled to the very bottom, the last entry is the active one, even
  when that section is too short to reach the top. A declared document does the same with `view:
  <param>`: the one section in view is the page, the others are its rail,
  a change of section is pushed (Back returns), and the launcher lists
  each section by name. On any page `#section=<id>` lands on that
  section. A page that shows state from outside any dataset
  refreshes on the event that says it changed (Data on `extensionsChanged`; Integrations'
  page re-runs when the `v_provider_*` models change). Integrations
  also re-reads when an instance's health is recorded (`v_contribution_health`): Enable's own `configChanged` can be read
  before the instance has started, and nothing else says it finished.
- **A re-read never wipes what the person typed**. A host
  re-reading its data hands a form fresh copies of the same schema and
  saved value, so a form resets its fields on the *content* changing, not
  the object: `SchemaForm` keys on `JSON.stringify` of both, and a row
  holding a draft beside it (`IntegrationRow`'s `config`) does the same.
  Otherwise any event that re-reads — a deploy, a config change
  elsewhere, a health record — silently drops unsaved input, and the next
  action sends the old value.
- **A command's form follows its input schema** (`SchemaForm`): a
  string declared `contentMediaType: text/markdown` is a text area where
  Enter adds a line and Cmd/Ctrl+Enter submits; a field a page gives
  `choices` is a select of their labels, under their groups.
- **Never call `window.prompt()`.** The Tauri webview blocks it —
  it returns `null` synchronously without
  showing anything, so any code path gated on its return value
  silently no-ops. Use `InlineEdit` (for
  click-to-edit) or `InlinePromptStrip` (for new-X flows that need a
  target-path entry) instead. `window.confirm` / `window.alert` block
  the renderer, and `no-blocking-dialogs.test.ts` fails on any call
  (the Git dashboard's push / merge / rebase now ask with
  `InlineConfirm`); use `InlineConfirm` for destructive actions on a
  row/button and `showToast({ message, onUndo })` for fire-and-undo
  destructives that aren't tied to a specific row. A destructive command run
  from a menu (which closes, leaving nowhere to ask inline) goes through
  `personCommands.run`: its `NeedsConfirmation` shows the shared
  `CommandConfirm` (`PersonCommandConfirm`, mounted once in `App`). The
  task page's and knowledge page's rail Delete use `InlineConfirm`; the knowledge page
  pane's right-click Delete uses `personCommands`.
- **What needs the person isn't in the rail.** The dock's Alerts
  icon (`components/Alerts/AlertsDockPanel.tsx`) counts everything that
  needs them — red while something failed, the accent while decisions or
  notices wait, quiet otherwise — and opens the Alerts panel: each item
  with Review, and Clear at the foot while a hint or a failed operation
  waits (it dismisses those, nothing that needs a decision or a
  retry). The panel's header arrow opens the **Alerts page**
  (the `alerts` page, the foundation's): Needs your
  decision (each proposal's card, Approve / Decline), Notices (hints
  raised to the person: each by its first line, expanding into the whole
  text, with its thread's work page as a link and when it was raised;
  Dismiss on the row's right-click, Clear notices for all),
  Failed operations (each opening into how it ended), Undelivered events
  (consumer, event type, tries, when, error: columns, not a sentence; the
  event's own id stays out of sight, the row carries it for Retry) and
  Failed reactions (effect, event type, tries, when, why) with Retry /
  Discard on the row (`oxplow.delivery.*`, `oxplow.effect.retry`; a
  discard and an effect retry ask first) and Retry all / Discard all
  under the rows (`delivery.retry_all`, `delivery.discard_all`,
  `effect.retry_all`: a parked event is never sent again by itself, so
  after the cause is fixed one press hands them all over; Discard all is
  the way out for letters that will never deliver), and Extensions with
  problems: the Extension problems page itself, embedded, so Alerts and
  that page never disagree on what a problem is (a contribution failing
  or stopped, a permission waiting for approval, a load error; the bell
  counts the same, `extensionProblems.ts` `PROBLEMS_SQL`). Every section
  stays on the page, empty or not, over its own
  "No …" line (extensions-pages.md "A page keeps one shape"). Every table
  of things that happened has a When column. A Clear… or Retry all button
  is a button over all the rows (`all: true`): it is absent while there
  is nothing to act on, as the dock's Clear is. A firing panel badge is the panel's own: it is not on the
  page and the bell does not count it. A toast announces each new item once
  (`useAlertToasts`; what's there in the first seconds after the app opens
  counts as seen) and offers only **Review** — never Approve: consent is
  given where the preview is. A badge's Review opens the panel's page.
- **A link goes somewhere; a button does something.** A control that
  opens a page (Review, a fact's link, "Choose a model in Settings") is
  drawn as a link (`ox-link`). One that changes something (Clear in the
  dock panels and the rail's Selection, New Terminal on the empty
  Terminal page) is the shared `ox-button`, never a link. Two quiet
  exceptions: a disclosure ("More (n)", a row's fold) and a heading-corner
  action (the Filters group's Reset) stay text.
- **A person's command that fails shows one way, and core shows it.**
  Every command a person starts — a page action, a form, a launcher or
  menu offer, a custom component's `invoke`, Approve / Decline, a core
  control (the branch picker, dashboard rename and pin, Save view, the
  thread commands) — runs through the one runner
  (`commands/runForPerson.ts`, `useRunner()`; a test passes its own through
  `RunnerContext`), which tells what a failure was:

  | Failure | Shows | Recorded? |
  |---|---|---|
  | `INVALID` naming a field, from a caller that draws fields (`showsFields`: a form, a component) | under that field | no |
  | `NEEDS_CONFIRMATION` | `CommandConfirm` with its `details`, then run again confirmed | no |
  | `CANCELLED` | nothing | no |
  | anything else | once as an op error, a red line beside the control that ran it with **Details** (the Alerts page), the toast only when no such control is on screen | yes, once |

  A control says where its failures show with an anchor key
  (`useActionAnchor(key)`, drawn with `InlineError`): `ActionButtons` and
  a page's action buttons (`actionAnchor(page, action)`), a form's submit,
  a proposal card (`proposal/<id>`), a component's frame
  (`component/<ext>/<id>`, the `custom-component-refused` slot), the
  branch picker. The failure is kept by the key, not the control, so one
  drawn again still shows it; pressing again clears it. A menu item, a
  launcher offer or a drag has no control left on screen: its failure is
  the toast's. Which recorded failures were shown beside their control is
  the runner's (`commands/actionFailures.ts` `InlineClaims`, with a 750 ms
  grace for a control drawn again); the toast (`useAlertToasts`) waits for
  those to settle and skips them, and a failure this window recorded is
  toasted even in the first moments after the window opens. No page,
  component or core screen keeps its own error state for a command, and
  an extension needs no error code: a component draws only a field error.
  The record is `recordOpError` / `reportOpError` (`opErrors.ts`) as
  `oxplow.ui.report_error` (with the failed run's command run record, which the
  daemon's error names, and an approval's proposal), and the dataset
  `v_op_error` — the client keeps
  nothing, so the list survives a reload and the agent reads the same rows
  (the always-on agent text and the `oxplow-codebase` skill say so, so
  "can you see that error?" needs no screenshot). The bell counts it
  (red), and the **Alerts page** lists it under Failed operations, each
  row expanding (`columns[].expand`, the `alerts-operation` page) into how
  it ended and its output, its Run column linking what recorded it (an
  approval's proposal, else the command's page, which lists its runs). Mark Seen runs `oxplow.op_error.mark_seen` (it
  stops being red), Dismiss `oxplow.op_error.dismiss`, "Clear failed
  operations" `dismiss_all`. A failure that isn't a person's command (a
  read, a load) uses `recordOpError` directly; the window-wide banner in
  `App.tsx` is only for loading the window, switching or making a stream
  and opening a file. A report, or a read of the list, that fails is
  logged with `logUi`, never recorded as another op error (it would loop).
- **Who caused an alert is one chip.** `SourceChip` (`kit/SourceChip.tsx`):
  an agent (the thread's title, opening the thread), you, an extension
  (its page) or a page acting for an agent, with the kind's icon. A page
  draws it with a `format: source` column (`{kind, label, uri?}`): the
  Alerts page's notices and failed reactions use it, and a proposal card
  shows it beside its title. An extension's "Needs your approval to run"
  row, while an agent's request to deploy it waits, points to that
  decision instead of asking twice.
- **The Extensions page shows the grant, not only the verdict.** Each
  row lists the extension's permissions, and what a deploy, roll back or
  enable would add is shown in the confirmation before it runs
  (`CommandConfirm` lists one line per added permission; `process` says
  that oxplow does not confine the program). **Roll Back and Remove are
  destructive, so they are on right-click** like the other row actions,
  and a row action that adds a permission asks inline, where the person
  clicked.
- **The Extensions page says what each script is given.** Under the
  row, one muted line per Starlark script that has services: its name, then
  the service titles ("Collector triage — Read the captured tree · Ask a
  model (needs `ai.compute`)"). A service the script uses without naming it in
  `needs` says "(not in its needs)". The install/update review lists the
  same lines above the impact report. `serviceLines` in
  `extensionRowModel.ts`.
- **Every `<button>` needs an explicit `type`.** HTML defaults
  `<button>` to `type="submit"`, which silently submits any enclosing
  form on click. Use `type="button"` for every action button; use
  `type="submit"` only on the form's primary action. Don't rely on
  the default — it's a tripwire.
- **Enter submits.** Any form with a primary action must submit on
  Enter from any single-line input or select when all required fields
  are valid. Use a real `<form onSubmit=...>` wrapper; the browser
  handles single-line Enter for you. For multi-line textareas, Enter
  inserts a newline and Cmd/Ctrl+Enter submits.
  **Exception: chat prompt boxes.** A chat thread's prompt box
  (`components/chat/ChatPromptBox.tsx`) follows the chat convention —
  Enter sends, Shift+Enter inserts a newline, Escape stops a running
  turn — because it is a conversation, not a form. While a turn runs,
  typing still works but Enter/Send do nothing (prompts are never
  queued).
- **Escape cancels.** Inline edit fields and inline-confirm pairs
  revert on Escape. The legacy modals that haven't migrated yet still
  close on Escape via their own keydown listener.
  A control that handles Escape (a form, a confirmation, Keep This)
  stops its propagation, so a container that also listens — the Answers
  strip collapsing — doesn't fire on the same key.
- **Disabled submit button when invalid** rather than erroring on
  submit. Show required-field hints inline.
  `SchemaForm` also takes `fields` (show only these top-level fields,
  in order, each optionally with a `label` and `help`; the rest keep their `initial` value and are still
  submitted), `fixed` (not drawn at all, submitted unchanged),
  `onCancel` (a Cancel button; Escape cancels in a create form) and `serverErrors` (a host's
  message per top-level field, under the field like a client error and
  cleared when that field is edited; one for a field not shown appears
  once above the submit button as `<prefix>-form-error`). Server errors
  never disable submit; client errors still do. All three are keyed on
  their content, so a re-read keeps what was typed.
  A command's refusal that names a field (`INVALID` with `field`, on
  `IpcCallError.field`; `fieldErrors`) is shown that way by every form
  that runs a command — a form page, a page's form action (`form: true`,
  in the tab modal — or a prompt strip when its form is one text field —
  never a modal; success closes it) and, through the
  bridge's `field`, a custom component's own form — never only in the
  error rail.
- **Autofocus the first input** in any inline edit / prompt strip
  when it mounts (and select existing text so the user can replace
  it with a single keystroke). A *page* that opens on its own (not from
  the person's own action) focuses its input only when nothing else has
  focus: one that mounts late — the New Session page as a thread loads —
  must not take the keystrokes of a launcher the person already opened.
  A form (`SchemaForm`) does this itself: as it opens it focuses its first
  field unless a text field, select or editor outside it has the focus.
  A terminal does the same when it is shown (`typingElsewhere`, one helper
  for both): one that starts as the person types a new thread's title must
  not blur that entry, which cancels itself on blur.
  The launcher starts a fresh query only when it opens, and
  takes the focus whenever it shows (on a fresh window that's once its
  stream has loaded, just after it opened): what a person typed is never
  wiped by data arriving. And it keeps the focus while it is open: when
  something else takes it from outside (a restored tab or terminal mounting
  as a reloaded window settles), the input gets it back on the next frame
  (`QuickOpenOverlay`'s `onBlur`); focus moving inside the launcher is left
  alone, and a click outside closes it first. If keystrokes are lost again
  after a reload, log `document.activeElement` in that `onBlur` to name the
  element that took focus. One that did: the New Session form's first
  field (a select), mounting a moment after the launcher opened; the
  Enter that opens the typed page went to that select and nothing opened
  (seen on a slow machine, "New Session" left as the title).
- **"Save and Another"** for repetitive-entry flows (see the New
  Task form): a form page declares `again: { label, keep }`, a second
  button that files and restarts the form with the `keep` fields (state,
  thread, parent, the list's own fields) carried over and the rest
  cleared, so a series of similar items isn't re-picked. Enter keeps the
  primary submit.

## Copy names things as a person knows them

- **No internal ids, codes or placeholders in what a person reads**.
  A thread by its title ("The agent in “Fix the cart”"),
  never `thr1`; a command by its label, its id only on hover; a
  capability by its title (`capability_title`), an area by its name
  ("Version control", `areaLabel`), not
  `vcs`; no plan codes ("(P5.E1)") in dataset docs (`dataset_docs_carry_no_
  plan_labels`); no `TODO:` scaffold text a person sees (Keep This's
  `my-pages` gets a real description); counts agree in number ("1
  note"); a status says what happened ("Recorded facts", not "0 rows").
- **The precise technical term, not a friendlier synonym.** oxplow's
  users are software developers, so UI copy uses the same terms the code
  and docs use — capability, extension, contribution, provider, scope,
  access, effect — with the meanings in
  [extensions.md](./extensions.md) "Terms". No "pieces", "plugins" or
  "add-ons" for them; a "provider" says which kind (an external provider,
  an AI provider) where the screen doesn't make it obvious.

## Agent proposals

- **Approving is the confirmation.** An effect's run that asks, or a
  handler's consent check (a deploy that adds permissions), waits as a
  proposal; its
  `ProposalCard` (`kit/Approvals.tsx`) shows what it would do, who asked
  as the **source chip** on the right of its first line (`SourceChip`,
  `proposals.ts` `sourceOf`: the agent's thread by its title, a page
  acting for an agent, or the extension whose effect it is), what it would
  change (a composite's commands) and Approve / Decline. Approve runs it as the
  person with no modal; a destructive one is tinted and its Approve is an
  `InlineConfirm` (the per-row destructive rule: one click arms, the
  second runs). A decision runs through the person's runner (below): a
  failed one is recorded and shows on the card, next to the buttons, kept
  by the proposal (`proposal/<id>`) so the card drawn again by a re-read
  still shows it; a proposal being run (an External command's claimed
  approval) stays in the list (`readPendingProposals`). Cards appear on
  the Alerts page, under Needs your decision. Testids:
  `proposal-<id>`, `proposal-approve-<id>` (a destructive one's:
  `proposal-approve-<id>-trigger` / `-confirm`), `proposal-decline-<id>`,
  `proposal-error-<id>`, `rail-alert-proposals`.
- **A proposal waits in Alerts**, with a toast and the bell to say so, and
  the agent's `run_command` result says it waits there, so the agent tells the
  person too. An agent session's page is only its terminal: there may be many
  sessions or none, so it is not where a decision lives.

## Menus a page or row gets from extensions

- **Order is fixed.** A page's nav bar's ☰: oxplow's own first (Add to Context and the standard actions, in their order — the same spot on every page),
  then the page's and its extensions' own sorted by label — an action, a
  **command about the page's resource at the top level beside them** (its
  `ui.group` makes no submenu in the ☰), or a submenu by its name that an
  action's `submenu` makes — then View as and the panels
  (`.context/pages-and-tabs.md` "The nav bar is core's"). Only the
  commands that apply to the ref are in a menu: one with an `about_when`
  its row fails (Reopen Session on an open session) is left out, not
  greyed. A row's right-click menu: Add to Context, the page's row
  actions, then a separator and one submenu per `ui.group` with the
  commands about the row's ref (`refCommandMenuItems`). A Board card:
  Move To, then the same tail. The Navigator's thread menu ends with the
  same tail, the commands about that thread. A submenu opens on hover
  and on click; a click never closes the one its hover opened. A submenu opens
  beside its item, else (a narrow screen) below it or above it, never over
  the item (`submenuPlace`). Each runs as any offer does (asking first
  when the command asks). Testids: a row menu's group
  `menu-item-ref-commands-<group>`, the ☰'s submenu of an action's
  `submenu` `menu-item-page-submenu-<name>`, a command in the ☰ (top
  level) or a row menu `menu-item-ref-command-<command id>`. A menu opens
  once the daemon has said which commands apply (`ref_commands`).

## A custom component

- A `component` node (an extension's own web component, sandboxed)
  carries no chip naming whose it is: no page shows where it comes from
  in its body; the page's About (☰) says. Its confirmations appear in oxplow (`CommandConfirm`
  below the frame), never inside the frame. When it can't start, a muted
  line says so and the page's table shows.
- A **custom page** (a page whose `view:` is one `component` node, `pages/PageComponent.tsx` `ComponentPage`)
  keeps oxplow's nav bar; a `size: fill` frame fills only
  the page body (the Work board), a `size: content` one is as tall as its content, with no border. Its title and actions are data the frame sends
  (`setTitle`, `setActions`) and core draws in the bar — never buttons of
  oxplow's look inside the frame for page-level actions. A form it asks
  for (`openForm`) is oxplow's tab modal, with Enter submitting and
  Escape closing as every form. Its own controls (the Work board's Show,
  Priority and Search) are the one case a page draws its controls: the
  component is the page, they are `role: view` params so the rail doesn't
  draw them twice, and a change still replaces the tab's entry as a
  filter's does. Its own menu (a card's) closes on Escape, a click outside
  or a scroll, and ↑/↓ move through it.

## A replaced component is named on hover, and falls back to oxplow's

- Where an extension's page stands in for a core component (the Board's
  cards — `Replaced`, P9.A1), the hover title says whose it is ("History
  graph by oxplow-bundled, in place of oxplow's own"); there is no chip,
  as it is jargon on a page. A custom component marks itself only when it
  is not oxplow's own (`by <extension>`, `CustomBadge`); the page's own
  chrome stays oxplow's. When the
  replacement can't load, oxplow's own component shows, under a muted
  line saying whose couldn't load and why — never an error instead of
  the page, and never the page's table. A person switches back for good
  with "Always use oxplow's own <component>" on Settings → Integrations.
  Testids: `replacement-<target>` (its `title` is the hover),
  `replacement-fallback`, `integrations-replacement-<target>`,
  `integrations-replacement-off-<target>`.

## Decorations are additive

- An extension's decorator adds a chip to a page's header (after the
  page's own) or a badge after a page cell; a page or row is complete
  without them, and a decorator that fails shows nothing. They're labels
  with an extension's name in their tooltip, never actions.

## Destructive actions

- **A button that runs a command asks when the command's spec does**
  (`SpecConfirm`, `apps/desktop/src/components/SpecConfirm.tsx`):
  never a second rule in the page — while the spec loads it asks.
- **Per-row destructives use `InlineConfirm`** at
  `apps/desktop/src/components/InlineConfirm.tsx`. First click on the trigger
  swaps to a `[Confirm] [Cancel]` pair in the same horizontal real
  estate. The Confirm button auto-focuses; Escape, a press outside the
  pair, focus moving elsewhere, or Cancel reverts. Focus moving to an
  element *around* the pair (the tab or row it sits in) doesn't revert
  it: WebKit, the desktop window's engine, doesn't focus a clicked
  button, so a click on Confirm moves focus to the nearest focusable
  ancestor first — reverting on that swallowed the click (the session
  tab's Close session did nothing in the app while Chromium tests
  passed). Check a focus-dependent control in the WebKit e2e project
  (`tests-e2e/specs/components/`). Examples in tree: Restore button on each
  file row in `SnapshotsPanel.tsx`'s detail pane; Delete button on
  `WaitPointRow.tsx`; Force-delete button in `BranchPicker.tsx`'s
  manage flow.
- **Non-row-anchored destructives fire immediately and surface an
  Undo toast.** Use `showToast({ message, onUndo })` from
  `apps/desktop/src/components/toastStore.ts`. The toast auto-dismisses after
  ~7s and the [Undo] button calls the supplied callback. Mount the
  `<UndoToastStack />` once near the app root (already done in
  `App.tsx`). When the action is genuinely irreversible (delete a
  task permanently) push a toast without `onUndo` so the user
  still sees confirmation feedback even if they can't undo. Don't
  block the renderer with a centered confirm modal.
  A command's toast (`commandToast.ts`) also carries an **Open** link
  (`showToast({ link })`) when the result names a thing (`result.uri`); a
  command with `ui.open_after` already opens its page, so it needs none.
  Undo shows only for a command whose run has an inverse (a git commit has
  none, so its toast has no Undo).
- **Closing an agent session's tab closes the session at once**, with an
  Undo toast: one click on its × runs `oxplow.agent_session.close`
  through `personCommands`, and Undo runs its inverse,
  `oxplow.agent_session.reopen`, which brings the tab back and resumes
  the saved conversation. Rename… is in the session page's ☰ menu; it sets
  oxplow's name for the session (the strip says so, and what clearing it
  falls back to — the harness's own name, shown as the placeholder), with
  an "Also rename it in <harness>" box only where the harness can.
- **A tab whose page holds unsaved edits says ●** before its label (a
  file, a knowledge page's draft — any page body that calls `useTabEditing`).
  File → Save (Ctrl/Cmd+S, `when: pageDirty`) saves the page shown
  through its own Save, and the tab cap never closes such a tab.
- **Closing a dirty file tab** is fire-and-undo: the close completes
  immediately and a toast offers Undo (which restores both the saved
  buffer and the unsaved draft, in the stream the file is in). See
  `window/useWindowTabs.ts` → `offerBack`.

## Actions that reach outside oxplow

Some actions do something oxplow can't take back or doesn't own: an
external provider's service is written to, a browser sign-in starts, an effect
runs again. The rule is the destructive one's — the person's second
click is the confirmation — plus saying what is about to happen.

- **A retry says what it might repeat** (P9.D4). Settings → Data →
  Delivery lists an effect's failed reactions with why they failed;
  **Retry** is an `InlineConfirm` whose title says a step outside oxplow
  may already have run and that retrying sends it again
  (`reaction-retry-<effect>-<event>-trigger` / `-confirm`).
- **A count a person should see comes before the confirming click**
  (P9.D5). A command's confirmation shows its summary and input, not
  something computed; so **Backfill…** on a deployed effect's row first
  reads the plan (`oxplow.effect.backfill_plan`), says how many events the
  effect never reacted to and that it may call outside oxplow for each,
  and offers "Run on N events" beside Cancel. Escape cancels; nothing to
  do says so, with Close (`effect-backfill-<key>`,
  `effect-backfill-ask-<key>`, `effect-backfill-run-<key>`).
- **Signing in happens in the person's own browser** (P9.B3). A
  credential obtained by signing in has no value box: its row shows
  where it stands ("Not signed in", "Signed in", "Signed in until …",
  "Sign in again: …"), **Sign in** / **Sign in again**, and **Sign out**
  (an `InlineConfirm`) when signed in. Sign in opens the service's page
  in the system browser — never oxplow's in-app window — and the row
  says "Finish signing in in your browser…" until oxplow hears how it
  went; a failure is shown on the row (`sign-in-<instance>-<name>`,
  `sign-in-button-…`, `sign-out-…`).
- **Adding an instance is a small form under the list** (P9.B6): the
  external provider (a select only when there is more than one), a name, and
  whose it is ("This project's" / "Mine, in every project"). Enter adds,
  Escape clears, and what's wrong with the name is said before Add can
  be pressed. **Remove** is an `InlineConfirm` on a named instance; an
  external provider's own instance is turned off, not removed.

## Links open where you ask them to

Any link that resolves to a page — knowledge page, task, file, directory, commit —
supports the browser conventions: **Cmd/Ctrl-click or middle-click opens
it in a new tab**, plain click navigates in place. **A right-click on any
link opens the link's menu**, about the link's target, in this order: Open,
Open in new tab, Add to Context (the target, not the row), Open In ▸ (a
file, directory or web URL), Copy link, then the commands about the target
(Git ▸ for a file, the extensions' groups: `ui.about`, asked as the menu
opens). Menu / Shift+F10 on a focused link opens it too. One builder makes it,
`linkMenuItems` / `linkMenuAtOpen` in `tabs/linkMenu.ts`, and `RouteLink`
opens it, so every link (a table cell, an item, an icon, a source chip, an
open-page arrow) has it; a markdown link starts with the same head
(`linkHeadItems`) and adds its Copy of the path, SHA or id. Inside a page's
row, the right-click on the link to **what the row is about** (`rowRef`) is
one menu: that link's Open, Open in new tab and Copy link, then the row's
whole menu (below), so a file's name on the Files page offers Rename and
Delete beside Open In ▸ and Git ▸ (`rowLinkMenu`, RouteLink's `rowMenu`).
A right-click on any other link in the row is that link's menu alone. The terminal and Monaco keep their own menus.

The rule that keeps this honest: every page-bearing link resolves
through one `linkRef(parsed)` and one `openRef(ref, { newTab })` call
(`components/Markdown/links.ts`, `followLink` and `linkMenu`, which the
markdown viewer and editor both use). Per-kind click branches are
how it drifted before — task links honoured the modifier while file,
directory and commit links silently ignored it. A new link kind
gets the behaviour by being added to `linkRef`, not by growing
another branch.

## Open In ▸ for paths and URLs

A file, directory or web URL has one **Open In ▸** submenu in its
page ☰ menu and in resource context menus. These include a markdown link,
the editor, a stream row in the Navigator, a project row in the launcher,
and a page's row
that names a file, a directory or a web URL (`rowOpenInRef`: a `file`
link, a `page` link to one, or a `diff-at` link whose newer side is the
working copy, as the changes lists have). In the terminal, it is for the path or
URL under the pointer ([terminal.md](./terminal.md)). One builder makes it, `openInMenu` /
`openInForRef` / `openInForPath` in `apps/desktop/src/openIn.ts`. A new
surface calls it and adds nothing of its own.

| Target | Items |
|---|---|
| A file on disk | Reveal in Finder (Show in Explorer, Show in File Manager), Default App, Terminal (its folder) |
| A directory on disk | Reveal in Finder (…), Terminal |
| A web URL | Browser |

- **Only what applies shows.** Reveal and Default App need the files on
  this machine (`filesAreLocal()`: a shell window on a project folder
  here, never a page a host served or a window on another machine's
  host). A file at another revision or on another filesystem is
  not on disk. Terminal opens in this window's stream, so another
  stream's row and the launcher have none. With no item left there is no
  submenu.
- **The OS names the file manager** (`platform.ts` `revealLabel`).
- **The shell does the OS part** (`reveal_path`, `open_path`):
  Default App never runs a program.
- **Terminal** runs `oxplow.terminal.open { stream, dir }` and shows the
  new terminal.
- A failure goes to the error toast (`recordOpError`).
- **Extensions add links.** `links:` (a pattern and a URI) make text a
  link in the terminal and markdown, with the same menu
  ([extensions-manifest.md](./extensions-manifest.md) `links`).
- **Extensions add their own.** A command about the link whose `ui.group`
  is `Open In` joins after oxplow's items (`withLinkOffers`; the link's
  other commands keep their own groups): [extensions-slots.md](./extensions-slots.md)
  "Links: `url` and `path`".

## Open In ▸ Files for files and folders

A working-copy file or folder of the window's stream (not the root, not
at a revision or on another filesystem) has **Files** first in its
Open In ▸, in the same menus (`filesItemFor` and `withFilesItem`,
`openIn.ts`: added by `withLinkOffers`, the page ☰ and the editor; a menu
with no Open In ▸ of its own gets one for it). It opens the Files page with
`reveal` set to the path: the folders above it open, its row is marked and
scrolled into view. The Files tree's own rows (the Directory page,
`FILES_TREE_PAGE`) leave it out: they are where it leads. The file
actions themselves (New File, Rename, Delete) stay the Files page's.

## Git ▸ for files and folders

Beside Open In ▸, the same menus of a working-copy file or folder
(not the repository root, not a file at a revision or on another
filesystem) have one **Git ▸** submenu, from one builder: `gitMenu` /
`gitItemFor` in `apps/desktop/src/gitMenu.ts`, added by `withLinkOffers`
(`openIn.ts`), the page ☰ (`PageMenu`) and the editor. It holds what git
does with **that path** only. The repository's operations (push, pull,
branches, commit) stay on the Git page and the menu bar.

| Item | Shown when |
|---|---|
| Annotate with Git Blame (a file: opens the editor with `#blame=1`; in the editor it toggles) | tracked |
| Show History (`git-history` narrowed by `path`; a folder's: the commits under it) | tracked |
| Show Diff (a file: `git:HEAD` → working; a folder: Uncommitted Changes) | it, or something under the folder, is changed |
| Compare with… (a file) | tracked |
| Rollback… | it, or something under the folder, is changed |
| Add to .gitignore | untracked |

- **What applies is read as the menu opens:** one `vcs.status`
  (`GitMenuHost.status`, set by `App`). A stream with no VCS gets no
  Git ▸.
- **The dialogs dock over the tab area** (`components/Git/GitDialogs.tsx`,
  drawn once by `App`, opened through `gitDialogStore.ts` from any menu, for
  one stream: the window showing another one closes them):
  - **Compare with…** has one search over the branches, the tags and the
    file's last 30 commits (`compareChoices`). Arrows move, Enter picks,
    and typed text that matches nothing is offered as a revision of its
    own (`HEAD~3`). It opens the diff, that revision → working.
  - **Rollback…** is a checklist of the stream's changes by folder, with
    the target (or the folder's files) checked, Select All and Select
    None. A name opens its diff, and an untracked file says rolling it
    back deletes it. **Rollback N Files** runs `vcs.discard`; the dialog
    is the confirmation.
- **Extensions add their own:** a command about the file whose `ui.group`
  is `Git` joins after oxplow's items (`mergeGroupOffers`).

## A page changes its own view, it doesn't open itself

A filter, a mode, a pick or "Show every snapshot" on a page is that page at
another view: it writes its view params (`useViewParam`, `useViewSelection`,
`.context/pages-and-tabs.md` "Page state"), and the page stays mounted —
its scroll, open groups and drafts stay. A filter (a toggle such as
"Show every snapshot" too) replaces the tab's entry; a pick or a step the
person will want Back from (another Settings area, another diff endpoint)
pushes one. A mode is a
param, never a second page name. A list's cursor (↑/↓ before Enter) is
not a pick and isn't in the address.

## Hover reveals, click rearranges

**A finger holds where a mouse hovers.** A press and hold (400 ms) on an
icon-only control (a `title`, an `aria-label` with no text of its own or
only a glyph like ×, or a label cut short) shows its label in a bubble
above it (below it near the top of the screen), and the press then does
nothing more (`touchHints.ts`, one listener for the page, touch presses
only). After a hold that showed a hint or a menu, what the browser sends
at the lift (mousedown, mouseup, click) is the hold's, until 400 ms after
the lift; a drag ends that. Android's own long press may come before or
after 400 ms: when it comes first no hint draws over its menu. A menu closes
on a `pointerdown` outside it, never on the lift's mouse events. Only a
scroll of what holds the finger ends the hold. So an
icon button's `title` is enough on a tablet too; never put a control's only
explanation anywhere a finger cannot reach.

**A long press is a right-click.** A finger held still for 550 ms is a
`contextmenu` at the finger (`touchHints.ts`), so every menu of the page
opens by touch with no code at the site; Android's own long press counts
instead when it comes first, and one press opens one menu (a Menu key
after the press opens its own). No long press menu starts inside an open
menu: a slow tap on an item is a tap. On a touch screen controls and rows
take no text selection and no OS callout (`index.html`), so the press stays
the page's. Text fields,
rich text and the code editor keep the OS's own long press (select, paste;
the editor has its touch bar). A long press on a link opens it in a new tab,
as its right-click does. A menu draws `data-oxplow-menu` on its root, so the
hold's hint bubble gives way to it.

**Escape closes the topmost layer only.** A menu closes itself; a field
that takes Escape (an inline title) prevents its default; a `Slideover`
under them closes on Escape only when neither did (`Slideover.tsx`). A full-width page's Details drawer, an expanded section and the Contents
menu follow the same rule (a menu has `data-oxplow-menu`, a field that took
the key has `defaultPrevented`: the param editors in `kit/ParamControls.tsx`
prevent default on the Escape they take; `kit/openLayer.ts` is the check); the drawer is its own component in `tabs/Page.tsx` rather than a
`Slideover`, because a `Slideover` is `position: fixed` over the whole
window with a backdrop and the drawer floats over the page's body only,
below the nav bar.

**Nothing is only on hover.** Where there is no hover (`@media (hover:
none)`), what a rule shows on hover is always shown: one block in
`apps/desktop/index.html` next to the hover rules (the blame and link
kebabs, a section's Copy / Add to Context, a code block's Copy). A new
hover reveal is added to that block. Content that exists only as a tooltip
is text on a coarse pointer (`useCoarsePointer`):

- A section's `help:` is a line under the heading, not the `?` icon's
  `title`.
- A tap on a cut table cell shows its whole text; another tap cuts it again
  (`data-expanded`). A tap on a link or button in the cell is the control's.
  A hold does not do this: the cell's `title` is its own text, which the
  hold hint skips.
- The agent dot's question needs nothing more: the dot has a `title` and no
  text, so a hold shows it ("Waiting on your answer: ...").

> **These rules are enforced by code, not just written down here.** The
> open/close state machine for a slide-out glyph strip lives in
> `apps/desktop/src/components/useSlideoutStrip.ts`, with the shared
> bottom-pinned toggle in `SlideoutChevron.tsx`. Both the far-left
> `Navigator` (streams + threads) and the Terminal page's
> `TerminalTabStrip` run on it. **A third strip adopts the hook — it does
> not hand-roll a fourth copy of the timer, the listeners, and the guard.**
> The terminal strip was hand-written "modeled on the far-left Navigator"
> and inherited every one of the bugs below, which is why the behavior is
> now shared code rather than a convention.

- **Hover must never open anything that occludes an adjacent panel.**
  Hover is involuntary — the pointer crosses your component on its way
  somewhere else. So it may reveal information *in place* (a tooltip, a
  highlight, a row's hidden affordance), but expanding a surface over a
  neighbor requires an explicit click. The Navigator learned this the
  hard way: its 280px panel opened on a zero-dwell `mouseEnter`
  and covered ~92% of the rail HUD immediately to its right, so simply
  drifting left on the way to a rail row buried the row you were aiming
  at. A dwell delay only makes an involuntary action *slower*, not
  voluntary — the fix was moving the expansion onto a click and leaving
  hover with the tooltip.
- **Never gate a control on hover alone.** Whatever hover reveals needs a
  click/keyboard route too, and an affordance that's visible before you
  hover. Corollary: an expandable strip needs a persistent chevron, not
  just a clickable dead zone — dead space evaporates exactly when the
  list is long, which is when you most need the panel.
- **Closing on pointer-leave is a geometric test, not `mouseleave`.** An
  absolutely-positioned panel that covers a sibling is still inside its
  own wrapper's DOM subtree, so the wrapper's `mouseleave` never fires
  while the pointer is over the covered region — the panel strands itself
  open on top of the thing it's covering. Compare the pointer against the
  panel's `getBoundingClientRect()` on a document `pointermove` instead.
  Keep a short grace delay (~180ms) so crossing a seam doesn't snap it
  shut.
  **Only after the pointer has been in it.** A panel opened from somewhere
  else (the title bar's stream name, above the Navigator) starts with the
  pointer outside; counting that as "left" flashed it open and shut on the
  first mouse move. `useSlideoutStrip` arms the passive close once the
  pointer has entered the panel.
- **Passive closes yield to an in-flight form; explicit ones don't.**
  Pointer-leave and background-click must not discard a rename or a
  half-typed new-item entry. Escape, the collapse control, and a press
  outside the surface are the user actively dismissing — those go
  through.

## Per-row actions (right-click menus)

> **A page row's menu opens on a right-click; a table row also has a ☰.**
> Every row a page draws (a table, list, board, tree, timeline, steps,
> hunks, detail or sections row) opens its whole menu on a right-click
> and on Menu / Shift+F10 when focused: Add to Context, the page's row
> actions (`row: true`), Open In and the commands about what the row
> links to. A right-click on the link to what the row is about adds that
> link's Open, Open in new tab and Copy link before the row's menu; a
> right-click on one of the row's other links is that link's menu instead
> (Open, Open in new tab, Add to Context of its target, Open In, its
> commands: "Links open where you ask them to"), so a row linking two
> files still offers each file's Open In from its own link. A row is about what it links to only when its links name one
> thing (`rowNamesOneThing`, `viz/vizModel.ts`): a row linking two
> different files (an import's file and the file it imports from) gets
> no Open In and no commands, and Add to Context adds the row as text,
> since picking one would be a guess. Only a table row ends in a ☰ button that opens the same menu
> (lucide `Menu`, `rowMenu.button` in `viz/VizView.tsx`, testid
> `viz-row-menu-<i>`, label "Actions"), so a touch screen reaches a
> table's actions. A table row whose menu would hold only Add to Context
> (no row action offered to it, nothing it names to open or ask commands
> about, no touch select or move) draws no ☰, and a table none of whose
> rows has one has no column for it (`rowMenu.has`): a ☰ for one entry on
> every line is noise, and the right-click (a long press on touch) still
> has Add to Context. The other rows draw none: a ☰ on every line of a
> tree or a dense list (the Git panel's files) was more chrome than
> content. **A chart mark that draws a row (a bar, a line's point, a
> treemap or flame node, a matrix cell, a span) has the row's menu too**,
> on a right-click and, when focused, on Menu / Shift+F10
> (`components/charts/chartMarks.ts`, `rowMenu.mark`). A mark takes focus
> when a click on it does something or its menu holds more than Add to
> Context (`isControl`, the ☰'s rule); any other has the right-click alone.
> A folder a treemap's paths imply and a graph's node are no row (a
> graph's rows are its edges), so they have none. A primary form action has no
> icon of its own: the row's click opens it and the ☰ holds it. Surfaces that are not page
> rows (the Navigator, tab strips, the terminal, dashboard tiles,
> selected text) keep their right-click menus below; a page's body has
> none (its ☰ in the nav bar holds it all).

- **On a touch screen, a page-layer menu also has a ☰.** A finger's long
  press opens any right-click menu (`touchHints.ts`), but nothing shows it
  is there: a backlink row and a dashboard tile (on a line above it) draw a `MoreButton`
  (`components/MoreButton.tsx`) that opens the same menu below itself,
  only for a coarse pointer (a mouse keeps the row's space). Desktop chrome
  the tablet shell replaces (tab strip, rail, Navigator) gets none.
- **Outside page rows, right-click opens a row's menu.** The shared hook is
  `apps/desktop/src/components/useRowContextMenu.tsx`:
  - `useRowContextMenu(items, header?)` — bind the items when the row is
    its own component; spread `onContextMenu` / `onKeyDown` and render
    `{menu}`. `header` titles the menu with what it acts on
    (`context-menu-header`) — the Navigator heads every stream / thread
    menu with its name, since a strip glyph shows only initials.
  - **An item has one menu wherever it shows.** Each stream's and
    thread's menu is built once, by the window's `useStreamThreadMenus`
    (`window/useStreamThreadMenus.tsx`: `streamMenu` / `threadMenu`, and
    the flows they start: rename, add a thread, remove a stream), so any
    shell has them. The Navigator binds them to both the strip glyph and
    the panel row and draws the flows in its panel; an action whose inline
    field lives there opens it (`reveal`). A surface outside the stream
    list that names a stream or thread (the title bar) asks for the menu
    over `navigator-bus` (`requestNavigatorMenu`) rather than building its
    own; New Thread… asks over `new-thread-bus`.
  - `useContextMenu()` — call once in a parent that renders rows in a
    `.map()` (a per-row hook can't run there); each row does
    `onContextMenu={(e) => open(e, items)}` and the parent renders
    `{menu}` once.
  Both open the same `ContextMenu` popover with the same `MenuItem[]`
  payload. Some surfaces (Plan task rows, the blame gutter)
  instead keep a single parent-owned `ContextMenu` and have each row's
  `onContextMenu` call an existing `onOpenMenu({…, x, y})` opener — pass
  the cursor coords (`new DOMRect(clientX, clientY, 0, 0)` when the
  opener wants a rect).
- **Keyboard parity is required** — right-click is mouse-only, so the
  hook's `onKeyDown` opens the same menu on the **Menu key / Shift+F10**
  for the focused row. Wire it on focusable rows; keyboard-first users
  must never need the mouse. (A page row also covers this with its
  actions' `key:`s.)
- The `ContextMenu` popover renderer at
  `apps/desktop/src/components/ContextMenu.tsx` is unchanged. Prefer the
  hook over a raw `onContextMenu` so suppression + keyboard parity stay
  in one place.
- **`menu-item-<item.id>` testids** stay on every button inside the
  shared `MenuList` — the `MenuItem.id` becomes the testid suffix
  (e.g. `menu-item-task.delete`, `menu-item-task.rename`). To drive a
  row menu in a test, dispatch `contextMenu` on the row (e.g.
  `fireEvent.contextMenu(getByTestId("navigator-thread-row-<id>"))`)
  then click `menu-item-<id>`.
- Close on outside click, scroll, window resize.
- **The native WKWebView context menu is globally suppressed as a
  backstop.** `installContextMenuSuppressor()` (in
  `apps/desktop/src/context-menu.ts`, mounted once from `App.tsx`) cancels
  the OS-default right-click menu (Look Up / Translate / Copy / Share /
  Inspect Element / Services) so it never leaks on bare surfaces that
  have no row menu. (Row menus cancel it locally and open ours.) It
  exempts text inputs / textareas, contenteditable (Tiptap), Monaco
  (`.monaco-editor`), and the terminal (`.xterm`) so right-click
  copy/paste and the editor's own menu still work there. The decision is
  a pure `shouldSuppressContextMenu` predicate over an
  ancestor-descriptor chain (unit-tested without a DOM); add new exempt
  surfaces there.

## Actions are data; core draws them

- **A page's actions are `PageAction[]`** (`src/kit/actions.ts`), drawn in
  the nav bar by core — never a page's own buttons in its chrome. The bar
  shows only the primary action and the `prominent` ones as buttons; the
  rest are items of its ☰ menu, so the bar stays short whatever a page and
  its extensions add. Mark an action prominent only when it is what a
  person comes to the page to do (a list's New). A button with an `icon` is the icon alone, its
  label the hover; give a prominent action one when the icon says it
  plainly. Any other action's hover is only the page's `help:`, for a
  person, and only when the label doesn't say what it does — never the
  command's agent-facing summary. A section's actions are `PageAction[]` too, at its heading. A
  primary action is the accent button; one per place.
- **A page's title is in the nav bar, always**, with its icon; the body
  starts with its first section and draws no heading of its own. A long
  title ends in an ellipsis and the full text is its hover.
- **A section is a heading over a rule**, no box (`kit/Section`). A card
  is a dashboard tile's, not a page section's. Every section has a title
  (it is its Contents entry); a heading that would look wrong is hidden
  with `hide_title: true`, never left off.
- **A page about one thing opens with "About"**: its first section is
  the thing's own facts (a `detail`, its message or description as the
  `lead` paragraph), titled About, never the thing's kind ("Commit",
  "Task") — the nav bar already says what it is. A fact that is one of
  the thing's own goes in that list as a row (a commit's parent), not in a
  section of its own; one that holds only sometimes (a merge's second
  parent) is a row with a `when`. A fact about the page as a whole, not
  the thing (the branch a history is of), is the rail's, in a `rail:`
  tree titled About.

## Proposals are drawn once

An agent's pending proposals are drawn by the kit's `Approvals`
(`src/kit/Approvals.tsx`): `ProposalCard` is its card, `ProposalList` draws
proposals a page already read (Alerts, a Settings row's compact card) and `Approvals` reads them itself, which is what
`viz: approvals` renders. A page never draws its own Approve / Decline; it
mounts the kit's, so a page moving to the kit's viz (`viz: approvals`, params
`thread` / `setting`) changes where the cards sit, not the cards.

## Collapsible page sections

- **A page with stacked sections gets them from the shared primitive**, not
  hand-rolled state — three parts in
  `apps/desktop/src/components/CollapsibleSections.tsx`: `CollapsibleSections`
  (state provider) and `SectionCollapseControls` (the Expand all / Collapse all
  pair); the section itself is the kit `Section` with `collapsible` (and
  `defaultCollapsed`), which reads the provider through `useSectionCollapse`.
  Pure state + persistence live in the sibling `sectionCollapse.ts`
  (unit-tested). Adopters: none now the Metrics page is a page (a grouped page list folds its headings itself).
- **The page places the controls; they are not pinned above the sections
  .** `SectionCollapseControls` reads state off context, so it can render
  anywhere under the provider. Recorded Metrics puts it in the **details rail**
  beside the filters — the rail is the page's control panel (a page's
  too: "A page's controls are in its rail"). It **self-hides**
  when no sections are registered (loading / empty), rather than showing two dead
  buttons.
- **The provider renders `children` bare — no wrapper element — on purpose.** It
  wraps the whole `<Page>` so context reaches *both* the rail and the body
  (`rightRail` is created by the page but rendered inside `Page`'s subtree, and
  context follows the render tree, not the creation site). Any wrapper here would
  sit between the tab body and the page chrome's `height: 100%` column and break
  it.
- **Still NOT a `Page` prop.** `Page` is chrome: it renders `children`
  opaquely and has no idea what sections exist, so a page-layout flag couldn't
  draw the controls without the sections registering themselves anyway — the flag
  would only say "the thing I'm already doing is allowed". The page composing
  `<SectionCollapseControls />` where it wants is simpler and more flexible.
  (Note this is *not* the `Page` `actions` slot either, which would land the pair
  in the rail's **panel header** rather than in the rail body.)
- **Sections default to expanded**; only the *collapsed* set is stored
  (the tab entry's history state, `useHistoryState`: Back and a restart bring it back), so a newly added
  section appears open with no migration. A section with `defaultCollapsed`
  is the mirror: it starts closed and only the ones the person *opened* are
  stored (beside the collapsed ids). Expand all /
  Collapse all handle both kinds.
- **A page tree's branches**: one the result nests is open by default
  (the closed ones, by the row's id or path, are history state); a lazy branch
  (`tree.lazy`, a folder loaded on demand) is closed by default and the
  opened ones, by the row's id, are history state — a folder left open
  under a closed one stays open for when its parent opens again. A lazy
  branch's row opens on a plain click or Enter; the disclosure ▸ works on
  every branch; a link or control in the row, Cmd/Shift-click marks and
  the right-click menu keep their meaning.
- **Don't reconcile stored ids against the rendered ones** — the opposite of what
  the rail does for its section ORDER. A page's own filter (Recorded Metrics'
  search) can drop a section entirely; it must come back still collapsed.
  Equally, Expand-all / Collapse-all act **only on what's rendered**, so a
  filtered-out section's state is never silently rewritten.
- **The toggle lives inside the `<h2>`**, not instead of it — the heading stays a
  heading for the document outline, and a real `<button>` gets keyboard
  activation for free. `aria-expanded` reflects state.
- Labels + testids match `HierarchyView`'s existing tree toolbar: sentence-case
  "Expand all" / "Collapse all", `<prefix>-expand-all` / `-collapse-all`, plus
  `<prefix>-section-toggle-<id>` / `-section-body-<id>` / `-group-<id>`. An
  all-button is **disabled when it would do nothing**.

## Selecting text on any page

Selected text is added from the right-click menu, everywhere: nothing
floats over a selection. A right-click on a page's selected text opens
**Copy** and **Add Selection to Context** (`useSelectionContextMenu`, no
page flag), ahead of a row's own menu; a right-click off the selection is
the row's as before. Editors, diffs and the terminal have the same entry
on their own menus, so the page's menu skips them. It opens the note
prompt, and the item, with the person's optional note, goes with the
thread's next prompt (`.context/agent-model.md` "The context basket"). A
draggable row can't be drag-selected, so it carries **Add to Context** on
its right-click menu.

## Dock panels

- A dock icon toggles its panel. Only one panel is open at a time.
- The panel takes focus when it opens. Escape closes it, stops the event
  there, and returns focus to its icon. The header × does the same.
- A panel keeps its state in stores, not in the open body. Closing
  unmounts the body, and opening it again shows the same data.
- Drag the top edge to resize. The height is remembered.
- Opening a page from a panel (an "Open … page" link, a Review) closes
  the panel: the page would be behind it. `DockPanel` does this for every
  body through the `onOpenPage` it hands down.
- A badge shows a count only. It does not replace the panel's own list.

## Keyboard

- **A list driven from an input uses `useListNav`** (`src/kit/useListNav.ts`):
  ↑/↓ move the cursor, Enter takes the row under it, Escape is the page's
  (clear the filter), the pointer moves the cursor too, and focus stays in
  the input (`aria-activedescendant`). Don't hand-roll another.
- **Every page table and list is keyboard-driven the same way.** Focus the
  table (Tab, or click a row) and ↑/↓ move the cursor (`data-cursor`, drawn
  while the table has focus); a row that takes the focus is the cursor's, and
  the arrows take the focus along. What an expanded row shows has rows and
  keys of its own, which are never the outer row's. A tree has the keys that act on its focused
  row (Space, a row action's `key:`), not the arrows. Enter opens the cursor row's first link — with
  the column's rows as the opened page's origin — or, when the row has no
  link, runs its first row action. A row that picks a param (`select`) keeps
  its own Enter; keys typed into a control in a cell stay the control's.
- **Shortcuts are commands'.** A shortcut is a command's `ui.shortcut`
  (`.context/commands.md` "Offering a command to a person"), shown on
  its menu item when it has a `ui.menu` place; there's no separate key
  table.
- **Moving through a tab is the browser's keys, not commands.** Cmd+[ and
  Cmd+] are Back and Forward; Alt+↑ and Alt+↓ are Up and Down the list the
  page was opened from; Cmd+Shift+V is the next mode (`tabs/navigationKeys.ts`, the global handler in
  `App.tsx`). They don't fire while focus is in a field, a select, a
  contenteditable or Monaco.
- **A URI's modes swap from the nav bar in one click.** When several pages
  can draw it (a README's Editor and Markdown, a CSV's Table), the bar
  draws them before the action buttons as a segmented control up to
  three, the one drawing pressed, and as one button named for the
  current mode that opens the list beyond that (`tabs/PageModes.tsx`):
  short titles, never an icon per mode, since the modes are extensions'
  pages with their own titles. The ☰'s View as and the rail's View as
  keep the same list.
- **A page's view is its tab's, and Back follows what you did.** A
  filter change (a range, a search, a toggle) replaces the tab's entry:
  it adds nothing to Back, as a filter bar doesn't. Picking a row (a
  column's `select`) adds an entry: Back un-selects and Forward
  re-selects, as in a mail client. Core decides by the param's role; no
  page chooses. The page doesn't remount for either, so nothing flashes
  Loading and its open sections stay open. A bookmark is of the values
  shown: change a filter and the star goes off; set it back and it's
  on. Closing the active tab shows the most recent other one.
- **The native menu is renderer-driven.** `App.tsx` pushes the menu
  snapshot to `set_native_menu` (built in
  `crates/oxplow-tauri-ipc/src/commands/menu.rs`); macOS shows the
  native bar; everywhere else (another OS, or any browser: one on an iPad
  or a Mac has no native menu) draws the in-window `Menubar`. (There is
  no `isElectron` gate any more — that was dead post-Tauri code.) The
  builder supports **nested submenus** via `MenuItemSnapshot.submenu`;
  dynamic entries (e.g. File ▸ Open Recent ▸ `<project>`, built by
  `buildNativeMenuSnapshots`) use free-form ids like
  `project.openRecent:<path>` that the `menu:command` handler matches by
  prefix rather than going through the menu's items.
- **The macOS application submenu is added in Rust, not the snapshot.**
  `build_menu` prepends a `#[cfg(target_os = "macos")]` "Oxplow"
  submenu of `PredefinedMenuItem`s (About / Hide / Hide Others / Show
  All / Quit) before the renderer's groups, because on macOS the first
  submenu always renders bold under the app name — without it the File
  group lands there and there's no visible Quit. These items are
  OS-standard and state-free, so they stay out of the snapshot (and out
  of the off-Mac in-window `Menubar`).
- **The File menu keeps creating and opening apart**: `New
  Project…` (`project.new`) is the only command that initializes a
  folder — it picks a dir, makes it a project (`.oxplow/project.yaml`), and opens it in a new
  window. `Open Project…` / `Open Project in New Window…` / `Open
  Recent` only ever open a folder that already is a project; an
  uninitialized dir errors with a message pointing at New Project…
  rather than silently running first-run setup. The `<Launcher>` mirrors
  the pair (`launcher-new-project` accented, `launcher-open-project`
  secondary). Don't reintroduce an "open initializes it for you" path.
- **The menu bar is File and Edit only** (decided 2026-10-07): the
  offers with a `ui.menu` place (New / Open Project…, Save, Quick Open…
  in File; Find in Edit), beside the native Edit roles (`menuBar.ts`). Every other command is a **search command** — the
  command bus's offers (`commandOffers`: Pull / Push Changes, New Task…
  (⌘⇧N), New Dashboard…, New Stream…, New Thread…, Commit Changes…, New
  Page with Your Agent…). **Pages aren't commands:** the View / Git /
  Tasks "Dashboard" items that only opened a page are gone — the
  launcher lists every page as a page row. Pull / Push run as background
  tasks (failures record an op-error and a "Show details" toast); Commit
  opens the Git page's commit slideover (its `commit` form).
- **Common muscle memory:** Cmd/Ctrl+S save, Cmd/Ctrl+F find,
  Cmd/Ctrl+P quick open, Cmd/Ctrl+Shift+N new task. Don't
  collide with these.
- **Rows: marks, drags and keys** (every page row viz; Tasks and Backlog are pages).
  Cmd/Ctrl+click toggles a row's mark, Shift+click marks the range
  from the last row clicked, Space toggles the cursor row, Escape clears
  the marks, a plain click clears them. A marked row has a stripe and a
  tint (`[data-marked]`). While rows are marked the marks bar ("N
  selected", the bulk actions, Clear) stands in for the page's buttons.
  Dragging a marked row drags every marked row. A drop's place shows as a
  line above or below the row, or the row or group outlined
  (`[data-drop]`). A row action's `key:` runs it on the cursor row (or
  the marked rows). A drag action runs only on a drop or, on a touch screen,
  its Move items below: it is never a row's click, key or bulk button.
  On a touch screen (no Cmd or Shift), where the page has a bulk action,
  a row's menu has **Select** (Unselect when marked), and while rows are
  marked a tap marks or unmarks a row instead of opening it; Clear ends it.
  A finger's drag is unreliable (a long press is the menu), so on a touch
  screen a row's menu also has the drops a drag would make (`movePlaces`
  in `viz/rowInteract.ts`): **Move Up**, **Move Down**, **Move Into Row
  Above** (where a drop onto a row nests) and **Move To ▸** another group
  or board column, each only where a drag action takes it (a step only
  where it names `before`, `after` or the order), for that row alone. In a
  `depth` list a step is among the row's siblings (`siblingsOf`): a parent
  passes its children whole. A dashboard tile's menu has **Move Earlier**
  and **Move Later**, for a mouse too.
  Marks are per page and kept in the entry's history
  state, so Back keeps them. A dashboard's row tiles (`tile:`) are rows
  too: focusable, right-click and the Menu key open their row actions,
  `key:`s run them, and they drag where a drag action runs, the place
  shown as a bar in the grid gap beside the tile (a drop on the grid's
  background puts it last). Tiles take no marks.
- **A parent row folds its children (`depth` rows).** A row the next row is deeper than shows ▾ / ▸; it folds every deeper row after it away until the next row as shallow as itself. Folds are per page and kept in the entry's history state, like groups'.
- **One launcher is the single discovery surface.** There is exactly
  one way to find pages, commands, files, and content: the launcher
  (`QuickOpenOverlay`), opened by **Cmd+P** (its `file.quickOpen` menu
  command) and the rail **Search…** button. That is its **only**
  shortcut — the old Cmd+K / Cmd+Shift+F aliases were removed:
  one door is clearer, and Cmd+P is the established dev quick-open
  reflex. There is no separate command palette or find-in-files overlay.
  The **Search** page is the launcher's own continuation, not a second
  door: only the launcher's More results (Cmd/Ctrl+Enter) opens it, with
  the query typed there. Do **not** add a new modal/overlay for
  discovery, and don't re-add alias shortcuts; extend the launcher. See
  `.context/pages-and-tabs.md` → "One Search".
- **Launcher search behavior (the pass).** `searchSite` from the first
  character (a 60 ms pause), one search per group, in a fixed order:
  **Pages**, **Actions** (commands that can run now), **Files** (by name),
  **Search** (every other kind, and files by contents), then **More
  results…**. Inside a group the backend's ranking holds (`search_rank`:
  exact name or id, then the name starts with the query, then words
  starting words of the name, then words inside it, then the title, then
  the body). Files are the current stream's; tasks and knowledge belong to
  the project. "No matches." shows only once the search for the query has
  answered.
  Keyboard: the cursor starts on the best match (`firstPick`), ↑/↓ move it
  (scrolled into view), **Tab/Shift+Tab jump between sections**
  (`nextSectionIndex` — category headers in the start menu, groups while
  searching), Home/End → first/last row, Enter takes the cursor's row,
  **Cmd/Ctrl+Enter opens the Search page** for what is typed.
- **The launcher is the main keyboard lever — keep it populated.** Every
  command the bus offers a person that can run now flows into the
  launcher's typed results (`searchableCommands` over the offers), and
  every declared page with a `category` shows in its empty-state start
  menu. When adding a user-visible action, declare it as a command with
  a `ui` over a bespoke button so it stays keyboard-reachable; a new
  *page* needs no command — declaring it under `pages:` with a
  `category` is enough.

## Test-driveability

- **Add a `data-testid` to every new seam a user — or a test —
  would need to drive:** tabs, primary action buttons, form inputs,
  list items, dock panels. Existing conventions:
  - `dock-tab-<id>` / `dock-panel-<id>` on DockShell rail + content
  - `monaco-host` on the editor container, `data-file-path=<path>`
  - `plan-new-task`, `task-title`, `task-priority`,
    `task-description`, `task-acceptance`, `task-save`,
    `task-save-another`, `task-cancel`
  - `title-bar-search` (the always-visible launcher trigger, in the
    title bar). The launcher
    overlay is `QuickOpenOverlay`; the old `command-palette-input`
    testid is gone (the command palette was removed).
  - `plan-pane` (the keydown-listening wrapper — focus this before
    dispatching keyboard probes, otherwise the listener misses them)
  - `plan-add-points-bar` (now a single ⋯ menu — only "New task" lives
    in it; commit/wait point markers were removed)
  - `files-commit`, `files-commit-message`, `files-commit-submit`
  - Stream rows (`navigator-stream-row-<id>` in the Navigator
    overlay; the stream menu's Add thread opens
    `navigator-new-thread-input`), center tabs
    (`center-tab-<id>`), task rows (`tasks-row-<id>`), terminal tabs
    (`terminal-tab-<id>`), and Navigator threads
    (`navigator-thread-row-<id>`) all open their action menu on
    **right-click** — there are no per-row `*-kebab-<id>` testids any
    more. Right-click the row, then click `menu-item-<id>`.
  - Navigator strip glyphs are `navigator-strip-stream-<id>` /
    `navigator-strip-thread-<id>` (click to switch; a stream glyph also
    opens the panel, and the selected thread's glyph only opens it;
    `title` carries the full name). To open the panel in a test, click `navigator-expand` —
    **hover does not open it**. `navigator-collapse` closes it,
    as does a click on the `navigator-overlay` background;
    `navigator-strip-empty` is the strip's dead-space expand target and
    `navigator-new-thread-input` is the inline add-thread field.
  - `menu-item-<item.id>` on every button inside the shared
    `ContextMenu` / `MenuList` — the `MenuItem.id` becomes the
    testid suffix (e.g. `menu-item-task.delete`,
    `menu-item-task.rename`, `menu-item-task.status`,
    `menu-item-task.priority` — rename/status/priority mirror
    the inline click / `s` / `p` shortcuts so keyboard-first users
    don't have to hover)
  - `undo-toast-stack`, `undo-toast-<id>`,
    `undo-toast-action-<id>`, `undo-toast-dismiss-<id>` on the
    Undo toast bottom-stack. The most-recent toast also gets the
    stable aliases `undo-toast`, `undo-toast-undo`, and
    `undo-toast-dismiss` (no id suffix) so probes can target "the
    toast that just appeared" without chasing the random toast id.
  - To open a page in a test, drive the launcher: click `title-bar-search`
    (or open it via Cmd+P), type the page name into the overlay input,
    and Enter / click the result; assert via `page-<kind>` on the body
    (e.g. `page-git-history`, etc.). The old
    `rail-page-<entry-id>` / `rail-pages` testids are gone — the rail no
    longer has a "Pages" section (the Go To panel's bookmarks are the
    pinned set; its rows open them). The `dock-tab-*` testids
    were likewise removed earlier in the IA cleanup.
  - `center-tab-<id>` on CenterTabs tabs (id is `agent` for the
    agent tab, the file's URI for open-file tabs);
    `center-tab-close-<id>` on the × close button. Right-click the tab
    (`fireEvent.contextMenu`) → `menu-item-tab.close-others` /
    `menu-item-tab.close-right` for the universal close actions (plus
    any kind-specific entries)
  - `thread-rail-create-input`, `thread-rail-create-submit` on the
    new-thread creation row; `thread-chip-rename-input-<id>` on the
    inline rename input; `thread-chip-complete-<id>` on the
    hover-card action (also reachable via the chip's right-click menu →
    `menu-item-thread.complete`, or the Menu key / Shift+F10 on a
    focused chip). The Navigator's thread menu has **Mark with…**
    (`menu-item-thread.mark`; submenu `menu-item-thread.mark.<colour|none>`,
    headed by a one-line intent in `context-submenu-header`)
  - `terminal-tab-strip` on the Terminal page's left initials strip;
    `terminal-tab-<id>` on each terminal's glyph button (click to
    activate). Hovering the strip slides out an overlay
    (`terminal-tab-overlay`) with full titles; per-row actions live on
    the overlay row's **right-click** menu — `menu-item-terminal.rename`
    (opens the inline `terminal-tab-rename-input-<id>`; double-clicking
    the overlay title also renames) and `menu-item-terminal.close`
    (kills the shell; disabled when only one terminal remains).
    `terminal-tab-new` on the
    strip's "+" button and `terminal-tab-new-overlay` on the overlay's
    "+ New terminal" button
  These are load-bearing for the browser suite (`tests-e2e/specs/`) —
  don't rename casually; grep the specs before renaming any testid.

## Empty states

- **Every empty page or section uses `EmptyState`**
  (`components/Prompts/EmptyState.tsx`, P6.D2): a title saying what
  would be here and one sentence on how it gets here. It offers no
  prompts. `compact` is the one-line form (rail sections). A loading state isn't an empty one: "Starting the
  agent…" is plain text, and only the empty transcript is an `EmptyState`. Say who does what needs the person's own hands (typing an
  AI provider key, approving permissions). The session
  picker (the New Session page, a thread with no agent session) offers only the agent
  choice and Start, which opens the slot and nothing else. Its root
  carries `data-empty-state`, which is how a test tells an `EmptyState`
  from plain copy (`components/Prompts/emptyStates.test.tsx` mounts the
  surfaces that mount cheaply); there is no second empty-copy helper.

## Feedback

- **A whole page loading shows a spinner in its middle** (`kit/LoadingScreen`); a part of a page keeps one line (`kit/Loading`).
- **Show loading state** for any operation that lasts past ~300 ms, and not before: loading text appears only after a delay (`kit/useDelayed.tsx`: `useDelayed`, `DelayedLoading`, `LOADING_AFTER_MS`), so a fast load never flashes "Loading…". A lazy tree branch that is re-opened keeps its previous rows while it re-runs (`keepPrevious` in `pages/pageBranches.ts`).
- **Show counts** where relevant (e.g., "24 / 500 commits" in the
  history filter).
- **Don't silently drop edits.** Failed operations must surface an
  error near the affected control, not only in the toast area.

## Drag and drop

- **HTML5 DnD needs `dragDropEnabled: false` on the Tauri window.**
  Tauri v2 defaults `dragDropEnabled` to `true`, which registers an
  OS-level drag-drop handler that swallows `dragover`/`drop` before the
  webview DOM sees them — the drag ghost appears but no drop ever fires.
  Every in-app drag here (center-tab reorder, rail section reorder, a
  page's rows to a drag action) is DOM drag-and-drop, so the `main` window in
  `apps/desktop/src-tauri/tauri.conf.json` sets `dragDropEnabled: false`.
  Don't re-enable it unless something starts needing Tauri's *native*
  file-drop events (and then reconcile both).
- **Highlight the drop target** (dashed border + accent glow) whenever
  a compatible drag enters it. Clear the highlight on leave/drop.
- **Never change the page during `dragstart`.** WebKit (macOS's window)
  cancels a drag whose DOM changes in its `dragstart` (it ends at once and
  the press becomes a text selection); Chromium doesn't, so only a WebKit
  run shows it. Show drop targets a tick later (the rail's group dividers:
  `setTimeout(…, 0)`). And **cancel `dragenter` as well as `dragover`** on
  a drop target: Safari accepts a drop only where both were.
- **Use a custom MIME type** for internal drags so foreign drags
  (files, text) don't accidentally trigger app drops. **Every internal MIME
  lives in `apps/desktop/src/dragMimes.ts`** — `RAIL_SECTION_DRAG_MIME`
  (RailHud section reorder), `VIZ_ROW_DRAG_MIME` (a page's rows, to
  where a drag action runs), `TAB_DRAG_MIME` (a center tab, to reorder the
  strip), `TILE_MIME` (a dashboard tile, to move it) and `THREAD_DRAG_MIME` (a thread in the Navigator's panel, to reorder its stream's threads). **Nothing drags into an agent**: what the
  person wants an agent to read goes in the thread's context basket from a
  right-click or a ☰ ("Add to Context" below), never by a drop — the
  agent's terminal is a center tab, so a page's rows never share a screen
  with it, and a drag that can land nowhere only reads as a reorder that
  failed. Add a new
  MIME there rather than overloading an existing one, and rather than
  declaring a `const` next to the component that introduced it: that was
  the old shape, and one task MIME ended up defined twice
  with a unit test whose only job was asserting the copies hadn't drifted.
  The module is deliberately import-free so decoders, pure
  helpers, and components can all reach it.
- **Threads in the Navigator's panel are drag-reorderable** within their
  stream. Each thread row's tab ends in a ⠿ move handle
  (`navigator-thread-move-<id>`); dragging it over another thread row of
  the same stream shows an accent insertion line above or below that row
  (`navigator-thread-drop-line-<id>-before|after`, by the cursor's half of
  the row), and the drop runs `oxplow.thread.move`. The new order shows at
  once (`useWindowStreams` `handleMoveThread`); a failure reloads the
  stream's order. A drop where the thread already is runs nothing. The
  drop math is `components/threadMove.ts` (unit-tested). The collapsed
  strip has no handles; the tablet shell's switcher has no reorder.
- **Tabs in the center pane are drag-reorderable.**
  CenterTabs reorders **every non-pinned tab freely across the whole
  strip** — there are no per-kind groups. "Pinned" = non-closable (only
  the `agent` tab); it stays at the front and is never a drag source or
  drop target, so nothing lands before it. Reorders persist in the
  thread's tab session (`reorder`, `tabs/session.ts`);
  `window/useWindowTabs.ts`'s `handleReorderCenterTabs` reorders the whole strip, not a
  per-kind subset. Clicking a tab in the
  overflow `▾` panel (or any activation of an overflowed tab) promotes it
  to **right after `agent`** via `promoteHiddenIntoStrip` (inserts after
  the leading run of pinned tabs), so it surfaces in the most prominent
  slot. The drop indicator is a **vertical insertion line in the gap**
  (not a box on the target tab): the cursor's half of the hovered tab
  picks before/after, and the drop lands exactly there (`moveToIndex`).
  Pure reorder math lives in `centerTabsReorder.ts` (unit-tested).
- **A tab area with no tab ready yet says "Loading…"** (`center-tabs-loading`), quiet and muted; the app shows the same line before the first stream loads. A blank pane is never the loading state.
- **Right-clicking a center tab** opens its action menu: any kind-specific
  entries (the `WindowTab.contextMenu` slot) followed by a **"Close"** (closable, unpinned tabs only) and the universal **"Close Other Tabs"** /
  **"Close Tabs to the Right"** pair that `CenterTabs` appends for every
  tab. Each close item is disabled when it has no targets; targets are
  computed over the real open tabs in strip order (overflowed-but-open tabs
  still close; `hidden` back/forward stack entries don't). Closes route
  through the host's single-tab `onClose` (file/diff/page dispatch); if the
  sweep takes the active tab, selection falls back to the right-clicked
  anchor. Keyboard parity: tabs are focusable and the Menu key / Shift+F10
  opens the same menu. Pure target-selection math lives in `tabClose.ts`
  (unit-tested); the menu ids are `tab.close-others` / `tab.close-right`
  (→ `menu-item-tab.*` testids).

## Capitalization

- **Title-case for every UI title.** Page titles (`<Page title=…>`),
  tab labels (`label:` in WindowTab arrays), section / card headers
  (`<Section title=…>`, `<Card title=…>`), modal headers, and menu
  items that name a destination (e.g. `New Stream…`) all use
  title case: capitalize the first and last words plus all major
  words (nouns, verbs, adjectives, adverbs, pronouns), and
  lowercase only articles (`a`, `an`, `the`), short prepositions
  (`in`, `on`, `of`, `at`, `to`, `by`, `for`, `with`), and
  coordinating conjunctions (`and`, `but`, `or`, `nor`, `yet`,
  `so`).
  - Right: `Git Status`, `Hook Events`, `Remote
    Branches`, `Ready in This Thread`, `Open in Browser`.
  - Wrong: `Git dashboard`, `Hook events`, `Open in browser`.
- **Sentence-case is OK for inline UI copy** — descriptions,
  hints, button labels that read as commands ("Save", "Cancel"),
  empty-state messages, error toasts. The rule is only for things
  the user reads as a *title*.
- **Mirror the literal across surfaces** — when you change a
  page's title, also update the matching tab label and any
  `deriveDefaultLabel` / `labelByKind` map entry so the renderer
  shows the same string everywhere.

## Numbers

- **Metric values format through `formatMetricValue(value, unit)`** in
  `apps/desktop/src/components/format.ts` — never ad-hoc `toFixed`/hand-rolled
  `k` compaction. It's `Intl.NumberFormat` on the **OS locale** (grouping,
  decimal comma vs point, compact "240.4K" at ≥10k) and unit-aware via the
  spec's `unit` (`%` → one decimal; `ms` → humanized duration). A compacted
  display should carry `formatMetricValueExact(...)` in its hover `title`.
  Deliberately no user-facing locale setting: this module is the
  single seam, so adding one later is a one-line change here.

## Empty and error states

- **Every pane has an empty state message** (not just a blank panel).
- **Non-destructive empty states:** "No commits match." rather than
  hiding the filter bar.

## Author badges

- **Runtime auto-filed rows carry a muted `auto` tag** before the
  title (see `AutoAuthorBadge` in `WorkGroupList.tsx`). Human /
  explicit-agent rows render no badge — silence is the dominant path.
  The Work panel header has a `Hide auto` toggle
  (`data-testid="plan-toggle-hide-auto"`) that filters those rows
  out client-side. Preference is local state; no DB persistence
  today.

## Add to Context

What the person wants an agent to read goes in the thread's **context
basket** (`apps/desktop/src/contextBasket.ts`, `oxplow.context.add`; the
model is `.context/agent-model.md` "The context basket"): the next prompt
to any agent in the thread carries it. There is one way in, a menu entry,
and it is offered wherever a thing is: a page, a row, a selection. A row
of any kind is **never draggable for this** — the agent's terminal is a
center tab, so nothing a row is drawn in shares a screen with it, and a
drag with no target reads as a reorder that failed; rows drag only where
a drag action runs (`VIZ_ROW_DRAG_MIME`).

The agent's input is filled directly only by `insertIntoAgent`
(`apps/desktop/src/agent-input-bus.ts`), for the `agent_input.write`
command (a page action's draft) and Repair with the Agent (an Extension
problems row, and an extension problem in the Alerts dock panel). It fills the
input of the terminal on screen and never sends it; xterm turns every line
break into Enter, so it collapses line breaks to spaces (`oneLine`), and no
caller may bypass the bus to write to the terminal.

- **Add to Context** is the collect-then-ask form, and it is universal:
  the ☰ of any page with a canonical URI (`menu-item-page-add-to-context`,
  offered with no thread selected too), the editor's menu (**Add Selection to Context** with a selection, else
  **Add File to Context**, `editorContextEntry`), a diff's right side, a
  page row's menu, a backlink's menu, the terminal's menu (**Add Selection
  to Context**, else **Add to Context** for the session; `terminalMenu.ts`,
  which also carries Copy and Paste — the OS menu is suppressed there now)
  and a page's menu over its selected text (**Add Selection to
  Context**, with Copy). Every entry wears the basket's `at-sign`
  icon (`MenuItem.icon`), the dock's Context icon, so it reads the same
  everywhere. It opens the Context dock panel with an add card (a dock
  panel is one of the three kinds of dialog): a
  note and **To**, the basket — This Thread (the selected thread's own), a
  named basket, or + New basket (`oxplow.context.add`, toast with Undo). The next prompt to any
  agent in a thread carries one basket: its own, or the named basket sent
  next (Send Next), after which it sends its own again. The Context dock
  panel and page list them.
- **Repair with the Agent** (on Extension problems, on a disabled
  contribution with an open repair item) is the same gesture: it fills
  the input with `Repair the extension described in [oxplow uri <item>]
  — read it first.` (`contributionHealth.ts` → `repairWithAgent`). The brief
  itself is the task's body, not the inserted line — a one-line
  mention is all `insertIntoAgent` can carry.
- **Don't fire `recordUsage`** for Add to Context — adding to context
  isn't the same as opening the target; the recents list shouldn't
  reorder just because the user told the agent to look at something.

## A page's controls are in its rail

A page has **one place for its controls: its rail** (`PageRail`). It
has no toolbar, and where a control goes is not the author's to say. The
rail stacks its groups in a fixed order, so nothing moves as values
change: the page's own **`rail:` tree** first (what the page is about, such
as the branch a history is of, under its root's `title` as a group; bare
without one), then **Filters** (its filter params) and **Selection** (what
a row click picked). A fact about the page as a whole goes in the `rail:`
tree, never in a section of the view: a section is a heading in Contents
and a block above the body, which a one-line fact is not. A `rail:` tree
that is a form (Task List's New item) is something to do, not what the
page is about: it draws last, under Filters, Selection and See also
(`railTreeLast` in `pages/PageRail.tsx`). **The rail is drawn only when something is in it.** A page has a
"Details" card when it has a switch as its view, a `filter` param (a
nested switch's param is its tabs, not a filter), a `selection`
param, a `rail:` node, a see-also link or the save-a-view form open;
with none, no card is drawn (`railHas` in `pages/railHas.ts`, decided
from the run before drawing, never by measuring). Contents alone is not
something in the rail: it is a nav-bar menu (below). A page whose view
fills (a terminal, a file, an editor, a diff) gets no automatic Contents;
a real filter, selection or `rail:` node still gives it a rail. A `role:
view` param (state the page or the system sets, in the
`#` like a filter) is in neither: the rail never draws it, and a person
never edits it.

**The page's width comes from its views.** A page with a `grid`, or a
matrix, graph, walkthrough, spans, treemap, flame, code or board viz (or
a viz that fills the page) is full width; any other page is a reading
column. The daemon decides it (`Page::layout`, from `Viz::wide`) and the
window draws what it says, so a page's text form names it too; a page's
`width: full | reading` overrides it, and a check warns when `width:
reading` is set on a page with a wide view.

**Where the rail goes follows the width.** On a reading-width page the
rail is a column at the right (inline above the body when narrow), as
above. On a full-width page it is not a column: the body takes the whole
width and the rail is a **drawer** over the body's right side, shut until
the **Details button** (a `PanelRight` icon in the nav bar, drawn only when
the rail has content, on every page alike; never greyed) opens it. The drawer
is a pinned panel: it covers the content, never pushes it, and stays open
until its button, its × or Escape (the topmost layer only: an open menu or a
field that took the key goes first) closes it. A press on the page or a picked
row does not close it. It stays mounted while shut, so a half-typed rail value
survives. It opens itself when the page draws something into the rail on
demand (a Save as form). Focus moves into it when the button opens it and back
to the button when it closes with focus inside. A shut drawer must not hide that the page is narrowed: the
button carries a numeric badge and its label says "Details: 2 filters
applied" when filters differ from their defaults (the ones the rail's
Reset undoes) or a row is picked (Selection); at defaults there is none.
Whether the drawer was open is page memory (`usePageMemory`): the same in
every tab of the page, kept across restarts.

**A section can fill the tab.** Every titled section of a reading-width
page, top level or nested, has an **Expand** icon button (`Maximize2`, icon-only, `title` and
`aria-label` "Expand <section title>", `aria-pressed`) at the end of its
heading row, after the ⓘ (`kit/Section.tsx`). It opens that section so it
fills the tab's content area: the page's other nodes, the rail and the nav
bar's Contents hide, the section takes the whole width, and a bar over it
says "Showing one section of this page" with a **Back to the page** button.
The nav bar and tab strip stay. Escape (the topmost layer only: an open
menu, dialog, popover or a field that took the key goes first), Back to the
page or the section's button (now `Minimize2`, "Back to the page") returns.
Focus moves to Back to the page on expanding and to the Expand button on
returning. Nothing is remounted: the rest of the page is hidden with CSS
(`display: none` on the nodes beside it, the heading of what holds it hidden
by `oxplow-kit.css`), so a walkthrough's step, a matrix's scroll, a table's
sort and an open form stay, and a click in the section still sets the page's
params. Which sections get the button is one function, `expandableSections`
(`pages/pageExpand.ts`): none on a full-width page (its sections have the
width already; Expand exists to give width), a page with only one titled section, a page
whose body is a node that fills (a file, a terminal) or one component, a
section whose heading is hidden, a tile of a grid or a compact rail panel.
The expanded section is the tab's `#expand=<id>` (see `pages-and-tabs.md`).

**Contents is a nav-bar menu, on every page.** An icon button
(`TableOfContents`, titled "Contents") between the back/forward arrows and
the title (at the bar's right end, beside the ☰, it was lost), shown when the page
has two or more sections or markdown headings to list (`contentsHas`). It
opens a menu of the same entries (a `sections` viz's rows under their
parent, the first 10, then "… N more"), the one in view marked
(`aria-current`). ↑ and ↓ move, Enter or a click goes to the entry and
closes the menu, Escape (topmost layer only) or a press outside closes it.
The button's label is just "Contents": the nav bar has no room for the
section in view (`viz/Contents.tsx`).

Page-level actions — About this page (the tab modal: what the page
is for, in normal text colour, then the same facts Definition's About opens with, less the title and extension — id,
Definition (a link to the running copy drawn as Definition, never the
file to edit; the only way to Definition from a page), origin, what runs — and the tab's URI, and a line when the
source changed since its deploy; a page's description is said only
there, never above its body), Copy, Add to Context, the page's whole-page actions, and
Refresh only for a page that declares `refresh: true` (a page re-runs
on its own when oxplow's data changes; Refresh is for one that reads
outside oxplow) — are in the nav bar (its ☰, unless `prominent`), never
in the rail or above the body (`PageHost` hands them to `Page`). A page
action that goes to another page (`open: <column>`, no command) is one of
them: the Text view's Open current version, for a local file at a past
revision. A viz that is the whole page shows no inline link to its own
resource (the code viz's Open file); one in a snippet does.

A param is a **row**, drawn by the kit's `ParamRow`
(`src/kit/ParamControls.tsx`): its label beside its value (a dot before
the label when it isn't the default); a long label wraps, never cut off.
- **A value picked from a list** (a choice, a branch, an id picker, a
  date_range's presets) **is its select, at rest too**: one click opens it.
  A value button swapped for a select on click only focused it (the first
  click), and a webview won't open a select from script. Picking applies.
- **A value you type** (text, search) is a button at rest that reads as a
  text box: a border and no caret ("Any" when empty; a search "Search…").
  Clicking it, or Enter/Space on it, edits it in place: text applies on
  Enter or blur, a search after a 250 ms pause (at once on Enter).
  **Escape closes and keeps the value from before the edit** (a search puts
  it back). Focus returns to the value.
- **in a popover** (`kit/Popover.tsx`) when the control doesn't fit a
  320 px row: a date_range's Custom… opens its two dates over the page,
  beside the row. Escape or a click outside closes it; focus returns.
- A **bool** has no edit state: its value is the checkbox.

`ParamList` shows six rows in declared order; the rest wait behind
"More (N)", except a row that is set, which always shows (an active
filter is never hidden). Filters has **Reset** when one is changed. A
page never draws its own param input. One range vocabulary serves every page (`kit/rangePresets.ts`): a preset
key (`1d`…`90d`), `all`, or `a..b` (dates or date-times, either end open) —
a page `date_range`, the metric pages' range and a chart's brushed window. A row shows the value it applied
at once; it never waits for the run.

**A row whose click opens a form has no button for it.** A table row
whose `primary` action is a form (an Edit…, a Choose Model…) reads as
clickable (the pointer, the hover wash) and its ☰ holds the same action,
so it draws no icon of its own: one button per row, the ☰. (An icon
before the ☰ was tried and removed: it was the same action twice.) An
action that runs at once belongs in the row's menu or a named button,
never a row's click.

A param a column `select`s is the page's **selection**, never an input.
A page row whose column `select`s a param is a pick: it reads as
clickable (`ox-clickable`), a click or Enter sets the param, and the row
holding its value is drawn selected (`ox-selected`, `aria-selected`).
`ox-clickable` is the one pointer rule for a row a click acts on, in a
table, a list or a tree (a folder row that opens on click), so a folder's
cursor matches the file link beside it. The
rail's Selection shows the picked row as its facts, labelled as its
columns are, with Clear; with the value but not the row (a reopened page)
it shows the value; with none, "Click a row to select it." A link or
control inside the row keeps its own click (it navigates; it doesn't
pick), and the row's menu stays on right-click and the Menu key.

A column or param with no `label` is headed by its key in words
(`kit/humanize.ts`: `committed_at` → "Committed at"). The page-layout
rules extension authors follow are in the `oxplow-extension` skill
(`references/view-nodes.md`); the loader warns when a page breaks them.

## The rail in a narrow window

Under 800 px the rail leaves its place so the page keeps its width. A small
"Show the rail" button (`rail-show`, tooltip and aria-label) at the page's left
edge shows the rail as an overlay (`rail-overlay`). Escape, a click outside it,
or opening a page from it hides it; widening the window resets it (`NarrowRail`). A dashboard's tiles are at least 400px wide or the container's width, and a wide tile takes the whole row when the container is under two columns wide; a Slideover or dialog is 38vw, at least 360px, never wider than the screen.

## Page spacing

- A page body has the same 24 px gutter with a Details pane or without (`PAGE_GUTTER_PX` in `tabs/Page.tsx`).
- A section keeps its gap above whatever came before it, including inside an embedded page that follows a table or tree. Only the page's first section starts flush (`oxplow-kit.css`, "Sections stack apart").

- **A list of things shows a name and one line, not the paragraph.** A catalog row (Catalog’s
  dataset list, Settings → Data’s entities) says a thing's first sentence; the whole description is on the
  thing's own page (or in its expansion).

- **A list, table, tree or custom component that is all of its page fills the page's height** (a custom component fills only when it declares `size: fill`; a `content` one is as tall as what it draws and the page scrolls) (`railHas.ts`
  `vizFills`, `isWholePage`: the page's view, or the only node the run shows of a stack — a node's
  `when` keeps the others out), as a file or a diff does
  (`Viz::fills`). One among other nodes keeps its own height. `PageTree` fills the node and `PageHost`
  the page body around it (`aloneFills`) by that one rule; the page keeps its width and rail. Git
  History is the case: its commits fill the page, replaced by the graph or not.
