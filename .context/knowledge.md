# Knowledge

Pages of durable understanding — notes, walkthroughs, diagrams, what an
agent keeps for itself — kept in one or more **stores** at once. Core has
no knowledge capability and no table of pages: a page is a row of the shared
model `oxplow/knowledge_record` (`models.md`), kept by a store (an
extension's fill), and oxplow observes every store the same way, so the UI,
metrics and tracking are common to all of them. The store keeps the page;
the row, its links (`page_ref`), its pins and the `oxplow.knowledge_record.changed`
events are derived from what it kept.

## The model and its resource

- **`oxplow/knowledge_record`** is declared by oxplow-bundled (`models:`):
  columns `id`, `title`, `body` (markdown, `pins: true`: its file and
  directory refs are pinned to the primary stream's latest snapshot), `kind`,
  `url`, `author`, `updated_at`. A store fills it with `fills:` (its `stores:`
  ids, an `id_pattern` for a bare `[[id]]` in text, and `files:` when it
  keeps a row as a file).
- **The `oxplow/knowledge` resource** is bundled's too (as the task resource
  is): a page's URI is `oxplow:oxplow/knowledge?id=<id>&store=<store>`
  (built by the registry, `ResourceRegistry::record_uri`). `resolve: knowledge_page`, `searchable:
  search_knowledge`. With bundled off the resource is undeclared and a `[[link]]`
  to a page is unrecognized, as a task's is.
- **Wikilinks.** `[[<store>:<id>]]` names a page of a knowledge store; a bare
  `[[id]]` names the first store whose fill's `id_pattern` matches it whole
  (`ResourceRegistry::with_record_ids`, fed from the model registry's fills
  by `vocabulary_reactor`: the one recognizer every model's stores go
  through). A knowledge fill's ids are not `loose`: only inside `[[…]]`.

## Reading

All through bundled's datasets (SQL, `oxplow_query_sql`) and `oxplow_read`:

- **`v_oxplow_knowledge_page`** — one row per page of every store: `uri`,
  `store`, `id`, `kind`, `title`, `url`, `author`, `excerpt`, `body`,
  `body_size`, `outbound_uris` (JSON array of the URIs it links),
  `stale_ref_count`, `read_count` (agents' and people's), `agent_read_count`,
  `last_read_at`, `updated_at`. It is what the resource resolves through:
  `oxplow_read` answers its row (the `body` column is the content) and the
  ref resolver reads it by `resolve_view`.
- **`v_oxplow_search_knowledge`** — what site search indexes (title, body).
- **`v_oxplow_knowledge_ref`** — `v_ref_pin` of the pages: the files and
  directories each page pins and whether each changed since (`stale`).
- **`v_oxplow_knowledge_read`** — every read: an agent's (the model
  `oxplow/knowledge_read_record`, written by bundled's collector
  `oxplow.knowledge_read` from `record.read`, via `tool` or the page's `file`)
  and a person's (`page_visit`, core's).
- **`v_oxplow_knowledge_touch`** — which thread last wrote which page (the
  model `oxplow/knowledge_touch_record`, written by `oxplow.knowledge_touch`
  from the change event's thread anchor, so a person's edit of a file touches
  nothing). The Work panel's Finished list reads it.
- `v_model_store` (`model = 'oxplow/knowledge_record'`) lists the stores;
  `v_page_ref` has the backlinks.

Agents read through bundled's `knowledge` skill (find before you create; read
with `oxplow_read`; the link rules). The metrics (`knowledge.pages`,
`knowledge.stale_pages`, `knowledge.read_requests`) are bundled's collectors
over these datasets, sliced by `oxplow.knowledge_store` and
`oxplow.knowledge_kind`.

## Writing

A store writes its own pages; core has no write command for them. A store is
an extension that fills the model: its commands write its pages, a collector
states the pages it holds (a snapshot or upserts), and `models.md` says what
core does with the rows (events, edges, pins, search). `links.check` (a
service) lets a store refuse a body whose `[[links]]` don't resolve. Bundled
declares two action points a store's commands join: `oxplow/knowledge.new`
(title?, body?) and `oxplow/knowledge.delete` (uri). The knowledge page's text (its `body` node)
is the replaceable target `knowledge.detail.body`, bound to the page's own
store (the URI's `store`): with no replacement it is oxplow's read-only
markdown, and the extension that fills the model as that store may draw an
editor in its place (`ui.mounts: { page: …, at: knowledge.detail.body }`; the
page takes `uri`). oxwiki does, so an oxwiki page shows one body, editable
with Save on `oxwiki.page.write`, and another store's page stays read-only.
The page keeps its `sections` slot (`oxplow/knowledge-page.sections`) for any
extension's extra part.

`oxplow.refs.verify { uri, files? }` re-pins a page's cited files to now (any
model row's pinned refs); `oxplow_ref_drift { uri, path }` shows one pinned
ref's diff against its pin.

### The write guard

A tool's write of a row file is refused where it would be lost: a thread in a
worktree may not write `<its worktree>/<folder>/<id><suffix>` of any fill's
`files:` (only the primary checkout's folder is watched; `.oxplow` is
git-ignored). The refusal names the store's extension, whose command writes to
the primary checkout from anywhere. A path is resolved (`..`, `.` and symlinks
folded, through its nearest existing parent) before it is compared. A removed
row's `page_ref` edges go with it. In the primary checkout a direct write is
allowed: the store's collector converges it. `write_guard::record_file_reason`,
from the running generation's fills; `agent-model.md` "Isolation".

## oxwiki

oxwiki is an extension (`extensions/oxwiki`, on by default, requires
oxplow-bundled), oxplow's own knowledge store: one markdown file per page,
`oxwiki/<slug>.md` in the project's local state
(`<state>/extension-files/oxwiki/`), filling `oxplow/knowledge_record` as the
store `oxwiki`. Pages are this machine's (decided by the person): never in a
checkout, the same folder from every worktree, in no snapshot.

- **Files.** `files: [{ root: local, path: oxwiki, access: write }]`
  (`extensions-permissions.md` "Declared folders"), and the fill's `files: {
  root: local, folder: oxwiki, suffix: .md }` makes an agent's read of a
  page's file (an absolute path under the state folder) a read of the row
  (`record.read`).
- **Commands.** `oxwiki.page.write { id?, title?, body }` and
  `oxwiki.page.delete { id }` write and delete `oxwiki/<slug>.md` through
  `oxplow.extension_files.write`/`delete` with `root: local`, so a write from
  any worktree lands in the one folder. Slugs are kebab-case; a title makes one; a title naming an
  existing page is refused. `expect_updated_at` (the page's `updated_at` as it
  was read; the edit page sends it) refuses a write over a page that changed
  since. `[[oxwiki:id]]` counts as `[[id]]` for a page whose file is there before
  its row. `oxwiki.page.restore` is their undo. A write joins
  `oxplow/knowledge.new`, a delete `oxplow/knowledge.delete`.
- **The collector** `pages` (`on: [start, { files: "oxwiki/*.md", root: local }]`,
  which watches the folder itself)
  states every page file as a snapshot of the store's rows (`id`, `title` from
  the first heading outside a code fence, `body`, `kind: note`, `updated_at`
  from the file's mtime), so a hand edit, a new file and a deleted one
  converge. Only files directly in the folder are pages; one bigger than 1 MiB
  or not UTF-8 is skipped (named in the run's `problems`).
- **Editing** in the app: the `edit-page` part, mounted on the knowledge
  page's `sections` slot.
- **Skills.** `oxwiki` (writing) and the `/note` command, gated on the model.
- **Off.** Turn it off with its extension; there is no setting of its own.
  Its pages are hidden and its files left alone; on again, the collector
  rescans.
- **History.** A page has no snapshots: a write's undo (`page.restore` with
  the body before it) and the command log are its history. An older oxplow's
  `.oxplow/oxwiki/` moves into the state folder once
  (`architecture.md` "Local state never lives in the checkout").
- Fixtures: `extensions/oxwiki/fixtures`.

## Claude Code's memories

oxplow-bundled keeps a second store, `claude-memory`: the memories Claude Code
keeps of this project, read only (Claude Code writes them; oxplow observes).

- **Where.** The markdown files directly in the `memory/` folder of Claude
  Code's own data folder for the project, `<config dir>/projects/<project,
  encoded>/memory` (`files:` root `agent:claude`,
  `extensions-permissions.md` "Folders outside the project"). A Claude
  session in a worktree keeps its memories there too, under the main
  checkout's name. Only this project's folder is read: never another
  project's, and never `~/.claude/CLAUDE.md`.
- **The collector** `oxplow.claude_memories` (`on: [start, { files:
  "memory/*.md", root: "agent:claude" }]`) states the folder as a snapshot:
  `id` the file's name without `.md` (so the fill's `files:` makes an agent's
  read of the file a read of the row), `title` the one `MEMORY.md` (Claude
  Code's index, no page itself) gives the file, else its frontmatter `name`,
  else the id; `kind` its `type` (top-level or under `metadata:`), else
  `memory`; `body` its `description` and then its text; `author` `Claude
  Code`; `updated_at` the file's mtime. The same skips as oxwiki (over 1 MiB,
  not UTF-8).
- **Links.** A memory's bare `[[x]]` is written `[[claude-memory:<id>]]`,
  `x` matched to a memory's `name`, then its id, then with `_` and `-`
  swapped; one that matches none stays inside the store (a dangling link),
  never another store's page. A link with `:`, `/`, `#`, `|` or `.` (a file,
  another store) is kept as written. The fill has no `id_pattern`.
- **No writes.** The store joins no action point (no New page, no Delete)
  and replaces nothing: a memory's page shows its body read only.
- Fixtures: `extensions/oxplow-bundled/fixtures/claude-code-*`.

## A provider or script store

A store may be any extension that fills the model — a script collector reading
a vault, a docs server. It states its rows through a collector's `models:`
output (`models.md`); the shared screens and the datasets above work for it
unchanged.

## Pages

The screens are `oxplow-bundled`'s (`.context/extensions-bundled.md` "The
knowledge pages"):

- **Knowledge** (`knowledge`): the stores, the pages, the stale ones and
  recent reads and writes; New page and Delete (both action points).
- **Knowledge Page** (`for: oxplow/knowledge`): one page by its URI; the body,
  its store, kind, freshness and cited files, Mark verified
  (`oxplow.refs.verify`), the Edit part a store mounts.
- **Knowledge Freshness** (`store`, `id`): the files a page cites.

Never a slug: a page is its `store` and `id`.
