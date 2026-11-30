# Code visualization pilot for the Oxplow project

## Assignment

Build a project extension that helps contributors understand Oxplow's own code and changes. Deliver three usable views with inspectable evidence, exercise them on this repository, and use the experience to recommend improvements to the public extension platform. Treat Oxplow as an installed product. A different project should be able to build the same kinds of views with the same privileges.

**Start with the source map below.** Work slice by slice. At the end of each slice deliver a working view, a fixture, a real-project observation, and a short account of what the platform made easy or difficult. This document gives proposed page titles and questions. Inspect the running data before deciding on a particular query or visual encoding.

## Scope and first checks

- Put the new source in `.oxplow/extensions/code-views/`, alongside this checkout's existing `project` metrics extension. Give it its own manifest, fixtures, and short README. Enable it through the documented project setting in `.oxplow/project.yaml`. Add narrow exceptions alongside the existing `project` exceptions in `.oxplow/.gitignore` so a teammate gets the source on checkout. Keep generated bundles and dependencies out of version control as the component scaffold directs.
- The implementation surface is the project extension, its project registration, and its source ignore rules. Use the same documented loaders, resources, language capabilities, collectors, component bridge, and deployment path available to another project. Repository code is the **subject** of analysis. Private database tables, desktop imports, daemon internals, and modifications to shipped packs or fixtures would invalidate the experiment. Record a platform issue and continue the parts the public surface supports.
- Read the [extension skill](../.agents/skills/oxplow-extension/SKILL.md), its [development cycle](../.agents/skills/oxplow-extension/references/development-cycle.md) and [fixture guide](../.agents/skills/oxplow-extension/references/testing.md), plus [usability](usability.md) and [theme conventions](theming.md). Public worked examples include [the Symbols page](../extensions/oxplow-foundation/pages/symbols.yaml), [request observations and metric deltas](../extensions/oxplow-foundation/pages/request-summary.yaml), and [a custom visualization](../examples/extensions/github/README.md).
- Use `oxplow_find_page` and the data catalog first. With `oxplow_query_sql`, inspect `v_dataset`, `v_field`, representative rows and the documented resource links. For each needed input, note its producer, key, stream or revision scope, update trigger, and what missing data means. Declare actual extension dependencies in the manifest. The checkout enables Rust, TypeScript, and Starlark. Discover which capabilities each supplies. Distinguish a live language-server tool available to the agent from a subscribable dataset available to the page.
- Scaffold with the public `extension new` command and the current request ref when available. Keep data acquisition in loaders or declared collectors. Use built-in views and reusable parts first. Introduce a custom component for an interaction the page kit cannot express. Keep permissions to those used by the chosen implementation.

## 1. Source map — where is a filesystem implemented?

Start with Oxplow's `FileSystem` trait. The [definition](../crates/oxplow-domain/src/filesystem.rs) and [local implementation](../crates/oxplow-app/src/filesystems/local.rs) are good independent checks. Discover implementations from the selected stream's data. Represent methods grouped by implementing type, with the defining file and range one selection away. Let a contributor find an operation such as `read` and inspect its implementations across providers.

Start from `v_symbol` and inspect the Rust pack's actual container and signature fields. If the rows only establish methods in trait implementation blocks, title the result accordingly. Empty implementations, built-in defaults, and runtime routing are distinct claims. If full impl declarations are needed, try a documented extension collector and a pack-backed syntax query. Expose any limits such as unresolved type aliases. See [what packs extract and how symbol refs resolve](language-support.md).

Prove the common and language-specific contract separately. Reuse the file/container/member presentation for a TypeScript module in this repo, using the same selection and source-opening behavior. Keep Rust trait labels in the Rust view. When an optional pack is unavailable, show the missing capability. A successful query with zero matches should have its own empty state.

**Fixture and acceptance.** In a disposable fixture or sample stream, add a method or implementation in a second file, change a signature, then remove it. Trigger the normal snapshot/collector cycle. Verify the live view gains, changes, and loses the right record, a similarly named symbol in another stream stays separate, and selection opens the corresponding source. Confirm at least one real Oxplow implementation in the deployed view. Capture any missing historical-resolution support explicitly.

## 2. Change review — what changed, and which changed lines were exercised?

Start from one actual request with a reviewable diff. Show a compact change strip or grouped file overview. Picking a file reveals its exact hunks and measured coverage when available. Reuse the built-in diff, hunks, code and metric views where they fit. For a measured comparison, use the request start snapshot and the snapshot the coverage run measured. Show the two revision labels and the selected capture. Distinguish uncovered, outside the measured scope, unavailable source, and no report. Use metric definitions for units and aggregation. [Collection and provenance](collection.md)

Show an addition, deletion, and modification. Display rename or moved-block correspondence when supported by the public result. A similar name or matching line number is insufficient evidence of a move. When old and new paths cannot be shown together in the stock diff, try opening each pinned source via public links. Record the interaction cost. Keep old evidence tied to its revision when the working tree advances.

**Fixture and acceptance.** Compare two known snapshots, select a small behavior edit beside a larger change, and open the expected source on each side. Check one measured example and one missing report. Advance the stream and verify the pinned comparison and coverage still describe the same versions. Exercise one real request, record which hunk the view helped find, and verify it against the underlying patch.

## 3. Walkthrough — follow one command through Oxplow

Build a custom component over one recorded command run. Start with the public command-run dataset and discover linked events, results, and resource refs. Draw only the stages or handoffs the records support. For a run with sparse evidence, show the recorded facts beside a separately labeled authored walkthrough of the relevant code. Label any ordering inferred from timestamps. Draw a causal edge only when the evidence supplies the relationship. Choose a command with accessible evidence on this checkout and document that choice.

Provide a step list, Previous/Next, and a source or event inspector. Preserve positions as the reader steps. If motion helps track one handoff, make playback opt-in and support reduced motion and keyboard navigation. A text or table rendering should answer the same factual question. Use the public stylesheet and bridge for theme, controls and navigation. Keep transient playback local. Bind a committed selection to a view param when the host provides one. Exercise both a full page and a narrow embed. [Component authoring and state scope](../docs/guide/pages.md)

Ship a copyable read-only `oxplow-page` Markdown fence showing an ordered or filtered view of the same evidence. Exercise it in the Markdown viewer and editor. Custom frames are available in deployed pages. The fence supports read-only page nodes and has its own validation and size limits. [Inline page contract](markdown.md#live-page-blocks)

**Fixture and acceptance.** Use a `ui:` fixture to step forward and backward, choose a different run, and open the selected evidence. Include a missing-event case. Show that reduced motion preserves the complete explanation and Back restores a committed selection on the full page. Verify a real run against its source rows. If a public run-to-event join is unavailable, narrow the observed portion to the run record and document the missing join.

## Verification and delivery for each slice

1. Write the extension fixture first and observe the expected failure. Use documented fixture inputs and ordinary project observation paths. Keep test data in the disposable fixture instance.
2. Implement, validate with `oxplow_validate_extension` or `$OXPLOW_BIN extension check`, and run `bun run test:ext code-views` in the foreground. For the custom component, ensure the UI fixture actually ran. The repository helper supports `extension test code-views --require-ui`. Retain the failing step and final summary.
3. Inspect a draft on real data. Deploy the main-stream source through `oxplow.extension.deploy { name: "code-views" }` and open it by its page title. A worktree can check and test its draft. Deployment uses the main-stream copy. Follow the normal extension approval flow if the host proposes new permissions or a build.
4. Put a small gallery in the extension README. For each view give its question, launcher title, data source, update trigger, fixture command, and a recipe a second author can adapt. Show one live selection, one pinned comparison, and the textual embed. Verify the extension source will be tracked and the final diff is inside the agreed project scope.

## Extract the kit and improve core from experience

Maintain a **platform findings** section in the extension README as you work. Record failures at the step where they occur, including cases where a documented feature technically works but requires private knowledge, surprises the reader, loses state, or causes multiple authors to repeat the same work. For each substantive finding capture:

| Field | What to record |
|---|---|
| Task and expectation | What the contributor or extension author tried to do, on which surface, and what the public contract led them to expect. |
| Reproduction and impact | Smallest extension snippet, fixture, or sequence of actions that demonstrates it. Record actual output, expected output, and the consequence for accuracy, usability, or authoring effort. |
| Workaround | Which public alternative was tried, whether it worked, and what it cost. Include a successful built-in pattern when it resolves an apparent gap. |
| Disposition | Keep the recipe local, improve documentation or scaffolding, fix an existing behavior, change an existing contract, or propose a new shared primitive. Name the narrowest suitable owner, including a language pack when appropriate. |
| Verification | An observable acceptance check. For a new primitive, identify another plausible consumer and explain what it could reuse. A reproducible correctness defect can warrant a fix from a single case. |

At the end of every slice, review new findings and look for an existing project task before filing a concrete follow-up. Keep platform work separately scoped. If a defect blocks one interaction, preserve the reproducer, label the limitation in the prototype, deliver the remaining useful behavior, and identify what would unblock it.

Finish with a ranked recommendation based on the actual trial. Identify the existing APIs that served the views well, changes to existing behavior that would remove friction, and any shared primitives the examples justify. Include at least one transfer exercise: adapt a recipe to a different subject such as `Vcs` or a second command run and report what had to change. Leave candidates with weak evidence as open questions. The handoff should let a maintainer open the live examples, reproduce each proposed improvement, and decide what deserves separate platform work.
