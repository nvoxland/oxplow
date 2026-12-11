# Terminal (xterm.js)

What this doc covers: the xterm.js Terminal that hosts the agent
session, plus the file-path link provider that turns `path:line` text
in terminal output into clickable links that open files in oxplow's
editor.

## The CSP carve-out that keeps colour working

`tauri.conf.json` sets
`app.security.dangerousDisableAssetCspModification: ["style-src"]`.
**Do not remove it** — the name oversells the risk, and dropping it breaks
every terminal in packaged builds while dev stays fine.

Tauri hardens the CSP for packaged apps in two steps: it injects
`nonce="__TAURI_STYLE_NONCE__"` into every `<style>` at build time
(`tauri-utils/src/html.rs`), then swaps in a real nonce and **appends
`'nonce-…'` to `style-src`** at serve time (`tauri/src/manager/mod.rs`).
Per CSP3, a directive carrying a nonce-source makes **`'unsafe-inline'`
ignored** — so the `style-src 'self' 'unsafe-inline'` we declare silently
becomes nonce-only once packaged.

xterm.js builds its palette and row font rules into a `<style>` element it
creates at runtime, which has no nonce and is therefore blocked. That single
cause produces both halves of the symptom:

- **every ANSI colour disappears** — 16-colour, 256, and truecolour alike,
  because `.xterm-fg-*` / `.xterm-bg-*` never apply; text falls back to
  `theme.foreground`, i.e. uniform white;
- **the font stops being monospace**, because the same sheet sets the row
  font-family, so rows inherit the page's proportional UI font.

The rest of the app is unaffected, which is what makes this confusing to
diagnose: React writes inline styles through the CSSOM (`el.style.x = …`),
and CSP governs only `<style>` elements and markup `style=` attributes.

The carve-out does **not** weaken the declared policy — it makes the
*effective* policy match the one already written in `csp`. `script-src`
keeps its nonce hardening.

Ruled out by measurement during the original diagnosis; don't re-tread these
if the symptom reappears: a `CI` env var reaching the agent (absent),
missing `LANG`/locale (banner output byte-identical with and without),
fonts missing from the bundle (all four woff2 are embedded in the binary),
and an xterm font-metrics race at mount (a resize changes nothing).

## The terminal viz and its host

The terminal is drawn by one host in `apps/desktop/src/terminal/`, in
three pieces:

- **`TerminalSurface.tsx`** — the **only** xterm.js consumer: the screen,
  the font it opens in, the keys and gestures oxplow adds, the file-path
  links. It knows no session: what the person types comes out of
  `onData` / `onBinary`, a fit out of `onResize`, and `onOpened(term)`
  hands the opened terminal over.
- **`open_terminal_session`** reattaches to a live agent PTY before anything
  else (`TerminalSessions::reattach`): its launch (prompt, harness, surroundings)
  is only worked out to start one, so a switch back to a stream waits on none of it.
- **`useTerminalSession(uri, …)`** — the PTY its URI names, opened at the
  surface's size and replayed into it, followed (output, exit), and opened
  again when it must be. What the person types it encodes and writes at
  once to the terminal's URI (`terminalInput`, see "Paste path and input
  ordering"): it keeps no queue and no buffer. It is the one place the
  `{type:"input"}` messages are built (the no-automation guard names it).
  Unmounting detaches; the process keeps running. The hook ends its own
  attachment (a new `attach`, the unmount): one left subscribed would open
  its session again on every reconnect, starting an agent no pane shows.
- **`TerminalView.tsx`** — the two together, its visibility measured
  (`useShown`: a hidden tab is `display: none`, so its box has no size),
  and what the session says when it isn't running: ended
  or failed to start (Start Again / Retry), unable to resume (Retry,
  Start Fresh). An agent's parts (`agent`: its conversation,
  Start Fresh, the Escape interrupt) are given only for an agent
  session; a shell has none, and Escape is an ordinary keystroke there.

Two pages draw it:

- **The Terminal page** is oxplow-foundation's `terminal` page over the
  kit's **`terminal` viz** (`viz/TerminalViz.tsx`, `terminal: { of,
  title?, conversation?, thread? }`): one `TerminalView` per row, all
  mounted and kept warm (`display: none`), the picked one shown. The
  strip picks — the page's selection (`select` on its
  `title` column), so Back un-picks — and its row menu renames (the page's
  `rename` action, with the typed title), restarts the shell (Restart
  Terminal) or closes it (its `close` action, which asks first). The strip
  shows for one terminal too: rename, restart, close and `+` live there. `+` and **New Terminal** run `oxplow.terminal.open`;
  a stream with none opens one the first time the page shows (the viz is
  its own empty state: a terminal page with no rows isn't "No rows."). A
  clicked file path opens in its own tab. An agent reads the page as the
  terminals' names, never their output.
- **An agent session's page** is oxplow-foundation's `agent-session`
  document: its `agent-session-terminal` section is a `terminal` viz of one
  row — the session's URI, `conversation` and `thread` — so the
  viz gives its `TerminalView` the `agent` parts (Start Fresh, the
  Escape interrupt in the row's thread). The page is just that terminal:
  a proposal waits in Alerts, not here. Its actions (Rename…, Switch
  Conversation…, Fork into New Session…) are the nav bar's and the tab's
  right-click menu.

The backend (`commands/terminal.rs`, `open_terminal_session { uri, cols,
rows }`) resolves the URI — a terminal, or an agent session; anything
else is refused — and for a terminal spawns the user's `$SHELL -l`
(fallback `/bin/sh`) rooted at the terminal's stream's `worktree_path`,
with no agent command, Claude Code plugin or system prompt. One persistent
shell per terminal: the registry key is the URI, so a re-attach (another
window, a browser client) resumes it.

An agent PTY is keyed by its **agent session** only (`agent_pane_key`,
`session|ses3`; the URI names the session): `open_terminal_session` reads
the session, then its thread and stream (never the person's selection),
refuses a closed session,
resumes from the session's resume id and passes `OXPLOW_SESSION`. Two
sessions in one thread are two PTYs; a re-attach from another window or
transport resumes the one live agent PTY, never a duplicate `claude` in
the same worktree. The spawn binds the PTY to its `AgentPane { thread, session }`:
its output stamps the session's liveness and its exit ingests a
`SessionEnd` for the session. Agent-specific runtime files are generated
under `<state>/runtime/` by the session's harness (`oxplow-harnesses`: the Claude MCP config and the
opencode prompt file per session); shell terminals skip that path
entirely.

**Restoring tabs starts nothing.** A tab body mounts when its tab is first
shown (a stream's visit starts over with the selected tab) and then stays
mounted (`display:none`). A tab not yet shown has no body, so its terminal does
not attach, not even to an agent that runs, until it is first shown; its status
dot and badge still update (they come from the window's session statuses). An
agent session's session opens with
`startOnActivate`: until its view is shown it opens no session — except
that it attaches, through the spawn-free `lookup_terminal_session`, to an
agent that already runs. The first time the tab is shown it opens the
session (resuming its saved conversation). Leaving the tab never stops the
process, and nothing is typed on restore. Shell terminals open at once.
The deciding rule is `mayStartNow` in `terminalSession.ts`.

**The client that last typed owns the PTY's size.** A terminal is shared
by every client, so its size is one thing, as tmux's `window-size latest`.
Each `SessionEntry` keeps an `owner` (a page load, `ConnectionId`) and
`asked`, the size each page load last asked for. An attach records the
pane's size in `asked` and resizes the PTY only by the registry's size rule
(`size_rule`): the owner applies; with no owner, or an owner away for 30 s or
more (`OWNER_GRACE`, longer than the page's reconnect backoff), the attacher
takes it; otherwise the size is only noted. So an owner whose socket drops
for a moment (a network blip, the daemon's close of a window that missed an
answer) keeps the terminal. A `resize` message is recorded and applied under
the same rule. A page load's `asked` is kept while it is away up to ten
minutes. Input takes the terminal only when it is **typed**: the frame
carries `"typed": true` when it came from a key, a paste, an IME commit or
the touch bar (`TerminalSurface` marks them; `useTerminalSession.input`
sends the mark). xterm's own replies to a program's queries (device
attributes, cursor reports) and its focus reports reach `onData` too: they
are written to the PTY but take nothing, so a pane that only watches
never takes the size. Typed input from a page load that is not the owner
makes it the owner and resizes the PTY to its `asked` size first (a failed
resize is logged; the keys are still written). A `resize` with
`"take": true` ("Fit to this device") makes the sender the owner and applies
at once. A request with no connection (a script, a test) always resizes.
Start Again and a restart hand the old terminal's owner and `asked` sizes to
the new one (`ownership` / `inherit`), so no pane has to win the size again.
Every change of size or owner emits a `{"type":"size","cols","rows","owner"}`
bridge event, and `AttachResult` carries the PTY's `cols` and `rows`, its
`owner`, and `you` (the caller's own page load): a pane is the owner when
they are equal. A size under 20 columns or 5 rows is ignored (`canTakeSize`
in `terminalSession.ts`; the pane's Fit button is disabled and says why).
Locked by the `TerminalSessionRegistry` ownership tests and the `two-clients`
e2e spec.

**A pane draws the terminal's grid.** `useTerminalSession` keeps the PTY's
`grid` and `ownedElsewhere` (from the open's answer, and again from a
same-session reopen after a reconnect, and from each `size` message), and
`TerminalSurface` keeps its xterm at that grid. The pane measures its room
at the base font (`FitAddon.proposeDimensions`, with the font set back to
13 px for the measure) and reports that as its asked size, never `term.cols`
(the owner's grid): the open and each reopen send it. A pane with less room
than the grid draws it in a smaller font (`gridFontSize`, the base times the
scale, down to 7 px), not a CSS transform: xterm finds the cell under the
pointer from its own measure, and a transform makes selection, links and
mouse reports land in the wrong cell. At the 7 px floor the rest of the grid
is **clipped** (the mount has `overflow: hidden`); Fit to this device is the
way out. One with more room draws the grid as it is. When another page load
owns the size (the daemon says so, not a guess from two sizes) and the grid
differs from the pane, the view shows a chip in its top-right corner,
"Sized for another device", with **Fit to this device** (`terminal-fit`),
which sends a `resize` with `take`; the chip is out of the flow, so it does
not change the pane's size and does not cover the touch bar or the bottom
rows.

**A reattach replays a tail, not the whole ring.** The daemon keeps up to
4 MB of a pane's output, but `open_terminal_session` answers with the last
`REPLAY_LINES` (6000) lines of it (`RingBuffer::replay`): the pane's xterm
keeps 5000 rows of scrollback, so older lines were never there to scroll
to. A 4 MB ring made the answer 5.6 MB of base64 JSON and the pane parsed
all of it, so switching streams (which rebuilds the terminal) took 300 ms
and more. The terminal modes set before that tail are not lost, also not
those set before what the ring still holds (a program sets its modes once,
at its start): the replay starts with the `CSI ? n h/l` sequences that put
the last-set modes back (bracketed paste, mouse reporting, a hidden cursor;
`Modes`). A full-screen program's alternate screen (47, 1047, 1049) can't be
rebuilt from a tail, so while one is up the whole ring is sent. What a person
loses: only a line that wrapped over fewer rows than its count suggests
can leave the oldest few rows of scrollback short; nothing else.

**A session ends when its tab is closed.** There is no stop that keeps the
slot: closing the tab (`oxplow.agent_session.close`) closes the session and
stops its process, and **Earlier sessions** brings it back
(`agent_session.reopen`, resuming its saved conversation). A crash or
backend restart leaves the slot open, so the tab resumes when it is shown.
A process that ended on its own shows the ended banner (Start Again /
Retry). `fork_conversation` stops nothing.

**Resume outcomes.** A launch that resumes a saved conversation never
falls back to a fresh one (`Resume::Saved` is `exec <agent> <resume args>`,
no `||`). The pane is told what happened:

- The pane shows no note about how it connected (joined a live process,
  started fresh, or resumed the saved conversation): the replayed screen
  or the agent's own resume output says it.
- The `exit` message carries an `outcome` (`session_outcome.rs`): a
  resume that exited nonzero **before the session recorded a turn**
  (`turn_since`: no `agent_turn` at or after the launch) is
  `unable_to_resume` — `transcript_missing` when the harness flagged it,
  else `exited_early`, with the exit code. A nonzero exit after a turn, a
  clean exit and a stop by the person are an ordinary `ended`. We don't
  parse the output for auth versus config versus transport; the terminal
  shows it.
- The ended banner for `unable_to_resume` keeps the saved conversation and
  offers **Retry** (resume the same id) and **Start Fresh** (a second click confirms; runs
  `agent_session.start_fresh`, the only way to a new conversation).
  Another end offers **Start Again**, which also resumes.

**Forking a conversation.** A harness that declares
`conversation_list` lists its saved conversations for the session's
worktree (`AgentHarness::conversations`: Claude's transcripts under its
config dir, named by their last `custom-title` / `ai-title` record with the
first thing the person typed; opencode's `session list --format json -n 500`, run in the worktree, since
it lists the sessions of the project of its cwd (a non-git directory is
the `global` project), and a project with no sessions prints nothing at
all, exit 0, which is no sessions and not a parse error (1.17.4; it once
showed as "couldn't list its saved sessions: … EOF");
Codex's daemon's `thread/list`), read as `v_agent_conversation`. The
agent session page's **Fork into New Session…**
(offered `when` the harness declares `conversation_fork`) is a form whose conversation is a select from the
`agent-session` page's `agent_session_conversations` loader — title, else first prompt, else id,
saying "this session's" and "open in another session" (from
`v_agent_session_binding`) — and run
`fork_conversation` (opens a NEW session
on the same thread and harness, beside this one, and the tab opens: the
`open_after` of the command's `ui`). There is no moving a running session to another conversation: an earlier one comes back in a new session (the New Session page's "Earlier sessions"). A fork
stops nothing: the source keeps running and keeps its conversation. The
new session is bound to the conversation it forks (the chosen one, else
the source's) with `fork_next` set, so its first launch forks it
(`--resume <id> --fork-session`, Codex's `thread/fork`, `opencode -s <id>
--fork`) and the hook ingest binds it to the copy's id (`forked`; hooks
name their session, so the source is never rebound). Until that launch the
new session shares the forked conversation's id with its source, so
taking that conversation in another session is refused as for any open
conversation; the fork itself never needs the original free. A harness
without `conversation_fork` is refused. Undo closes the new session.

**Earlier sessions: the same lists, with no session to ask.** The New
Session page lists the thread's earlier sessions under its Start row, so a
person can bring one back without first opening a session to switch. One
listing (the `new-session-earlier` page, oxplow-foundation's, over
`v_agent_session` and `v_agent_conversation`) merges the
stream's closed oxplow sessions with every harness's saved conversations
for the worktree (`harness_conversations`, what `v_agent_conversation`
reads through `Services::saved_conversations`, whose stand-in an
`oxplow extension test` host uses instead of the machine; the machine's
lists are kept per harness and stream until a conversation is bound (the
newest `agent_session_binding`) or for 30 s, as `opencode session list`
is a process start and the pages re-read on every turn; each harness is asked at once, one
that fails or answers `Unavailable` becomes a row with its reason and the
rest still list), on (harness, native id), newest activity first, and
decides each row's action itself: **reopen** (this thread's session a
person closed: `oxplow.agent_session.reopen`, whose toast offers Undo),
**resume** (a free conversation, an outside one or one from a session
closed in another thread or by a close of its thread: a new session here,
`oxplow.agent_session.open { resume }`, recorded `chosen`), **switch** (open
in a session on this thread: show its tab) or **none** (open in another
thread's session; the only row with nothing to take). A closed slot that
never ran anything, or whose action would be none (another thread's, with
no conversation to resume), is left out. A session's name is
`AgentSession::display_name` (title, else the harness's name, else harness
and day: the one rule, mirroring `v_agent_session.display_name`); the page
labels a row with the given name, else a prompt.
Nothing is adopted until a person picks it. The page filters in the client
(title, prompts, thread, agent; ↑/↓, Enter, Escape clears the filter).
A closed session's ref no longer opens nothing: it opens the
`session-transcript` page, which has a **Reopen** action.
The rows are tested by foundation's `new-session-earlier-*` fixtures.

**Read-only session lookup.** `lookup_terminal_session({ uri })`
(core in `crates/oxplow-rpc/src/commands/terminal.rs`; Tauri shim +
`bindings.ts` `lookupTerminalSession`) returns the live PTY `sessionId` of
a terminal or an agent session **without spawning**: the registry's read-only
`TerminalSessionRegistry::session_id_for_key` under the same key
(`terminal_key`, or `agent_pane_key`) (reads `by_key`, validates the id still lives in
`inner`; a killed-but-stale entry reads as `None`). Returns `None` when no
live PTY exists. This is the spawn-free path a hidden agent tab uses to
find out whether its agent runs, instead of the spawn-capable
`open_terminal_session` — which is safe to call twice but still *can*
spawn. Like terminal input, the lookup is UI/second-client only (`ui(...)` in the surface-parity manifest); it is **not**
exposed to the agent (no-automation guard, see `.context/agent-model.md`).

The surface owns:

- The xterm `Terminal` instance + `FitAddon`. **The inner gutter (~8px)
  goes on a wrapper *around* the `hostRef` mount, never on the mount
  itself** — `FitAddon`/`ResizeObserver` measure `hostRef` directly, and
  padding the mount makes the computed row count oscillate (the text
  visibly jumps). The wrapper's `background` matches `XTERM_THEME.background`
  so the gutter reads as the terminal's own padding.
- **It opens xterm only once the mono web font has loaded**
  (`document.fonts.load`). xterm measures its cells when it opens
  and again only *after* a resize, so a terminal opened while JetBrains
  Mono was still loading measured the fallback's 15px rows. Its next fit —
  a strip appearing above it, which changes the pane but not the window —
  sized the rows by those, then re-measured at 17px and overflowed the
  pane, input line below the fold. (A window resize re-measured on its
  own, which is why it looked fine after one.) The e2e holds the font back
  and checks the face was loaded when `.xterm` appeared;
  `document.fonts.check` can't, as it answers true while a face is still
  loading.
- A custom keydown handler (Cmd+V paste, Shift+Enter, PageUp/Down as a
  page of xterm's own scrollback, Escape interrupt detection, and on
  macOS Option+Left/Right/forward-Delete as `ESC b` / `ESC f` / `ESC d`,
  the word keys Terminal.app and iTerm2 send: xterm 6 sends
  `ESC [1;3D`, which zsh, bash and Claude Code don't read as a word move.
  `terminal/optionKeys.ts`; Option+Backspace is xterm's own `ESC DEL`.
  Option isn't Meta (`macOptionIsMeta` off), so Option+letter still types
  its character).
- Fast scroll is **Alt**+wheel (`fastScrollSensitivity: 4`). xterm 6
  dropped the `fastScrollModifier` option and hardwired Alt, so it is
  no longer configurable (it was Shift before the v6 upgrade).
- A custom wheel handler that leaves a Ctrl/Cmd-wheel to the page.
  Scrollback is xterm's own; there is no tmux history mode.
- The agent input bus (`insertIntoAgent`: a page action's draft, Repair
  with the Agent). Nothing drops onto the terminal: what an agent should
  read goes in the context basket (`.context/usability.md` "Add to
  Context").
- The file-path link provider (see below).

## The right-click menu

The terminal's menu is oxplow's own `ContextMenu` (`terminal/terminalMenu.ts`,
opened by `TerminalSurface` on the surface's `contextmenu`; the global
suppressor no longer exempts xterm, so the OS menu never shows): **Copy**
(the selection; greyed without one), **Paste** (`readClipboard` →
`term.paste`, the same path as Cmd+V) and **Add Selection to Context**
(the selected text, with the terminal's URI as its source, and the lines
around it: `terminal/terminalSelection.ts`) — or, with
nothing selected, **Add to Context** for the terminal's own page (the
session). The entry wears the `at-sign` icon as every Add to Context does.
A program that turns on mouse reporting (Claude Code) gets every press and
drag, and draws a selection of its own that the terminal can't read, so
Copy and Add Selection to Context have nothing. `macOptionClickForcesSelection`
is on: Option+drag makes the terminal's own selection anyway (Shift+drag
off macOS, xterm's default). With the mouse a program's
(`term.modes.mouseTrackingMode`) and nothing selected, the menu is a
greyed **Hold ⌥ and drag to select text to copy or add to context**
(`select-hint`) and Paste: Copy and Add Selection to Context come with the
selection. xterm reports a later move or right-click to the program, and a
reported event (SGR-encoded, as Claude Code asks for) is input, which
clears the selection; so while a selection is there and the program has
the mouse, `TerminalSurface` stops moves and right presses before xterm
(the menu still opens on `contextmenu`). A left press goes through and
clears it.
`rightClickSelectsWord` is off: xterm's macOS default replaces the
selection with the word under the pointer when it judges the press outside
the selection (it misjudged presses inside one in the app), so the menu
added a single word.

Add to Context in the terminal is only this menu entry: no button floats
over a terminal selection (a drag there is mostly a copy). The page's
selected-text menu (`textSelection.ts`) skips `.xterm`: xterm draws its rows
as DOM text, but what the browser selects there is not the terminal's
selection (it once added a stray word). The scrollback has no address an
agent can read back, so a terminal selection always carries the rows around
it (`terminalSelection.ts` `linesAround`: three either side, a wrapped row
joined to the row it continues, blank edges dropped) as the item's
`around`. `getSelectionPosition` gives 0-based buffer rows, whatever xterm's
typings say.

## Paste path and input ordering

All paste gestures (Cmd+V, the native `paste` event, the agent input
bus) funnel through xterm's `term.paste(text)`. xterm's clipboard
helper does two things: normalizes `\r?\n` → `\r`, and — when the
program has bracketed-paste mode on (`\x1b[?2004h`, tracked by xterm
from the PTY output stream) — wraps the text in `\x1b[200~`…`\x1b[201~`.
It then fires **one** `onData` event with the whole payload (verified in
`@xterm/xterm`'s `triggerDataEvent`, which calls `_onData.fire(e)` once).
The surface's `onData` (through the session's `input`) ships that as a single
`terminalInput(uri, {type:"input", bytes:base64})`: one frame on the
daemon's socket. The terminal's input queue writes it with a single
`TerminalSessionRegistry::send` → one `pty.write` → one `write_all` on the
pane's own input thread (`write_input`), in order. A program that doesn't
read its input stops that thread only: the owner task, every other pane and
the stuck pane's close go on.

**A single paste is therefore one contiguous, in-order write to the PTY
child — there is no oxplow-side chunking or reordering.** This is
locked by `multi_paragraph_paste_reaches_pty_in_order` and
`large_multi_chunk_paste_preserves_marker_order` in
`crates/oxplow-app/src/terminal_sessions.rs`, which spawn `cat > file`,
send a bracketed multi-paragraph paste through the real `send` path, and
assert the child received the paragraph markers in order (the tests
capture the *child's stdin*, not the renderer event stream — the PTY's
ECHO would otherwise mix a second racing copy of the input into the
output, testing the wrong direction).

> finding (multi-paragraph paste paragraphs reorder in the web
> UI).** The reorder is **not** in oxplow's web→PTY path (proven by the
> tests above). It surfaces downstream in the embedded agent CLI's
> handling of the bracketed paste — the paragraph separators arrive as
> `\r` (xterm's `\n→\r` normalization), and the agent reassembles them
> into one prompt with scrambled order. Confirming/fixing that needs the
> live remote flow with a shim capturing the agent process's stdin
> (info not obtainable statically). A possible oxplow-side mitigation —
> delivering agent-pane pastes with `\n` separators instead of `\r` — is
> tracked as a follow-up but unverified, so it was not shipped.

**Between messages, one stream keeps the order.** Every message a view
writes — each keystroke's `onData`, a resize, a history move — is one
frame on the daemon's `/events` WebSocket (`sendSocketFrame` in
`tauri-bridge/transport.ts`): `{"channel":"terminal","uri":…,"message":…}`.
Every project window drives a daemon, a local one too
(`.context/remote-daemon.md`), so the socket is the one route. Frames on
one socket arrive in the order they were written, and the daemon reads
each (`terminal_frame` → `terminal_input`, sync) before the next. Separate
`/ipc` requests didn't keep the order — a later keystroke could overtake
an earlier one (the browser suite typed `$((6*7))` and the shell got
`$((67*))`) — and cost a round trip each. The window doesn't wait for an
answer; none comes. Frames written while the socket is still opening are
sent first once it opens; with the socket closed they are dropped (the
daemon is gone, and reconnecting opens the terminal again).

**The backend holds keys until the PTY is up.** Input is addressed by the
terminal's **URI** (known before its PTY exists), never by session id. In
the daemon, `TerminalSessionRegistry::enqueue_input(key, message)` puts it
on the key's queue (created on first use); the queue's drain task is the
only caller of `send`. Per message, in order: find the key's live session;
with none yet (still spawning), wait on the registry's `ready` signal
(raised as each session registers) up to `INPUT_WAIT` (10 s); then write
it. Input whose PTY never comes (a launch failure, which the view shows)
is dropped with the messages queued behind it, never written later into
another process. A session that ends under a write is waited for once
more. The queue goes with its session (`close`, or the exit unregister),
so keys typed after an exit wait in a fresh queue for the next one. The
window keeps no buffer: a fast typist's first keys wait in the daemon.
Locked by `input_written_before_the_session_exists_arrives_once_it_does`,
`many_inputs_arrive_in_order` and `input_for_a_key_that_never_opens_is_dropped`
(`terminal_sessions.rs`), `a_terminal_frame_on_the_socket_reaches_the_pty_in_order`
(`oxplow-daemon`), and the e2e burst typed as the terminal appears.

Each `onData` is its own message, so a bare Escape and the Enter after it
are two PTY writes, as they were typed. Nothing merges keys any more.

## On a touch screen: the touch bar

An on-screen keyboard has no Esc, Tab, Ctrl or arrow keys, and an agent's
prompts need them (Claude's "trust this folder" is answered with the
arrows). So while the main pointer is coarse (`useCoarsePointer`,
`(pointer: coarse)`, following a change), `TerminalView` draws
`TerminalTouchBar` under the surface, for a shell and an agent alike.

- **Keys** (`terminal/touchKeys.ts`): Esc, Shift+Tab, Tab, Ctrl and the four
  arrows, sent through the session's `input` as the bytes a hardware
  keyboard sends. The arrows follow the program's cursor-key mode
  (`term.modes.applicationCursorKeysMode`: `ESC O A` in a full-screen
  program or menu, `ESC [ A` in a shell). Esc also calls the agent's
  `onInterrupt`, as a typed Escape does.
- **Ctrl** is a toggle: the next key typed becomes its control character
  (`ctrlOf`: a letter or one of `@[\]^_` and space), then it turns off. A
  whole word that a keyboard's suggestion types at once goes as it is.
- **The focus stays in the terminal:** each key cancels its pointer and mouse
  down, so the on-screen keyboard stays open.
- **Compose** opens a real text field, where the keyboard's dictation and its
  long-press paste work (the terminal's own paste needs the clipboard API,
  which a page on plain HTTP lacks). Insert pastes the text with `term.paste`
  (bracketed when the program asked) and presses no Enter: what the person
  composes waits in the input until they send it. In the field Enter adds a
  line, Cmd/Ctrl+Enter inserts, Escape cancels.

**A finger scrolls.** A one-finger drag over the terminal is whole lines of
wheel (`terminal/touchScroll.ts`: `touchScrollStep` keeps the part of a
line left over), and does what xterm does with a wheel in each mode
(`wheelAction`), since xterm takes a wheel only from a real pointer: a
shell scrolls its scrollback (`term.scrollLines`), an alternate screen
with no mouse gets the arrows (in its cursor-key mode), and a program that
took the mouse gets SGR wheel reports (`ESC [ < 64|65 ; col ; row M`, as
Claude Code asks for) at the finger's cell. A scroll is not typing: it never
takes the terminal's size. The page does not scroll under the drag.

Locked by `touchKeys.test.ts`, `touchScroll.test.ts`,
`TerminalTouchBar.test.tsx` and the e2e `agent/terminal-touch.spec.ts` (a
touch context: Up recalls history, Ctrl then c interrupts, Compose inserts
without Enter, a swipe scrolls a shell back; a mouse gets no bar).

## When a session ends or goes away

**Restart Terminal** (`oxplow.terminal.restart { uri }`, scope
`terminal_process.write`, a person's only) replaces a terminal's process
in place, a shell's or an agent's. It is in an agent session page's ☰ menu
and Quick Open while that page is active, and in the Terminal page strip's
row menu for each shell. Every surface offers it while a process runs in
its pane (`useLiveTerminals` / `useTerminalLive`, and `agentTerminalLive`
for Quick Open, from `useTerminalSession.ts`); an ended pane offers Start
Again instead. `restart_terminal` refuses when no PTY is registered for
the URI: no pane would follow the replacement, so it would start a process
nobody sees (`restart_refuses_a_session_with_nothing_running`). It stops
the old PTY process and opens the same URI again at the same terminal
size, keeping who owns the size: a shell as a new `$SHELL -l` in its
directory (`a_shell_terminal_restarts_in_place`); an agent session by
launching the selected harness again with the same session URI, current
conversation binding and worktree.
The normal launch resolves the currently installed executable. Codex's TUI
rejoins the last conversation opened in the pane through its
[observer](./agent-model.md#codex-its-tui-on-a-thread-oxplow-observes).
Attached views follow a `restart` event on the old PTY and replay the
replacement; a launch failure leaves them with the Retry banner.

A session's process exiting sends `{type:"exit", exitCode}`; the registry
then unregisters it (`TerminalSessionRegistry`'s forwarder removes it from
both maps), so attaching to its key spawns a fresh one instead of replaying
the dead one. The pane shows **Session ended (exit N)** with **Start Again**
and takes no keys meanwhile (they must not reach the next session).

A session that never got a process shows the same banner. When the open
itself fails for a reason other than a stop — Codex not installed where
oxplow looks, any launch error raised before a PTY exists — the pane
takes the ended state with a `launch_failed` outcome: **Couldn't start the
session: <the error>** and **Retry** (`failedLaunch` in `terminalSession.ts`;
the same reopen, so the person can fix the cause and retry without
reopening the tab). It takes no keys, and a reconnect tries the open again.

The pane opens its session through one `openSession` path — first mount,
Start Again, and `onRemoteReconnect` (the daemon came back). Opening again returns the same id
for a session that survived or a new one. A surviving session's output of the
gap reached nobody, so the screen is drawn again from the replay, and what
arrived while it opened is written after it unless the replay ends with it
(`replayed`). For a new one the screen is
reset and the new session's replay is written under a dim "the previous
session ended; this one was started again" line. Helpers in
`components/terminalSession.ts`.

**Ending a session's processes.** portable-pty makes each pane's child the
leader of its own session and process group, outside the daemon's group, so
the group is everything the pane started: an agent's workers, its tool
processes, a shell's jobs. Killing a pane (`PtyManager::kill`, which every
stop goes through: `TerminalSessionRegistry::close`, an agent session's
stop or close, a thread's close) ends that group, not just the child. The
group gets a SIGHUP, as a closed terminal gives it, and a SIGKILL after
`HANGUP_GRACE` (500 ms) if anything ignored it (`end_tree`). The kill runs
off the manager's owner loop, so one slow kill doesn't hold the other panes.
The daemon's exit ends every pane at once (`Services::shutdown` →
`TerminalSessionRegistry::close_all` → `PtyManager::shutdown`): its
`process::exit` runs no destructors, and no signal to the daemon's own
group reaches the panes' groups.

## Terminals are rows

A stream's terminals are rows of the `terminal` table (`id`, `stream_id`,
`title`, `position`, `created_at`, `dir`; `SqliteTerminalStore`), read as the model
`v_terminal` (with its `uri`, `oxplow:oxplow/terminal?id=trm3`) and named by
the `oxplow/terminal` resource. Three commands (`commands/terminal.rs`, scope
`terminals.write`) write them: `oxplow.terminal.open { stream, title?, dir? }`
(`dir`: where its shell starts, relative to the worktree or absolute;
Open In ▸ Terminal sets it, and `terminal_cwd` falls back to the worktree
when it is not a directory when the shell starts; an agent's is a relative
path with no `..`, so its terminals stay in its stream's worktree; the
window shows the new one by its title, in the Terminal page's view;
auto-numbered "Terminal N": one past the highest numbered title and never
below the count, so a generated title never repeats after renames; answers
`{ id, uri, title }`; an agent opens only in its own stream),
`oxplow.terminal.rename { terminal, title }` (undoable) and
`oxplow.terminal.close { terminal }` (`External`: the shell the registry keeps
under the URI ends, then the row goes; a person's — an agent is refused — and
confirmed; the last terminal may close). They log `terminal.opened@1`,
`renamed@1` and `closed@1`. A stream's archive ends its terminals' shells and
deletes their rows with it.

The Terminal page is a page over the rows (above). A stream with none when
the page first opens gets one (once per page: closing the last leaves the
page empty with **New Terminal**). The old pane-target strings (`shell`, `shell:<id>`,
`ses3`) and the page-memory list of terminals are gone; a shell is its URI.
Not migrated: terminals the page memory held (shells re-spawn after a restart
anyway; a renamed title is lost once). Terminal output takes no comments:
a buffer that scrolls, wraps and evicts has nothing stable to anchor to (a
session's transcript is what to comment on).

The strip (`TerminalTabStrip.tsx`) runs on the shared
`useSlideoutStrip` hook (`.context/usability.md` → "Hover reveals, click
rearranges"), so it behaves exactly like the `Navigator`: **hovering a
glyph shows its title as a tooltip and nothing else**; the panel expands
only on a click (the bottom-pinned `terminal-tab-expand` chevron, or the
strip's dead space) and closes on a background click, pointer-leave,
Escape, or an outside press. Clicking a glyph activates that terminal;
rename and close are right-click menu items on the panel row (rename
opens an inline input there, opening the panel again — pressing the menu,
outside the panel, closed it; the last terminal may close). Close is **not** an inline `InlineConfirm` `×` anymore — it
matches the stream/thread nav.

Two behaviors the hook fixed here, both previously hand-rolled
and wrong: the strip had **no outside-press dismissal at all** (only
Escape), so the panel could sit over the xterm surface swallowing clicks;
and its close timer cleared `renamingId` outright, so drifting the
pointer away mid-rename **silently discarded the edit**. An open rename
now passes the hook's `guard`, which suppresses the passive closes
(pointer-leave, background click) while leaving the explicit ones
(Escape, outside press, the collapse chevron) working.

- **Each pane is keyed by its terminal's URI**, so a stream switch mounts
  the other stream's panes against their own worktrees.
- **Close ends, switch detaches.** Closing is the command; a pane's unmount
  only detaches (`closeTerminalSession`), so switching terminals, streams or
  closing the whole Terminal page tab leaves the shells running and a
  re-attach replays the buffer. The open one is history state
  (`terminalActive`, `Record<streamId, terminalId>`).

## File-path and URL link providers

`apps/desktop/src/terminal-link-provider.ts` exports two pieces:

- **`findFilePathMatches(line)`** — pure scanner. Given a line of
  text, returns ranges + optional `:line` / `:line:col` for every
  string that looks like a file reference. Unit-tested in
  `terminal-link-provider.test.ts`. Detection rules:
  - Tokens are runs of `[\w./@~+-]+` optionally followed by `:N` or
    `:N:M`.
  - Leading `'"`(\[<` and trailing `.,;!?)\]}>'"\`` punctuation are
    trimmed (so `(see foo.ts:42).` extracts `foo.ts:42`).
  - Tokens preceded by `scheme://` (or any scheme-followed-by-colon-
    and-slashes prefix) are rejected — URLs stay URLs.
  - Email-shaped tokens are rejected.
  - With no slash, the token must look like `name.ext` where the
    extension starts with a letter and stem contains a letter (rules
    out version strings like `1.5`).
- **`installFilePathLinkProvider(term, { onActivate })`** — registers
  an xterm `ILinkProvider` that scans each visual line, calls
  `findFilePathMatches`, and yields ILink ranges. A wrapped line is
  one line whichever of its rows xterm asks about (`readWrappedLine` walks
  to its first row, 40 rows at most either way), so a link on any row, or
  across two, is found. On click, `onActivate(match)` fires with the
  raw path text plus optional line/column. **The shape scan is memoized
  per row text** (`createMemoizedScanner`, a bounded LRU — a hit refreshes
  recency)
  so xterm's per-visible/hovered-row `provideLinks` calls don't re-run
  the regex over unchanged rows on every scroll/hover — the key
  is the row text, so a content change auto-invalidates. The
  `validatePath` gate is **not** cached (the workspace index can change);
  it's applied fresh on each call over the cached shape matches. `TOKEN_RE`
  is module-level (compiled once).

The surface wires `onActivate` to its `onOpenFile` prop, resolving
relative paths against the prop `worktreePath` first (`/`-prefixed
paths pass through; `~/` paths are dropped — the frontend doesn't
know HOME).

**Web URLs are links too.** `findUrlMatches(line)` finds `http(s)://…`
(prose punctuation after one trimmed, a closing parenthesis kept when the
URL opened it), and `installUrlLinkProvider` registers them: a click opens
the system browser (`openInBrowser`).

**Extensions' `links:` are links too** (`installRuleLinkProvider`, the
rules read fresh from `extensionsNow()` on each scan): a click follows the
URI (`followRuleLink`: a web URL in the browser, an oxplow URI's page),
and the menu has its Open In ▸ and commands.

**The right-click menu knows the link under the pointer.** Both providers
take `onHover(match | null)` (xterm's `ILink.hover` / `leave`); the
surface keeps the hovered link, and its menu puts that link's items first.
Only a left click activates a link (xterm calls `activate` on any button).
The URL provider is registered first, so a path inside a URL is the URL's.
The menu's link items
(`terminalMenuItems({ link })`) are Open In ▸ (`openIn.ts`) and Copy path /
Copy link. A path resolves as a click does (`resolveClickedPath`); one that
ends in `/` is a directory, any other a file (the terminal can't tell).

## Path resolution and caveats

- Relative paths resolve against the session's **live cwd**, falling
  back to `stream.worktree_path`. On click, `resolveClickedPath`
  (`terminal/TerminalSurface.tsx`, through the session's `cwd`) calls the `terminal_session_cwd` IPC, which reads
  the child process's cwd by pid (the pty exposes `PaneHandle.pid`; the
  `TerminalSessionRegistry` stashes it; `read_process_cwd` reads
  `/proc/<pid>/cwd` on Linux / `lsof -d cwd` on macOS — no extra crate).
  This makes a path printed after `cd`ing into a subfolder open
  correctly. **Caveat:** only the `shell` pane benefits — its child *is*
  the shell, so the pid's cwd tracks `cd`; an agent pane's child is the
  agent, which doesn't `cd`, so its cwd is the worktree anyway.
- A missing target is benign: `handleOpenFile` (`window/useWindowOpeners.ts`) shows a
  friendly "File not found: <path>" at `warn`, not an error with the
  raw OS code — so a stale link doesn't look like a crash.
- Absolute paths outside the worktree open as-is — the App.tsx
  callback strips the worktree prefix when present and otherwise
  forwards the absolute path; oxplow's `readWorkspaceFile` will
  surface a missing-file error if the path isn't readable.
- Wide CJK characters can misalign link ranges by a cell because the
  provider assumes one cell per char — clicks still work because the
  match `text` is passed to `onOpenFile` directly, not derived from
  cell coordinates.

## Adding a new link kind

Compose a separate xterm link provider rather than expanding
`findFilePathMatches`. xterm allows multiple registered providers;
each scans the same line. Examples for the future:

- Stack-trace formats from non-rust/non-js languages
  (`File "x.py", line 42`, `at com.foo.Bar(Bar.java:42)`).

## When to update this doc

- Added a new xterm addon (WebLinks, search, image, …) → list it.
- Changed how the link provider resolves paths (e.g. picked up the
  pty's live cwd) → update the resolution section.
- Added a new `TerminalView` mount site (today: the `terminal` viz and
  the agent session's page) → call out the new host.
- Made another URI open a PTY (today: a terminal, an agent session) → note what
  the backend spawns for it.
- Changed how terminals are opened, listed or closed → update "Terminals are rows".
- Changed the tab strip's expand/collapse behavior → change it in
  `components/useSlideoutStrip.ts` (shared with the `Navigator`), not
  here; update "Terminals are rows" only if the strip stops using it.


## Focus

A terminal takes the focus when it is shown and when its session finishes
opening, and both ask `typingElsewhere` first: a person typing in a field
elsewhere keeps the focus. Without that, the blur closes an entry that
cancels on blur, such as a new thread's title in the Navigator.
