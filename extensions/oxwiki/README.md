# oxwiki

oxplow's own knowledge store, as an extension in its own namespace
(`oxwiki`). It requires `oxplow-bundled` (which declares the knowledge
model it fills) and is on by default.

- **A page is a markdown file**, `oxwiki/<slug>.md` in the project's local
  state (`files:` root `local`, `<state>/extension-files/oxwiki/`), named by
  its kebab-case slug. It is this machine's, never in a checkout, and the
  same folder from every worktree. Its `files` trigger watches the folder;
  it is in no snapshot.
- **Commands** `oxwiki.page.write { id?, title?, body }` and
  `oxwiki.page.delete { id }` write and delete the files through
  `oxplow.extension_files.write` (`root: local`). A write whose `[[links]]` don't resolve is
  refused (`links.check`). `oxwiki.page.restore` is their undo. A write joins
  bundled's `oxplow/knowledge.new` point.
- **A collector** states every page file as a row of `oxplow/knowledge_record`
  (store `oxwiki`) on start and whenever a file changes, so a page edited by
  hand converges. Its title is the first heading.
- **Skills** `oxwiki` (writing a page) and the `/note` command.

Behavior is tested by the fixtures in `fixtures/`: `bun run test:ext oxwiki`.
