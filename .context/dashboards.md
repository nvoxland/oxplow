# Dashboards

A dashboard is a page. Read [extensions-pages.md](./extensions-pages.md) "Pages" for
the page format; this doc covers only what is specific to dashboards.

## Page-file dashboards

A dashboard is a page in an extension with `category: Dashboards` and a
`view: { grid: [...] }`. Tiles are nodes, including embeds of other pages;
the page file is the source of their order and settings. There is no
dashboard table, store or `dashboard.*` command: migration V113 dropped
them.

oxplow-bundled's `pages/dashboards.yaml` is the **Dashboards** index in
the launcher's **Data** section. It lists `v_page WHERE category =
'Dashboards'` and links each row through its stored page URI. The index
is itself in Data so it never lists itself. It includes dashboard pages
from every enabled extension, rather than only pages in the default
personal extension. Rows are most recently opened first, then the ones
never opened by title. Each row shows its extension, who sees it (Team
when the extension is shared, else You), its opens in the last 30 days
and when it was last opened. Opens come from `v_page_visit`, matching the
page's URI with or without a `#` fragment of filters. A dashboard in a
non-bundled extension has two row actions: Change with Your Agent… (a
draft in the agent's input, `oxplow.page.draft_with_agent`) and Open
Page File.

Build One with Your Agent… drafts a prompt for a new dashboard in the
agent's input. **New dashboard…** is a whole-page form action on
`oxplow.extension.new_dashboard`. The index fixes `extension: my-pages`
and asks for the title; the command derives the page slug, creates a
grid (empty, or of the `tiles` it is given: `{ id, page, title?, params? }`
embeds), writes the page and deploys it. An existing slug is refused
rather than overwritten. The command is foundation's and carries the
New Dashboard… menu entry: its `ui.form` is foundation's `new-dashboard`
page, a title form (`extension` fixed to `my-pages`; Escape or closing it
makes nothing), and `ui.open_after` opens the returned page URI:
making a dashboard and pinning pages to it is part of the bare product.
With oxplow-bundled off there is no Dashboards index; the launcher's
Dashboards section lists every dashboard page. A dashboard with no tiles says how to add one (Pin to Dashboard…),
not a blank page (`DashboardGrid`). Like `extension.write_page`, authoring is refused for bundled
extensions and for an in-project source from a worktree stream.

Read or edit the YAML for an existing dashboard, then use
`oxplow.extension.write_page { extension, page, spec, deploy: true }` to
save and deploy it. The document text is preserved as supplied; comments
and key order need not be discarded. Visual editing uses the same path:
`pages/dashboardEdits.ts` edits YAML Document nodes, preserving comments,
scalar styles and key order. `DashboardGrid` previews drag order, restores
the server order on failure, and offers tile removal through a right-click
menu and an inline confirmation. `DashboardTitle` is the page's title in the nav bar
(the body has no heading) and saves an inline rename
on Enter; Escape cancels. Bundled or missing sources are read-only.

`page_spec { page }` reads the writable primary source immediately before
an edit, including changes that have not been deployed. Read-only pages
return their deployed YAML. This prevents an edit from rebuilding a page
from its rendered DTO and losing author annotations. The current writer
has no compare-and-swap against concurrent filesystem changes.

The nav bar's **Pin to Dashboard** lists writable dashboard pages and
adds an embed with the page's current params and a stable tile id. Its
**New dashboard…** path uses the remembered `pages.extension` preference,
defaulting to `my-pages`, and makes the dashboard with the page as its tile
(`new_dashboard { tiles }`): one write and one deploy, where an empty
dashboard and then a second write took over 15 s on a loaded CI runner. An inline view is saved as a page before pinning.

## Agent authoring

An agent builds a dashboard on request ("make me a dashboard of the
coverage metrics") by writing a page: `oxplow.extension.new_dashboard`
for an empty one, then `oxplow.extension.write_page` with the grid. The
`oxplow-extension` skill's `dashboards` reference
(`crates/oxplow-agent-text/assets/skills/oxplow-extension/references/dashboards.md`)
teaches the choice between `oxplow_show_page`, a page, a dashboard, a
custom component and a snapshot; its YAML examples are parsed by
`pages/doc_examples_tests.rs`.
