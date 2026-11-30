# Code Views

Open **Source Map** from the launcher. It starts with a matrix of Rust `FileSystem` implementation blocks and their indexed methods. Select a cell to see the source location, then choose **Open source**. Use **Member contains** to narrow the matrix. To inspect TypeScript definitions by container, clear **Rust trait** and enter `apps/desktop/src/viz/CodeViz.tsx` in **File path**. Try `Vcs` as a second Rust trait.

The map reads `v_symbol`, which the language packs and Oxplow's symbol collector update on snapshots. Rust grouping uses the trait spelling in the indexed container. It covers indexed methods. It cannot establish resolved trait identity, enumerate empty implementations, or recover a historical symbol list. Source links open the indexed path and line in the selected stream. Open pinned source from a revision comparison when you need historical evidence.

Run the project fixtures with `bun run test:ext code-views`.

## Platform findings

| Task | Reproduction and impact | Workaround | Possible platform follow-up |
|---|---|---|---|
| Show Rust trait implementations | The public symbol rows give methods and a display container such as `<LocalFs as FileSystem>`. A page can filter that string, but cannot establish whether two spellings resolve to the same trait or show an implementation with no methods. | Label the view as indexed methods and match the spelling as written. | Evaluate a language-pack relationship dataset with a source range and typed relationship. Check both an empty impl and two same-named traits before calling this an implementation map. |
| Seed same-named symbols in a fixture | Two `observe.symbols` items with the same name in a single file collide if no IDs are supplied, even with distinct containers. This can happen before the page itself is tested. | Give each item its full fixture ID. | Document the default and show a same-named pair in the fixture guide, or give the fixture an error that points to the explicit ID field. |
| Verify the live symbol refresh with a project fixture | A fixture using `requires: [oxplow-rust]` and `observe.turn.write` to create an `impl FileSystem for LocalFs` returned no rows on the source page after the write. This leaves the index-to-open-page leg unverified. | Check the actual parser with a language fixture and the page's added and removed rows with `observe.symbols`. | A direct `observe.snapshot` also returned no rows. The throwaway runtime settles registered consumers, and its startup does not register symbol collection. Give fixtures a documented way to exercise that consumer. |
| Link coverage lines to the review diff | The request's uncovered lines may have been measured at a different snapshot from the final change. The review signal gives the first line and the count. | Read the observed payload for all uncovered lines and label them as capture-relative, without linking them to the final diff. | Evaluate exposing the base revision, measured revision, and capture ref together on the request observation. Verify with a later edit that shifts the uncovered line. |
| Start a custom view on a paired host | The documented root-relative component library URL falls outside a project-prefixed frame's asset policy. Command walkthrough fell back to its raw table without starting. | Load the library from the current project's prefix when the documented root path is unavailable. Chromium exercised the real bridge library under the prefixed asset policy. | Resolve documented component library URLs against the project when serving bundles. Test direct and paired hosts with the same component source. |

Open **Review change**, then select a recent request, commit, or range in the current stream. The file and hunk links use the change's recorded base and head. The pinned-hunk fixture creates two commits, edits the working file again, and checks that both refs and the hunk start still describe the original comparison. The coverage section reads the latest observed request diff coverage for the stream and shows its measured line counts and uncovered line numbers.

Open **Command walkthrough** to inspect recorded SQL query runs. It shows observed run facts and an authored source path separately. **Command walkthrough embed** exercises the compact layout. For a read-only note or a page without a custom renderer, copy this fence:

```oxplow-page
title: Recorded SQL query runs
loaders:
  runs:
    sql: |
      SELECT started_at, actor_kind, outcome, error
      FROM v_command_run WHERE command = 'oxplow.sql.query'
      ORDER BY started_at DESC, id DESC LIMIT 20
view:
  from: runs
  viz: table
  columns:
    - { key: started_at, label: Started }
    - { key: actor_kind, label: Actor }
    - { key: outcome, label: Outcome }
    - { key: error, label: Error }
```

### What to improve first

1. Expose the source revisions and capture reference on measured diff coverage. This would let both the built-in review and a project extension open the actual measured line.
2. Verify source index refresh in a running stream. If the live refresh works, provide a documented fixture step that waits for the index before assertions.
3. Try the source map with `Vcs` and compare it with a TypeScript file. Use the results to decide if a typed trait-implementation relationship is worth adding to the Rust pack. The file grouping and source link already work for both modes.

The walkthrough resolves authored source anchors from the selected stream's symbol index. When a symbol is missing or ambiguous, the inspector opens the file. The run record has independent provenance and can outlive that revision of the source.

### Checks against this repository

- Source Map found four indexed `FileSystem::read` methods. The same page found `GitProvider::commit` in Rust and the members of `CodeEditorView` in TypeScript by changing the filters. The Rust file added by the Codex conversation-switch fix also appeared automatically. Its 16 definitions all came from a symbol capture that read one changed file with zero failures.
- Review change showed seven files and ten hunks for the analyzer-fixture change. The separate diff tool returned the same files and line totals for the two recorded snapshots. Selecting `.context/extensions-sdk.md` narrowed the result to the hunk at line 593. The project had no diff-coverage observations during this check, so the page's empty state was the live coverage case exercised.
- Command walkthrough returned the recorded SQL run and the three authored steps. The index resolved each authored step to its current source line. The embed resolved the same page.
