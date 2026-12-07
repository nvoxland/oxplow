# Editor and pages

The center of the window is a stack of **page tabs**. Most
pages are one of: file, diff, task, knowledge page,
finding, dashboard, metric, settings, agent terminal, or
a panel-style index page (Files, Knowledge, Local History, Git
History, Metrics, Dashboards, etc.).

## Tabs are per-thread

Each thread owns its own set of open tabs and active tab.
Switching threads restores its tab set; the agent terminal is
always available per thread. Switching streams swaps to the
selected thread of the new stream.

## Browser-style navigation

Page tabs have **back / forward** buttons. Click a backlink
inside a page and the current tab navigates in place (with the
prior page pushed onto the back stack). Cmd/Ctrl-click,
middle-click, or right-click on a link to open in a new tab
instead.

Bookmarks let you pin pages to the rail in three scopes —
thread, stream, or global. The rail HUD surfaces the merged set.

## Files page

The **Files** page is a tree-style file browser scoped to the
current stream's worktree. It will not climb outside the
workspace root: even if your worktree happens to live inside a
larger repo, the file browser stays inside the stream's
checkout.

Right-click a file, on its name or anywhere in its row, for
everything you can do with it:

- Open, Open in new tab, Copy link
- Add to Context
- New File…, New Directory…, Rename…, Delete
- Find Usages, Add (an untracked file), Mark as Build Output
- **Open In ▸**: Reveal in Finder, Default App, Terminal
- **Git ▸**: Annotate with Git Blame, Show History, Show Diff,
  Compare with…, Rollback…, Add to .gitignore (each where it applies)
- What extensions add for the file: a command an extension declares
  with `ui.about: oxplow/file` shows here (narrowed by
  `accepts.path` globs, such as `**/*.ipynb`).

Anywhere else, a file or folder's right-click menu (a link, a row, the
editor, the page's ☰) has **Open in Files**: the Files page opens with
the folders above it open and its row highlighted, scrolled into view.

Git decorations show file state with colored badges: **A**
added, **M** modified, **D** deleted, **R** renamed, **C**
conflicted.

## File tabs (Monaco)

Files open as Monaco editor tabs. Standard Monaco features
work: multi-cursor, find/replace, indentation rules, bracket
matching, code folding. Editors are pinned to dark mode —
oxplow is dark-only on purpose.

The blame margin shows the commit and author that last touched
each line; hover for the message and right-click the row to
open that commit's page.

A `.md` file has a second mode, **Markdown**, that draws it as a
document: headings, links, tables, images and mermaid diagrams. It
is read-only; Back returns to the editor. The same mode is offered
for a markdown file at a past revision or inside an extension.

A file's modes sit in the nav bar: two or three as buttons, the
one shown pressed, and more as one button named for the current
mode that opens the list. Cmd+Shift+V goes to the next mode. The
same list is **View as** in the tab's ☰ menu and **View as**
under See also in the rail. A CSV or TSV file has a **Table** mode.
A JSON or YAML file has a **Tree** mode, its keys and values as a tree. A
mermaid file (`.mmd` or `.mermaid`) has a **Diagram** mode.

The chrome carries a per-snapshot history dropdown that lists
every local snapshot of the open file, in descending order,
labeled with the pinned commit (or `uncommitted`) and any
in-flight / just-completed request. Pick an entry to jump to
the snapshot detail page scoped to that file — see
[Local History](local-history.md#file-page-integration).

## Diff and commit pages

Diff tabs (`diff:<path>|from|to`) open the Monaco diff editor
side-by-side. Click a commit anywhere in the UI — git history,
blame, a wikilink — to open its **Git commit** page with the
full message, files changed, and per-file diff.

The **Uncommitted changes** page is a stats-focused view of the
working tree: per-file M/A/D/R/U + total +/-, collapsible
folder rollup, **Commit all** action. Use it to commit changes
without dropping into a terminal.

## Git dashboard / Git history

- **Git dashboard** — branch header (current + upstream + ahead
  / behind + push), uncommitted mini-card, last 5 commits on
  the current branch, worktrees row with per-row "Merge into
  current", recent remote branches with per-row pull/push.
- **Git history** — full commit graph for the current branch
  (or all branches), with detail pane.

All ref-mutating actions confirm the exact `git` command before
running.

## LSP

LSP integration runs as a daemon-managed bridge: the editor
talks to language servers through Monaco's LSP client, scoped
to the stream's worktree. Hover, go-to-definition, and
find-references work against the workspace root.

Servers are installed explicitly — from Settings → **Language
Servers**, or by the agent's `oxplow.lsp.install_server`, which you approve. They land in
the project's local-state folder under oxplow's home and the proxy hands the right binary to whichever
stream asked. Nothing installs merely because you opened a file.
See [Settings](../reference/settings.md#lsp-servers).

The agent can also reach LSP through the same bridge — same
servers as the editor, so answers stay consistent.

## Change Analysis

A section on the commit, Uncommitted, and request diff pages that
ranks a change's files by review priority and shows per-function
before/after metrics. See [Change Analysis](change-analysis.md).

## Duplication findings

Duplicate-block detection runs as a Rust tree-sitter scanner in the
background for each change oxplow analyzes, and the results are stored
in the project database. It shows up in
[Change Analysis](change-analysis.md) on the request diff, Uncommitted,
and commit pages. The Quality page lists recent duplicate blocks too.
An individual block opens side by side with its copy.

## What's deliberately missing

- **Extensions.** Oxplow doesn't host VS Code extensions.
- **Multi-root workspaces.** One stream, one root.
- **Light mode.** Dark only.

If you want a richer editor experience, you can still open the
project in your usual IDE alongside oxplow — the worktree on
disk is just files.
