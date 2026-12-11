# Checking and testing an extension

A page's behavior is tested here, by fixtures in its extension — what its
loaders return after some steps, in which state — not by tests in another
language. `$OXPLOW_BIN extension test` runs them in seconds on a throwaway
oxplow, so write the fixture first and watch it fail.

## Check after every edit

**Run `oxplow_validate_extension(name, stream_id)` after every edit**, not
once at the end. It is cheap, and each message names the file and line and
says what to change (`$OXPLOW_BIN extension check <name>` is the same report).
It covers: manifest errors (YAML, unknown keys, a name/folder mismatch, a
missing `intent`, a Starlark script that doesn't parse or define
`transform`); cross-references that don't resolve (a slot mount naming a
page that isn't there, a command that doesn't exist or an input that doesn't
fit it, a loader reading one declared after it); the datasets compiled without
publishing (SQL errors, a `ref()` that doesn't resolve, columns that differ
from the declared contract); and a dry run of every advisory, every agent context (it must
return a `text` column) and every command
example. It **always** dry-runs, on this build's schema with no data —
never the project's database: a collector's entities stand in empty. It
does not run a page's loaders: `oxplow_run_page` and `extension test` (which
opens each page with its `answers:` params) do, so a bad query in a page
shows there. `ok: true` means it works; fix every
`error`, and every `warning` unless you can say why not.

**`oxplow_run_page { page, draft?, params? }`** shows what the person will
see over the project's real data — a look, not a test: what happens to be
in their database proves nothing about the page. In a worktree stream pass
`draft: true` (it reads your source over live data; its commands are the
deployed ones) and your own `stream_id`. The source runs nothing until
`oxplow.extension.deploy`.

An extension's own `questions.yaml` (`{ question, skill, reaches: { sql } |
{ command, input }, shape: { columns } }`, `skill` a markdown file in the
extension) also runs under `$OXPLOW_BIN extension test`: the skill must name every
dataset the SQL reads and the command it runs. Prefer `answers:` on pages.

## Testing the whole extension (`extension test`, fixtures)

**`$OXPLOW_BIN extension test <name>`**, from your terminal in your own
   checkout (a worktree's draft as it is; `OXPLOW_BIN` is set in your
   session, else run `oxplow`), runs your whole extension in a throwaway
   oxplow, in a process of its own: activated as the app activates it
   (your entities empty, your datasets, commands, effects, jobs and
   components live), never the project's database or what is deployed,
   with only what your extension declares on (oxplow's own, and what it
   `requires:` or imports — never the person's own choices), and
   every model call answered by the fixture's `model.replies` — never a
   real provider. It works before the extension's first deploy. Run it in
   the foreground after `oxplow_validate_extension` and before handing
   over; `--junit <file>` also writes a report for the Tests panel, `--json`
   the full report: each error is `{ code, file, line, contribution,
   message, fix, mismatch }` — `file` relative to the extension's folder,
   `mismatch` a failed `expect` as `{ pointer, expected, actual }` — so read
   the fields rather than the text. `oxplow_validate_extension` answers in
   the same shape. It exits 1 when anything failed. While you work on a
   few fixtures, `--only <example>[,<example>…]` (their file names without
   `.yaml`) runs the check and just those: run the whole extension once
   more before you hand over.
   Its text report lists the errors, warnings and what was skipped (`ui`
   steps with no app or a sleeping display: not run, so never a pass),
   then one line: how many of each, and what ran (`check, 79 examples, answers`; the JUnit form
   names each example). Its JSON report says the generation, what the extension
   `contributes`, and what it can't run here (`unsupported`: decorators,
   replacements, skills — the app shows them).
   **A test runs your extension with what it declares**, plus oxplow's
   own (foundation, and the extensions on by default): another
   extension you read, mount at or run commands of must be in
   `requires: [name]` (or imported) — `check` says so when it isn't.
   **How `expect` is compared, everywhere:** an object only on the keys it
   names (a key the result lacks matches only `null`); a list every item,
   in order; `{ contains: [..] }` items a list has, in any order, among
   others; `$any` any value that's there, null too (so
   name what you expect when null would be wrong); `{ $exact: v }` the
   whole value;
   `refused: <text>` a reason containing the text (anything that refuses
   or fails says `refused`). So a row `{ title: A }` checks its title only.
   Every `fixtures/<example>.yaml` runs, whether or not an
   `intent.examples` entry names it (one that does adds a description; one
   with no fixture runs nothing and is a warning). A fixture has `given` (steps
   run first), `when` (what it does — one key names the kind), `expect`
   (`$any` matches anything), and `model: { replies: [...] }` when it calls
   a model, and `requires: [<extension>…]` for more extensions that fixture
   needs on (what only yours declares is on otherwise, plus oxplow's own knowledge; a fixture that needs what `oxplow-bundled`
   adds, such as its review pages, says `requires: [oxplow-bundled]`; a name
   that isn't an extension here is an error). Any other key, here or in a
   `when`, an `expect`, a step or `view`, is an error (`fixture.unknown_key`):
   The kinds of fixture (generated from the runner's own list):

<!-- fixture-kinds -->
| kind | `when` | `expect` |
|---|---|---|
| page | `{ page: <slug \| ext/slug>, params?, rows? }` | `{ loaders?, nodes?, text?, alert?, badge?, label?, inactive?, actions?, see_also? }` |
| part | `{ part: <slug \| ext/slug>, params?, rows? }` | `{ loaders?, nodes?, text?, alert?, badge?, label?, inactive?, actions?, see_also? }` |
| query | `{ query: <slug \| ext/slug>, params? } or { query: <page>#<loader>, params? } (any page file's loader)` | `{ rows, columns?, truncated? }` |
| panel | `{ panel: <id \| ext/id>, thread?, stream?, device?, choices? } (the panel run whole, as the rail shows it)` | `{ body?, collapsed?, count_page?, badge? (each a part's run, as a page's expect), count?, alert?, choices?, text? }` |
| form | `{ form: <page \| part>, node?, params? }` | `{ values?, fixed?, fields? }` |
| job | `{ job: <id>, intentKey, request, cancel?, setup?, rows? }` | `{ state, result?, text?, toolCalls?, output?, effects?, commands?, pages? }` |
| component | `{ component: <id>, invokes?: [{ command, input? } \| { point, context?, command? }] }` | `{ invokes: [{ ok, result? } \| { ok: false, refused }] }` |
| event | `{ event: { type, v?, payload, subject?, anchors? } }` | `{ effects?: [{ id, state }], commands?: [names] }` |
| effect | `{ effect: <id>, event, answers? } (a dry run)` | `{ commands } \| { skip } \| { reacts: false }` |
| event_type | `{ event_type, v?, payload }` | `{ valid, upcast? }` |
| advisory | `{ advisory: <id>, thread? }` | `{ lines: [text] }` |
| action_point | `{ action_point: <id \| name>, context? } (what a named action point offers)` | `{ draws: none \| button \| menu, commands?: [ids] }` |
| item_commands | `{ item_commands: <uri> } (the commands about an item, its store filter applied)` | `{ commands: [ids] }` |
| link_text | `{ link_text: <text> } (the links the extension's `links:` make in the text)` | `{ links: [{ text, uri }] }` |
| context | `{ context: <id>, thread? }` | `{ text: <string> \| null }` |
| language | `{ language: <id>, path, body } (the file `body` at `path`, read as that language)` | `{ symbols?: [{ kind, id, name, container, line }], functions?: [{ name, id, complexity, length, parameter_count, visibility, has_doc, start_line }], imports?: [{ module, kind, line }] }` |
| sql | `{ sql, params? }` | `{ rows, columns?, truncated? }` |
| wikilink | `{ wikilink }` | `{ uri }` |
| collector | `{ collector: <id>, rows?, event? } \| { collector: <id>, files, rows?, event?, report? } \| { collector: <id>, trigger: start \| sqlite \| { files: [{ path, op }] } } (run for real, as that trigger fires; `given: - { store_sql: { extension, sql, params? } }` writes an extension's own SQLite file first)` | `{ entities?, events? } \| { facts } \| { ok?, result?, problems? } (`problems` also checks the rows an ok run quarantined; `[]` says none)` |
| command | `{ command, input?, as?, confirmed? } \| { command, input?, answers } (with `answers`, what its services say: the extension's own command, a dry run)` | `{ ok, result?, inverse?, commands? } \| { ok: false, refused }` |
| undo | `{ undo: <command>, as?, confirmed? } (runs the undo of that command's newest run not yet undone)` | `{ ok: true } \| { ok: false, refused }` |
<!-- /fixture-kinds -->

<!-- fixture-steps -->
A `given` step is one of:

- `{ rows: { <entity>: [..] } }`
- `{ project: { <setting key>: <value> } }`
- `{ store_sql: { extension, sql, params? } }`
- `{ files: { <path>: <text> | { repeat, times } }, root? }`
- `{ remove_files: [<path>], root? }`
- `{ rename_files: [{ from, to }], root? }`
- `{ observe: { <kind>: {..} } }`
- `{ command, input?, as?, confirmed?, bind? }`

A step of a page's or a part's `steps` (`press` is `{ action, node?, row?, input?, option?, drop?, confirmed? }`, `submit` `{ node, input?, confirmed? }`):

- `{ given?, ui, node?, params? }`
- `{ given?, when, expect? }`
- `{ given?, press, params?, expect?, bind? }`
- `{ given?, submit, params?, expect?, bind? }`
- `{ given?, expect, params?, bind? }`
- `{ given }`

A step of a query's:

- `{ given?, when, expect? }`
- `{ given }`

A step of any other kind's:

- `{ given }`
- `{ when?, expect }`

`observe` names one of:

- `turn: { prompt?, during?: [{ command, input?, as?, confirmed? }], runs?: [{ at?, producer?, branch?, cases?: [{ name, status, suite?, classname? }], asserted_failed? }], tools?: [{ name, kind?, paths?, root?, pre?, command?, detail?, call_id?, duration_ms?, sent?: { to, text, notify_when_idle? }, started_job?, ok?, exit_code?, question?, input?, output?, subagent?: { id, kind? } }], write?: [{ path, body }], answer?, compactions?, context?: { tokens?, window? }, thread?, session?, subagent?: { id, kind? }, peer?, conversation?, job?, open? }`
- `event: { type, v?, payload?, subject?, anchors? }`
- `commit: { sha, at?, author?, email?, subject?, body?, parents?, files?: [{ path, status?, additions?, deletions?, blob? }] }`
- `change: { kind?, target, base?, files?: [{ path, status?, additions?, deletions?, is_test?, staged?, untracked? }], functions?: [{ path, symbol, name?, status?, container?, signature_changed?, body_changed?, start_line?, visibility?, is_test?, length?, params_before?, params_after?, complexity?, complexity_delta? }], analyzed_files? }`
- `test_run: { turn, at?, producer?, branch?, cases?: [{ name, status, suite?, classname? }], asserted_failed? }`
- `analysis: { turn, findings?: [{ path, line?, column?, severity?, rule?, message }] }`
- `snapshot: { trigger?, elapsed_ms?, budget_ms?, revision?, branch?, files?: [{ path, hash?, blob?, body? }] }`
- `diagnostics: { path, language?, items?: [{ severity, message, source?, code?, line?, col?, end_line?, end_col? }] }`
- `symbols: { path, language?, items?: [{ name, kind?, id?, container?, signature?, line?, col? }] }`
- `facts: { measure, producer?, snapshot?, items?: [{ value?, path?, line?, rule?, severity?, detail?, subject?, dims? }] }`
- `refs: { branches?: [{ name, kind?, remote?, head?, stream?, default?, upstream?, ahead?, behind?, subject?, committed_at? }], tags?: [{ name, sha }], heads?: [{ stream, sha }] }`
- `analyze: { kind, streamId?, sha?, turnId?, requestId?, base?, head? }`
- `run: { extension, contribution, kind?, version?, outcome?, error?, input?, days_ago?, wall_ms?, cpu_ms?, peak_bytes?, ai_calls?, scopes?, decisions?, live?, caused_by? }`
- `health: { namespace, contribution, kind?, disable }`
- `token_usage: { thread?, session?, agent?, model?, prompt?, input_tokens?, output_tokens?, cache_creation_input_tokens?, cache_read_input_tokens?, message_count?, turn? }`
- `hint: { hint, evaluated?, thread? }`
- `nudge: { kind, message?, thread?, audience?, delivered? }`
- `conversation: { harness, id?, title?, first_prompt?, started_at?, updated_at?, size_bytes?, parent?, unavailable? }`
- `visit: { page, kind?, label?, thread?, device?, duration_ms? }`
- `retention: { days }`
- `detail_compaction: { keep }`
<!-- /fixture-steps -->

   - a page: `when: { page: <slug | ext/slug>, params? }`, with `given:` —
     steps run first, in order: `{ command, input?, as?,
     confirmed?, bind? }` or `{ rows: { <entity>: [..] } }`.
     `expect: { loaders: { <name>: { rows: n | $any | [ { col: val } ] |
     { contains: [ { col: val } ] }, columns?, truncated? } }, nodes: [{ id, kind?,
     viz?, actions? }], text: { contains: [..] } | "<exact>", alert?, badge?,
     inactive?, actions? }` (a loader of an embedded or slot-mounted page
     is `<node id>/<loader>` — a mount's node id is its page's with `/` as
     `.`, so test a mount from the host page: `when: { page: host/items }`,
     `loaders: { beta.extra/words: { rows: 1 } }`; `text` is the page's text, as `oxplow_run_page`
     shows it; `actions`, the page's or a node's, list ids, or objects
     compared on the fields they name, spelled as in the page YAML:
     `{ id: rename, form: true, one_row: true }`).
   - a part: `when: { part: <slug | ext/slug>, params? }`, the same
     `expect` as a page's; a query: `when: { query: <slug | ext/slug>[#loader],
     params? }`, `expect: { rows, columns? }` — the rows of its last loader
     (or the named one), compared as a `sql` example's are; its `steps` are
     `{ given }` or `{ when, expect }`, as a page's. `<page>#<loader>`
     names a loader of any page file, run alone as the app runs it for a
     list (a page's own `options_from: '#x'` list does not run with the
     page, so this is how it is tested). `page:` on a
     part or a query is a finding that says which key to write.
     `view: { stream: str1, thread: thr1 }` runs it from that stream and
     thread; with none, it runs from the project's first stream, so a page
     that declares `stream_id` gets it without a param.
   - a panel: `when: { panel: <id | ext/id>, thread?, stream?, device?, choices? }`
     runs the panel whole, as the rail shows it: its `body`, `collapsed`,
     `count` and `badge` parts, each from the view `thread` / `stream` name
     (default: the project's first stream, its first thread), every part
     that declares a toggle with the toggles `choices` picks (`{ mode: top }`; a pick the body doesn't
     offer falls back to its default). Never `params`: a part's scope id is
     the view's. `expect: { body?, collapsed?, count_page?, badge?, count?,
     alert?, choices?, text? }` — each part is checked as a page's `expect`
     is (`body: { loaders: { … } }`), `count` is the header's number (the
     count page's, else a firing badge's), `alert` the badge's, `choices`
     the toggles in force (`[{ name, value }]`), `text` what an agent reads.
     Test a panel this way, not its parts one by one: a step's `when: {
     choices: … }` or `{ thread: … }` re-runs it.
     `expect.see_also` is the page's "See also" links, `[{ title, uri, description? }]`,
     compared like any list (`{ contains: [..] }` for some of them).
     `expect.label` is the text of the page's tab (its `label` filled from
     the params and the first authored loader's row, else its title).
     `temp: { <name>: <text> }` (a fixture key beside `given`) writes those
     files to `oxplow:temp` before the fixture runs: a resource page for
     `oxplow/file` is tested by opening
     `oxplow:oxplow/file?path=<name>&filesystem=oxplow:temp` as its `uri`
     param (`expect.loaders.content` is the record it was handed). `bind: <name>` on a step keeps the command's result, and
     `$name.uri` (any `.key` / `[n]` path) in a later input, `params` or
     `expect` is that value. `confirmed: true` runs a command that asks a
     person first. Example:
     `given: [{ command: oxtask.task.create, input: { title: T }, bind: t }]`
     (the fixture's extension has `requires: [oxtask]`),
     `when: { page: items, params: { id: $t.id } }`, `expect: { loaders:
     { items: { rows: [{ title: T }] } } }`.
     **Scenarios:** `steps: [ { given: [..] } | { expect, params?, bind? } ]`
     after it — each `expect` runs the page again (`params` over the
     example's; `bind: { c: 'loaders.items.rows[0].uri' }` keeps a value of
     that run), so one fixture can change the state and check the page
     between changes. **A custom component is tested by a `ui:` step**:
     `- ui: [ { expect: { count: { li: 1 } } }, { click: "#go" }, { expect: {
     invoked: [{ command: <yours>, ok: true }] } } ]` runs the page's component
     in the oxplow app's own webview against this test's data — `click`,
     `fill: { "#t": text }`, `key: { on, key }` (Enter in a form's input submits the form unless
     the keydown was stopped), `drag: { from, to }`, `press:
     <nav-bar action id>`, `view_params` (the view params a component sets, and
     these, are the page's params for its next run, as the app's tab does), `given`, `confirm: false`, `form: {
     submit: {..} }`, and `expect: { visible, count, text, title, actions,
     view_params, invoked, navigated, confirmed, forms, shown, revealed: [{ top, bottom }] }` (waited for,
     5 s). It drives the page's first component, or `node: <id>`; a
     component inside an embed, a slot mount or a replacement is
     `node: <embed node>/<node>` (or the first found when the page has
     none of its own). It needs the app (`OXPLOW_SHELL`, or the `oxplow` beside
     `$OXPLOW_BIN`); without it, or while the display is locked or asleep
     (the app's window draws nothing then), the report warns that the
     `ui` steps, and the steps after them, didn't run, with what the
     window and its page said about why. With `--require-ui` (CI's run) that is an
     error, not a warning, so a run that can't draw fails.
     Write the `ui` fixture first, then the component. A step can also act as a person would: `{ press: {
     action, node?, row?: { uri: $t.uri }, input?, option? } }` presses one of the
     page's actions (`option`: the `value` picked, for one with `options_from`), `{ submit: { node, input } }` submits a form node —
     for real; its `expect` is `{ ok: true, result? }` or `{ ok: false,
     refused: <part of the reason> }` (none: a no fails the step), and the
     next `expect` step shows what it changed. What a step sets off (a reaction to its event, a
     setting taking effect) has happened before the next step. Each
     example that makes data gets an oxplow of its own: no fixture sees
     another's data, so a fixture makes everything it reads. Every kind
     below takes `given:` and `steps:` the same way; a step of a kind
     that isn't a page is `{ given }` or `{ when?, expect }`, never both
     (one with both is an error: split it in two), its `when` keys over the
     fixture's (`when: { payload: { .. } }` changes just the payload). A
     step's `when` that names another kind or page runs that instead:
     `- when: { sql: "SELECT …" }` reads what an event or command did,
     `- when: { page: other }` checks another page, and the scenario goes on. Every page's `answers:` entry
     also runs (`ran: answers`), on a clean oxplow: the page must open with
     its params and no failing loader;
   - a `given` step can also **observe** what oxplow only learns from what
     happens around it, made through the API core makes it with:
     `{ observe: { turn: { prompt?, during?: [{ command, input?, as? }],
     tools?: [{ name, kind, paths?, command?, detail?, ok?, exit_code? }],
     write?: { path, body } | [{ path, body }], answer?, compactions?: n,
     context?: { tokens, window? } } } }` — one turn on the thread, as its
     harness's hooks report it: the prompt, the commands made `during` it
     (a task started mid-turn), each tool call (a finished call; a shell
     test command also records a test run), the files the turn wrote (with a
     snapshot before and after, so the turn's checkpoint says `changed`) and
     the turn's end with the agent's last message. Read the result with
     `when: { sql }` (`v_tool_call`, `v_agent_turn`, `v_request`, …).
     Other kinds: `{ observe: { event: { type, payload, … } } }` (an event
     oxplow logs on its own, your effects reacting), `{ observe: { analysis:
     { turn, findings?: [{ path, line?, column?, severity, rule?, message }] } } }`
     (an analyzer run in the turn, recorded as a real run with a parsed report
     is: its request's static-analysis observation is the latest run's) and `{ observe: {
     commit: { sha, at?, subject, files?: [{ path, status?, additions?,
     deletions?, blob? }] } } }` (a commit the git indexer read, `at` now
     when absent; a file's `blob` is the git blob id it holds, and links the
     commit to the requests whose turns left the file so — a snapshot row
     with that `blob` — as `v_commit_request` reads), `{ observe: {
     change: { kind?, target, base?, files?: [{ path, status?, additions?,
     deletions?, is_test?, staged?, untracked? }], functions?: [{ path, symbol, status?,
     body_changed?, length?, params_before?, params_after?, complexity?,
     complexity_delta?, … }], analyzed_files? } } }` (what the change analysis stored for a
     change: `kind` is `commit` by default, `analyzed_files` how many of its files the
     analysis read, all by default; the datasets over a change read it, and the
     materialized datasets that read the commit index need a step of their
     own to fill), `{ observe: { test_run: { at?, cases?: [{ name,
     status, suite?, classname? }], asserted_failed? } } }` (a test run: a
     capture with a fact per case; a case's suite defaults to `suite`, its
     classname to `mod`, and one with an empty classname is its suite's) and `{ observe: { snapshot: { trigger?,
     elapsed_ms?, budget_ms?, files?: [{ path, hash, blob?, body? }] } } }` (one take in
     the stream's snapshot log; a file with a `body` is read by the symbol
     index as at boot, so `v_symbol` and a loader's `anchors:` see its
     definitions, and a later snapshot of the file restates them; its parent is the take before it,
     `{ observe: { diagnostics: { path, items: [{ severity, message, line?,
     col? }] } } }` (what a language server reported for a file),
     `{ observe: { symbols: { path, items: [{ name, kind, container?, line? }] } } }`
     (the definitions the index read from it, standing for the file as it
     is then: a later `snapshot` of that path replaces them, so with a
     language pack prefer a `snapshot` file with a `body`), `{ observe: { run: { extension,
     contribution, kind?, version?, outcome?, error?, days_ago?, wall_ms?,
     cpu_ms?, peak_bytes?, ai_calls?, scopes?, decisions?, live?, caused_by? } } }`
     (a contribution run, left unfinished with `live: true`; `caused_by:
     <event type>` makes it the run for the latest logged event of that type; `scopes` maps
     scope names to call counts and `decisions` takes entries such as
     `{ need: scope, name: sql.read, decision: denied, reason: missing grant }`),
     `{ observe: { health: { namespace, contribution,
     kind?, disable } } }` (a contribution disabled after failures), `{ observe: { token_usage: {
     thread?, session?, prompt?, input_tokens?, output_tokens?, … } } }`, `{ observe: {
     hint: { hint, evaluated? } } }` and `{ observe: { nudge: { kind, message, delivered? } } }`,
     a `{ project: { oxplow.snapshots.retentionDays: 14 } }` given (registered fully qualified
     keys, validated and written at project level through the shared settings service;
     split fixed object settings such as `oxplow.testing.command` into separate keys), and a `turn` that also takes `thread`, `session`, `prompt: null` with
     `subagent` / `peer` (a hand-back), and `pre: true` on a tool (the call as it
     starts), `{ observe: { analyze: { kind: working | commit, sha? } } }` (a change
     analyzed to the end, so its files and functions are there to read; make
     the commit first with `turn.write`, `oxplow.vcs.stage` and
     `oxplow.vcs.commit`, whose answer has the commit's `rev`), `{ observe: { refs: { branches?: [{ name, head, stream?, … }], tags?, heads? } } }`
     (what the git indexer read of branches, tags and the stream's head; a
     `snapshot` also takes `revision` and `branch`), `{ observe: { visit: { page, kind?, label?, thread?, duration_ms? } } }` (a
     page the person opened, as the shell records it), `{ observe: { facts: { measure, items: [{ value?, path?, line?, rule?, severity?, dims? }] } } }`
     (findings of a measure, as a collector's capture records them) and `{ observe: { retention: { days } } }` (the log's retention
     sweep as it runs that many days from now: payloads expire, envelopes
     stay);
   - `rows: { <entity>: [ {…} ] }` in a page or job fixture fills your
     collectors' entities first (they start empty);
   - an event: `when: { event: { type, payload, … } }` — logged in the
     throwaway and delivered: your effects react for
     real and their commands run. `expect: { effects: [{ id, state }],
     commands: [names] }` (`commands` are the ones an effect's run
     made, its steps in order, not the sequence that carried them; only the keys you name are compared);
   - a job: `when: { job: <id>, intentKey, request, cancel?, setup?,
     rows? }` — `setup: [{ command, input?, as? }]` first runs oxplow's
     own commands (`as: agent` for the agent of `oxplow:oxplow/thread?id=thr1`) to make
     what its tools read: a task, a request, a test run — run
     through your commands over `jobs.write/enqueue` and
     `jobs.read/snapshot` (declare both), its model rounds
     answered by `model.replies` (a string, or `{ text?, toolCalls?: [{
     name, arguments }], chunkDelayMs?, when? }` — a reply with tool calls
     makes the job run them and ask again; one with `when: "<text>"`
     answers only the round whose last message carries that text, such as
     the tool's result); `cancel: true` cancels it through
     your `jobs.write/cancel` command once it has written. `expect: {
     state, result?, text?, toolCalls?, output?: [{ kind }] }`;
   - a component: `when: { component: <id>, invokes?: [{
     command, input? } | { point, context?, command? }] }` — what its frame would ask; `expect: { invokes: [{
     ok, result? } | { ok: false, refused }] }` (an invoke is `refused` when the
     command refuses or fails);
   - a page's form (a `viz: form` node): `when: { form: <page>, node?,
     params? }` — opens it as a person would (`node` names the form node,
     else the page's first); `expect: { values?, fixed?, fields? }` (the
     values its fields start from, the read-only fields, the shown ones,
     `null` for all);
   - a command, run for real: `when: { command, input, as?, confirmed? }`,
     `expect: { ok: true, result?, commands?: [names] }` or `{ ok: false,
     refused: <part of the reason> }` — `commands` are the ones it ran (a
     script's) and what reacted. Make what it needs with `given:` first.
   - an undo, run for real: `when: { undo: <command> }`, `expect: { ok:
     true }` or `{ ok: false, refused }` — takes back that command's newest
     run not yet undone (the inverse its script returned), as a run of its
     own; check what it did with a `sql`/`page` step after it.
   - a query: `when: { sql: "SELECT … FROM v_<namespace>_<dataset>", params? }`,
     `expect: { rows: [ { col: val } ] }` — reads the published datasets as a
     page loader would, for a dataset, a decorator's labels or a metric
     (`metric_grid`) on its own.
   - a collector: `when: { collector: <id>, rows: [...], event? }`
     (`rows` stands in for its `input` query; `event` is the event an
     `on:` collector reacts to), `expect: { entities: { <name>: n } }` —
     it runs your script and types its rows; an exec collector's example
     isn't run (it is a program under `process.run`);
   - an observer's collector (`on:` lists `start`, `{ files: <glob> }` or
     `{ sqlite: … }`), run as the trigger that fires it: `when: { collector:
     <id>, trigger: start | sqlite | { files: [{ path, op: created | modified |
     removed }] } }`. The collector runs for real as that trigger (its input
     has `x["trigger"]`, a files trigger's `x["changed"]`, and `x["cursor"]`)
     and its output is applied (rows, models, cursor), so a later step sees it.
     `expect: { ok?, result?, problems? }`: `ok` (default `true`) that it ran
     well, `result` the counts it stored (`{ book: 2 }`, an entity's rows, or
     `<model>.<op>` for shared models; only the keys you name), `problems`
     text its problems hold: a failed run's message (`ok: false`), or the
     rows an ok run quarantined (a shared-model row bundled refused, with its
     column); a `problems: [..]` an ok run with none doesn't match is a
     finding, and `problems: []` says the run quarantined nothing. The trigger must be one its
     `on:` lists, and a changed path must match its glob. `collector:
     <namespace>/<id>` runs a collector of a required extension (a store
     the fixture's extension owns the model for). Live triggers are
     off in a fixture, but a store command's own write is observed when the
     command runs; any other run needs a step. Make the
     project files it follows in `given:` first — `- { files: { "<path>":
     "<body>" } }` writes them (`"<path>": { repeat: "<text>", times: n }`
     writes a large one without spelling it out), `- { remove_files: ["<path>"] }` removes
     them, `- { rename_files: [{ from, to }] }` moves them (paths from the
     project root; with `root: local`, `root: "agent:claude"` or `root:
     home` on the step, from that folder root, the test's own and never the
     person's; an observed turn's tool takes the same `root` for its
     `paths`). A store that follows its own SQLite file
     (`on: [{ sqlite: own }]`) is written from outside with `- { store_sql: {
     extension: <name>, sql: "INSERT …", params: [..] } }` — one statement on
     that extension's file (the fixture's own or a required one with `storage:
     { sqlite: true }`; its migrations run first if the file isn't made yet),
     as a person's sqlite3 would: no command, no event. The model shows the
     row after a later `when: { collector: <id>, trigger: sqlite }` step;
   - a fact collector (one with `facts:`): `when: { collector: <id>,
     files: { "src/a.ts": "…" } }` (the tree its `files()` sees),
     `expect: { facts: [{ measure, value, path? }] }` — each fact is
     compared on the keys you name, in order;
   - a command: `when: { command: <id>, input: {...}, answers? }`,
     `expect: { commands: [names], result: {...}, inverse: { commands:
     [{ name, input }] } }` (any of them; a fixture that has `when: { command
     }` with no `answers:` runs for real through the bus, so a script's `finish`
     is called and `result` / `inverse` are what it returned, with a store
     write's minted id; a dry run — an intent example's — calls `transform`
     only, no step landed; `result` is compared on the keys
     you name, so a read command's example checks its answer; `inverse`
     is what the script returns to undo a run that leaves oxplow's records,
     such as a store write) or `{ refused: <part of the reason> }` —
     a dry run; nothing changes;
   - a provider: `when: { command, input }` (`references/providers.md`).

   An `event:` in an example is `{ type, v?, payload, subject?, anchors?
   }`, with a payload valid for its type (the whole payload, as oxplow
   would log it). The script gets every event field, `null` where the
   fixture gave none and `source: fixture`; a `v` older than the newest
   is carried forward. A fixture that couldn't happen (unknown type,
   newer `v`, a payload that doesn't match, `thread_id` not like `thr1`,
   an extra key) fails with the reason.
   Give a command's own `examples:` `answers:` too, so they don't depend
   on the project's data.
