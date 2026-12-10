---
name: oxplow-extension
description: Build oxplow pages and extensions: views over oxplow's data (tasks, requests, threads, knowledge pages, snapshots, metrics) the user sees in the app and shares with their team. Loads when the user asks to "make/build/show me a page/view/report/dashboard/list of X", "a place where I can see X", "track X across threads/requests", "what's waiting on me", "explain X", "how does X work", "walk me through X" (explainer), or asks to change an existing page. Teaches the semantic layer, the `.oxplow/extensions/<name>/` format and the fixture, check, test, deploy loop.
---

# Building oxplow pages

A **page** (`pages/<slug>.yaml`) is named queries (`loaders:`) plus a tree of
nodes that shows them (`view:`); it updates as the work changes. A **part**
(`parts/`) is drawn only inside a host (an embed, a mount, a panel) and has
no tab; a **query** (`queries/`) is rows only, for `options_from` and form
`choices`. Pages live in **extensions**: plain-file folders at
`.oxplow/extensions/<name>/` the user can keep and share. Scaffold with
`$OXPLOW_BIN extension new <kind> <name> --origin <your request ref>`;
`extension add <kind> <id>` adds one more to an extension that exists.
Nothing runs a source until `oxplow.extension.deploy { name }`.

`$OXPLOW_BIN` is the oxplow command line (set in sessions oxplow starts;
elsewhere `oxplow`, once installed from Settings).

**Before building, look:** `oxplow_find_page { question }` finds the page
that already answers it; `oxplow_show_page { page }` shows it. **To answer
with a table or chart now**, `oxplow_show_page { spec }` (inline,
read-only) beats pasting rows; build a file only for a lasting page.

**The loop:** find the data (`v_dataset`, `v_field`, `oxplow_query_sql`:
read columns, never guess) → **write a fixture for the behavior first**
(`fixtures/<example>.yaml`: `given` the data, `when` it runs, `expect`
what it shows or does — a component's with `ui:` steps) → write the page
(or command, effect, component) → `oxplow_validate_extension` after every
edit → `$OXPLOW_BIN extension test <name>` until it passes (seconds, on a
throwaway oxplow with only your fixtures' data) → `oxplow.extension.deploy { name }` from the main stream
(live; never ask for a restart) → tell the user
the title and how to open it (Cmd+P). `oxplow_run_page { draft: true }`
shows a draft over real data: a look, not a test.

**Open the reference for the task** (a file here, or `oxplow_get_skill
{ name: oxplow-extension, reference: <name> }`):

- `references/cheat-sheet.md`: the common syntax on one page. Start here.
- `references/page-format.md`: manifest, metadata, params, answers.
- `references/page-keys.md`: every key.
- `references/loaders.md`: `loaders:`: sql, command, page, rows.
- `references/view-nodes.md`: `view:`: layout, viz, columns, actions, embed.
- `references/explainers.md`: pages that explain code.
- `references/recipes.md`: page, form, dashboard, review, language.
- `references/dashboards.md`: pages of embeds; Pin.
- `references/markdown-blocks.md`: `oxplow-page` blocks, `show_page`.
- `references/testing.md`: fixtures, check, answers.
- `references/development-cycle.md`: source, drafts, deploy, held ones.
- `references/ui-contributions.md`: slots, panels, renderers, decorators.
- `references/scaffolding.md`: the kinds `extension new` makes.
- `references/semantic-layer.md`: finding data, URIs in SQL, datasets.
- `references/commands-and-forms.md`: commands, forms, components.
- `references/collectors.md`, `references/metrics.md`, `references/jobs-and-ai.md`, `references/providers.md`: outside data, metrics, model jobs, providers.
- `references/repair-and-sharing.md`: repair, share.
- `references/reading-data.md`: before reporting numbers.

Rules in other skills: wikilinks and URIs in prose, `knowledge`;
waiting on the person, `oxplow-runtime`; tests in the foreground,
`oxplow-collection`; metrics, `oxplow-metrics`. A person approves an
extension's `permissions:` and a new `build:` command at deploy; your
deploy that adds one becomes a proposal.
