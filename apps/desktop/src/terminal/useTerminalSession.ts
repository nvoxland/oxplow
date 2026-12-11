/// A terminal's session (`.context/terminal.md` "The terminal viz and its
/// host"): the PTY its URI names — an `oxplow/terminal` shell or an
/// `oxplow/agent_session`'s harness — opened at the surface's size and
/// replayed into it, followed (output, exit), and opened again when it
/// must be: Start Again, the daemon coming back, the host moving it to
/// another conversation (`conversation` changing). What the person types
/// goes straight to the terminal's URI: the daemon keeps it in order and
/// holds it until the PTY is up.
/// An agent's (`startOnActivate`) spawns nothing until it is shown, but
/// attaches at once to one that runs. Unmounting detaches: the process
/// keeps running.
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { Terminal } from "@xterm/xterm";

import { desktopBridge, onRemoteReconnect } from "../api.js";
import { logUi } from "../logger.js";
import { typingElsewhere } from "../typingElsewhere.js";
import {
  type ExitOutcome,
  type Grid,
  failedLaunch,
  mayStartNow,
  ownedElsewhere,
  readSessionMessage,
  reopened,
  replayed,
  RESTARTED_NOTICE,
} from "../components/terminalSession.js";

/** A PTY session's output or exit, as `pty:event` carries it. */
interface TerminalEvent {
  sessionId: string;
  message: string;
}

export interface TerminalSessionOptions {
  /** An agent's: spawn only once shown (attach to a running one at once). */
  startOnActivate?: boolean;
  /** Its view is on screen. */
  shown: boolean;
  /** What it is bound to (an agent's conversation); a change opens it
   *  again once the running process has exited, or now if it had. */
  conversation?: string | null;
}

export interface TerminalSession {
  /** The surface opened: follow the session into `term`, opening it at
   *  `pane` (the room the pane measured; the terminal's own size when
   *  omitted). It ends with the next attach, or when the pane unmounts. */
  attach(term: Terminal, pane?: Grid): void;
  /** What xterm sent (oxplow never types at an agent), binary input, and a
   *  resize — in order. `typed` is whether a person made it (a key, a paste,
   *  the touch bar): only that takes the terminal's size; xterm's answers to
   *  a program's queries are written but take nothing. */
  input(data: string, typed: boolean): void;
  binary(data: string): void;
  resize(cols: number, rows: number): void;
  /** Take the terminal's size for this pane (Fit to this device): its grid
   *  becomes `cols` × `rows` though another client typed into it last. */
  fit(cols: number, rows: number): void;
  /** The terminal's grid, as the client typing into it set it; null until
   *  the session opens. A pane draws this grid, scaled down to fit. */
  grid: Grid | null;
  /** Another page load owns the size (the daemon says so): the pane is
   *  watching. */
  ownedElsewhere: boolean;
  /** Open it again (Start Again, Retry). */
  reopen(): void;
  /** The session's live working directory, for relative links. */
  cwd(): Promise<string | null>;
  /** Its process exited (or never started): why. */
  ended: { exitCode: number | null; outcome: ExitOutcome } | null;
}

/** The URIs whose pane has a running process attached (opened, not yet
 *  ended): what Restart Terminal is offered for (`agentTerminalLive`).
 *  Replaced, never changed, so a snapshot of it is stable. */
let liveUris: ReadonlySet<string> = new Set();
const liveListeners = new Set<() => void>();
function setLive(uri: string, live: boolean) {
  if (liveUris.has(uri) === live) return;
  const next = new Set(liveUris);
  if (live) next.add(uri);
  else next.delete(uri);
  liveUris = next;
  for (const listener of liveListeners) listener();
}
function subscribeLive(listener: () => void) {
  liveListeners.add(listener);
  return () => void liveListeners.delete(listener);
}

/** The URIs a pane shows a running process for. */
export function useLiveTerminals(): ReadonlySet<string> {
  return useSyncExternalStore(subscribeLive, () => liveUris);
}

/** Whether a pane shows a running process for `uri`. */
export function useTerminalLive(uri: string | null): boolean {
  const live = useLiveTerminals();
  return uri !== null && live.has(uri);
}

export function useTerminalSession(uri: string, opts: TerminalSessionOptions): TerminalSession {
  const sessionIdRef = useRef<string | null>(null);
  const uriRef = useRef(uri);
  uriRef.current = uri;
  const reopenRef = useRef<(() => void) | null>(null);
  const activateRef = useRef<(() => void) | null>(null);
  const activatedRef = useRef(false);
  const endedRef = useRef(false);
  const launchFailedRef = useRef(false);
  const [ended, setEndedState] = useState<{ exitCode: number | null; outcome: ExitOutcome } | null>(null);
  const [grid, setGrid] = useState<Grid | null>(null);
  // Who owns the size, and which page load this is: the daemon says both.
  const [owners, setOwners] = useState<{ owner: string | null; you: string | null }>({ owner: null, you: null });
  const youRef = useRef<string | null>(null);
  // The room the pane measured, in cells: what a session is opened at (the
  // terminal's own size is the owner's, not this pane's).
  const paneRef = useRef<Grid | null>(null);
  // Ended or not is what the pane shows; live is the same fact, for the
  // tab menu and `when`.
  const setEnded = useCallback(
    (next: { exitCode: number | null; outcome: ExitOutcome } | null) => {
      setEndedState(next);
      setLive(uri, next === null);
    },
    [uri],
  );
  const live = useRef({ shown: opts.shown, startOnActivate: !!opts.startOnActivate });
  live.current = { shown: opts.shown, startOnActivate: !!opts.startOnActivate };

  // The host moved it to another conversation: open that one once the
  // old process has exited, or now if it already had.
  const restartPendingRef = useRef(false);
  const conversationSeen = useRef(opts.conversation);
  useEffect(() => {
    if (opts.conversation === conversationSeen.current) return;
    conversationSeen.current = opts.conversation;
    if (endedRef.current) reopenRef.current?.();
    else restartPendingRef.current = true;
  }, [opts.conversation]);

  useEffect(() => {
    if (opts.shown) activateRef.current?.();
  }, [opts.shown]);

  // Ends the attachment there is: its subscriptions, the reconnect's reopen
  // among them.
  const detachRef = useRef<(() => void) | null>(null);

  // Unmounted: detach, never kill (closing is the row's command). No pane
  // shows it now.
  useEffect(
    () => () => {
      detachRef.current?.();
      const sessionId = sessionIdRef.current;
      sessionIdRef.current = null;
      if (sessionId) void desktopBridge().closeTerminalSession(sessionId);
      setLive(uriRef.current, false);
    },
    [],
  );

  const attach = useCallback(
    (term: Terminal, pane?: Grid) => {
      detachRef.current?.();
      if (pane) paneRef.current = pane;
      const mounted = performance.now();
      let disposed = false;
      // What arrives while the session opens: the answer's replay may hold
      // it or not (`replayed`). With no session shown yet, it waits for one.
      const pendingEvents: TerminalEvent[] = [];
      let opening = false;
      let followRestart = false;
      const applyEvent = (event: TerminalEvent) => {
        const msg = readSessionMessage(event.message);
        if (msg?.kind === "data") term.write(msg.bytes);
        if (msg?.kind === "size") {
          setGrid({ cols: msg.cols, rows: msg.rows });
          setOwners({ owner: msg.owner, you: youRef.current });
        }
        if (msg?.kind === "restart") {
          endedRef.current = true;
          sessionIdRef.current = null;
          restartPendingRef.current = false;
          if (opening) followRestart = true;
          else openSession(true);
        }
        if (msg?.kind === "exit") {
          endedRef.current = true;
          launchFailedRef.current = msg.outcome.kind === "launch_failed";
          if (restartPendingRef.current && !launchFailedRef.current) {
            restartPendingRef.current = false;
            reopenRef.current?.();
            return;
          }
          setEnded({ exitCode: msg.exitCode, outcome: msg.outcome });
        }
      };
      const unsubscribe = desktopBridge().onTerminalEvent((event) => {
        if (sessionIdRef.current === null) {
          pendingEvents.push(event);
          return;
        }
        if (event.sessionId !== sessionIdRef.current) return;
        if (opening) pendingEvents.push(event);
        applyEvent(event);
      });

      const openSession = (again: boolean) => {
        if (opening || disposed) return;
        opening = true;
        if (sessionIdRef.current !== null) pendingEvents.length = 0;
        const room = paneRef.current ?? { cols: term.cols, rows: term.rows };
        logUi("info", "opening terminal session", { uri, cols: room.cols, rows: room.rows, again });
        // Where a switch back to a terminal spends its time, in the log.
        const asked = performance.now();
        void desktopBridge()
          .openTerminalSession(uri, room.cols, room.rows)
          .then(({ sessionId, replayB64, cols, rows, owner, you }) => {
            if (disposed) {
              void desktopBridge().closeTerminalSession(sessionId);
              return;
            }
            // The answer's grid and owner are the terminal's now, whether or
            // not the session is the one this pane already shows (it may
            // have missed a size event while its socket was down).
            setGrid({ cols, rows });
            youRef.current = you ?? null;
            setOwners({ owner: owner ?? null, you: you ?? null });
            const same = reopened(sessionIdRef.current, sessionId) === "same";
            if (again) {
              term.reset();
              if (!same) term.write(RESTARTED_NOTICE);
            }
            sessionIdRef.current = sessionId;
            if (!same) {
              endedRef.current = false;
              launchFailedRef.current = false;
              setEnded(null);
            }
            const answered = performance.now();
            const timing = (decoded: number) => ({
              uri,
              replayBytes: replayB64?.length ?? 0,
              sinceMountMs: Math.round(answered - mounted),
              answerMs: Math.round(answered - asked),
              decodeMs: Math.round(decoded - answered),
              drawnMs: Math.round(performance.now() - answered),
            });
            // The ring buffer: the screen as it was left.
            let bytes = new Uint8Array();
            if (replayB64) {
              try {
                const bin = atob(replayB64);
                bytes = new Uint8Array(bin.length);
                for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
                const decoded = performance.now();
                term.write(bytes, () => logUi("info", "terminal replay drawn", timing(decoded)));
              } catch {}
            }
            const since = pendingEvents.splice(0).filter((event) => event.sessionId === sessionId);
            const isOutput = (event: TerminalEvent) => readSessionMessage(event.message)?.kind === "data";
            const output = since.filter(isOutput);
            const held = replayed(
              bytes,
              output.flatMap((event) => {
                const msg = readSessionMessage(event.message);
                return msg?.kind === "data" ? [msg.bytes] : [];
              }),
            );
            const drawn = new Set(output.slice(0, held));
            // The same session's other news (its size, its exit) was taken
            // as it came.
            for (const event of since) if (!drawn.has(event) && (!same || isOutput(event))) applyEvent(event);
            if (same) return;
            // Not from a field the person is typing in elsewhere.
            if (live.current.shown && !(term.element && typingElsewhere(term.element))) term.focus();
            logUi("info", "terminal session opened", { uri, sessionId, again });
          })
          .catch((error) => {
            logUi("error", "terminal session open failed", { uri, error: String(error) });
            // No process: say why where "Session ended" shows, with Retry.
            endedRef.current = true;
            launchFailedRef.current = true;
            setEnded(failedLaunch(error));
          })
          .finally(() => {
            opening = false;
            if (followRestart) {
              followRestart = false;
              openSession(true);
            }
          });
      };
      activatedRef.current = false;
      activateRef.current = () => {
        if (activatedRef.current) return;
        activatedRef.current = true;
        openSession(false);
      };
      reopenRef.current = () => openSession(true);
      const { startOnActivate, shown } = live.current;
      if (mayStartNow(startOnActivate, shown)) {
        activateRef.current();
      } else {
        // Hidden and not started: attach to one that already runs (a
        // lookup spawns nothing); otherwise wait to be shown.
        void desktopBridge()
          .lookupTerminalSession(uri)
          .then((running) => {
            if (running && !disposed) activateRef.current?.();
          })
          .catch(() => {});
      }
      // The daemon came back: opening again keeps a live session and
      // replaces a dead one.
      const offReconnect = onRemoteReconnect(() => {
        if (!endedRef.current || launchFailedRef.current) openSession(true);
      });
      detachRef.current = () => {
        detachRef.current = null;
        disposed = true;
        unsubscribe();
        offReconnect();
        reopenRef.current = null;
        activateRef.current = null;
      };
    },
    [uri, setEnded],
  );

  const send = useCallback(
    (message: TerminalMessage) => {
      // An ended session takes no keys: they must not reach the next one.
      if (endedRef.current && message.type !== "resize") return;
      desktopBridge().terminalInput(uri, encode(message));
    },
    [uri],
  );

  const cwd = useCallback(async () => {
    const id = sessionIdRef.current;
    return id ? desktopBridge().terminalSessionCwd(id) : null;
  }, []);

  return {
    attach,
    input: (data, typed) => send({ type: "input", data, ...(typed ? { typed: true as const } : {}) }),
    binary: (data) => send({ type: "input-binary", data }),
    resize: (cols, rows) => {
      paneRef.current = { cols, rows };
      send({ type: "resize", cols, rows });
    },
    fit: (cols, rows) => {
      paneRef.current = { cols, rows };
      send({ type: "resize", cols, rows, take: true });
    },
    grid,
    ownedElsewhere: ownedElsewhere(owners.owner, owners.you),
    reopen: () => reopenRef.current?.(),
    cwd,
    ended,
  };
}

/** One message to a terminal; `data` is what xterm gave (text for
 *  `input`, a byte per character for `input-binary`). */
type TerminalMessage =
  | { type: "input"; data: string; typed?: true }
  | { type: "input-binary"; data: string }
  | { type: "resize"; cols: number; rows: number; take?: true };

/** `message` as the PTY's protocol reads it (`oxplow_app::terminal_sessions`). */
function encode(message: TerminalMessage): string {
  switch (message.type) {
    case "input":
      return JSON.stringify({
        type: "input",
        bytes: utf8ToBase64(message.data),
        ...(message.typed ? { typed: true } : {}),
      });
    case "input-binary":
      return JSON.stringify({ type: "input-binary", bytes: binaryToBase64(message.data) });
    default:
      return JSON.stringify(message);
  }
}

function binaryToBase64(data: string) {
  let binary = "";
  for (let i = 0; i < data.length; i++) {
    binary += String.fromCharCode(data.charCodeAt(i) & 0xff);
  }
  return btoa(binary);
}

/** A JS string as UTF-8 bytes, then base64: `btoa()` alone refuses any
 *  character above U+00FF (a pasted smart quote or emoji). */
function utf8ToBase64(data: string) {
  const bytes = new TextEncoder().encode(data);
  let binary = "";
  // Chunked: `apply` with a large array exceeds the argument limit.
  const chunkSize = 0x8000;
  for (let i = 0; i < bytes.length; i += chunkSize) {
    binary += String.fromCharCode.apply(null, Array.from(bytes.subarray(i, i + chunkSize)));
  }
  return btoa(binary);
}
