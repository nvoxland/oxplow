/// The terminal's surface (`.context/terminal.md` "The terminal viz and
/// its host"): the one xterm.js host — the screen, the font it opens in,
/// the keys and gestures oxplow adds (Cmd+V, Shift+Enter, Page Up/Down,
/// Escape, paste, the agent input bus, file-path links) —
/// and nothing about a session. What the person types comes out through
/// `onData` / `onBinary`, a fit through `onResize`; `onOpened` hands the
/// opened terminal to whoever writes to it (`useTerminalSession`).
import { installTouchScroll, wheelAction } from "./touchScroll.js";
import { useCallback, useEffect, useRef, type MouseEvent } from "react";
import { gridFontSize, gridScale, type Grid } from "../components/terminalSession.js";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";

import { desktopBridge } from "../api.js";
import { logUi } from "../logger.js";
import { shouldHandleTerminalPageKey } from "../terminal-scroll.js";
import { addToContext } from "../contextBasket.js";
import { useContextMenu } from "../components/useRowContextMenu.js";
import { terminalMenuItems } from "./terminalMenu.js";
import { terminalSelectionWhat } from "./terminalSelection.js";
import { subscribeAgentInput } from "../agent-input-bus.js";
import { installFilePathLinkProvider, installRuleLinkProvider, installUrlLinkProvider, type FilePathLinkActivation } from "../terminal-link-provider.js";
import { extensionsNow } from "../extensionsStore.js";
import { rulesOf } from "../linkRules.js";
import type { MenuItem } from "../menu.js";
import { followRuleLink, linkRefOf, openInBrowser, openInForPath, openInForRef, withLinkOffers } from "../openIn.js";
import { typingElsewhere } from "../typingElsewhere.js";
import { isMacPlatform } from "../keybindings.js";
import { optionKeySequence } from "./optionKeys.js";
import { copyText, readText } from "../clipboard.js";

/** The terminal's font size, px: its cells are measured in it. */
const TERMINAL_FONT_SIZE = 13;

export const XTERM_THEME = {
  background: "#1c1f24",
  foreground: "#e6e8ec",
  cursor: "#5b8cf5",
  cursorAccent: "#1c1f24",
  selectionBackground: "#1f2a44",
  black: "#3f4451",
  red: "#e05561",
  green: "#8cc265",
  yellow: "#d18f52",
  blue: "#4aa5f0",
  magenta: "#c162de",
  cyan: "#42b3c2",
  white: "#e6e6e6",
  brightBlack: "#4f5666",
  brightRed: "#ff616e",
  brightGreen: "#a5e075",
  brightYellow: "#f0a45d",
  brightBlue: "#4dc4ff",
  brightMagenta: "#de73ff",
  brightCyan: "#4cd1e0",
  brightWhite: "#ffffff",
} as const;

/**
 * Read the system clipboard as text. Prefers Electron's main-process
 * clipboard (via IPC) because navigator.clipboard.readText() in the
 * renderer rejects with "Document is not focused" on a fast Cmd-Tab →
 * Cmd+V and returns empty for non-text-primary flavors set by other
 * apps. Falls back to navigator.clipboard if the IPC path isn't wired.
 */
/**
 * Resolve a path detected in terminal output against the active
 * stream's worktree. Absolute paths are returned as-is; `~/...` is
 * left unresolved (frontend doesn't know HOME) and dropped; relative
 * paths join onto the worktree. Returns null when the path can't be
 * resolved (no worktree + relative path).
 */
function resolveAgainstWorktree(path: string, worktree: string | undefined): string | null {
  if (!path) return null;
  if (path.startsWith("/")) return path;
  if (path.startsWith("~/")) return null;
  if (!worktree) return null;
  const trimmed = worktree.endsWith("/") ? worktree.slice(0, -1) : worktree;
  // Strip explicit ./ to keep the joined path tidy.
  const rel = path.startsWith("./") ? path.slice(2) : path;
  return `${trimmed}/${rel}`;
}

/// Resolve a clicked terminal path to an absolute path for the editor.
/// Absolute paths pass through; `~/` is dropped (frontend doesn't know HOME).
/// A relative path is resolved against the session's *live* cwd — so a path
/// printed after `cd`ing into a subdir opens correctly — falling back to the
/// worktree root when the cwd can't be determined (dead session, unsupported
/// platform).
async function resolveClickedPath(
  text: string,
  cwd: (() => Promise<string | null>) | undefined,
  worktree: string | undefined,
): Promise<string | null> {
  if (!text) return null;
  if (text.startsWith("/")) return text;
  if (text.startsWith("~/")) return null;
  const live = cwd ? await cwd() : null;
  return resolveAgainstWorktree(text, live ?? worktree);
}

async function readClipboard(): Promise<string> {
  const api = desktopBridge() as { clipboardReadText?: () => Promise<string> };
  if (api?.clipboardReadText) {
    try {
      return await api.clipboardReadText();
    } catch {
      // fall through to navigator.clipboard
    }
  }
  try {
    return (await readText()) ?? "";
  } catch {
    return "";
  }
}

export interface TerminalSurfaceProps {
  /** On screen: it takes the keys and the agent input bus. */
  shown: boolean;
  /** The terminal's URI: what its menu's Add to Context names. */
  uri: string;
  /** The terminal opened at a real size: write to it, and open the
   *  session at the `pane`'s room, in cells. */
  onOpened(term: Terminal, pane: Grid): void;
  /** What xterm sent (`input`), or binary input. `typed` is whether a
   *  person made it (a key, a paste, the IME): xterm's answers to a
   *  program's queries and its focus reports reach `onData` too. */
  onData(data: string, typed: boolean): void;
  onBinary(data: string): void;
  /** The pane measured a new size (the cells it has room for). */
  onResize(cols: number, rows: number): void;
  /** The terminal's grid, as the client typing into it set it: the pane
   *  draws it, in a smaller font when it has less room; null follows the
   *  pane. */
  grid?: Grid | null;
  /** Plain Escape: Claude Code cancels its turn on it without a Stop
   *  hook, so the host records the interrupt. The byte still goes. */
  onInterrupt?(): void;
  /** Relative paths in the output resolve against this, unless `cwd`
   *  answers the session's live directory. */
  worktreePath?: string;
  cwd?(): Promise<string | null>;
  /** A clicked file path, absolute, with its line and column. */
  onOpenFile?(absPath: string, line?: number, column?: number): void;
  /** Which path-shaped tokens are links (real workspace files); all when
   *  omitted. */
  isLinkablePath?(path: string): boolean;
}

export function TerminalSurface({
  shown,
  uri,
  grid = null,
  onOpened,
  onData,
  onBinary,
  onResize,
  onInterrupt,
  worktreePath,
  cwd,
  onOpenFile,
  isLinkablePath,
}: TerminalSurfaceProps) {
  const hostRef = useRef<HTMLDivElement>(null);
  const termRef = useRef<Terminal | null>(null);
  // The cells the pane has room for, and the grid it draws: the terminal's
  // own (another client may own its size), scaled down to fit.
  const paneRef = useRef<Grid | null>(null);
  const gridRef = useRef<Grid | null>(grid);
  gridRef.current = grid;
  const applyGrid = useCallback(() => {
    const term = termRef.current;
    const pane = paneRef.current;
    const target = gridRef.current ?? pane;
    if (!term || !pane || !target) return;
    if (term.cols !== target.cols || term.rows !== target.rows) term.resize(target.cols, target.rows);
    // Smaller cells, not a scaled picture: xterm finds the cell under the
    // pointer from its own measure, which a transform makes wrong. At the
    // smallest readable font the rest is clipped (the notice offers Fit).
    const size = gridFontSize(TERMINAL_FONT_SIZE, gridScale(pane, target));
    if (term.options.fontSize !== size) term.options.fontSize = size;
  }, []);
  useEffect(applyGrid, [grid?.cols, grid?.rows, applyGrid]);
  // A paste is the person's: it takes the terminal's size like a key.
  const pasteTyped = useCallback((term: Terminal, text: string) => {
    typedRef.current.depth++;
    try {
      term.paste(text);
    } finally {
      typedRef.current.depth--;
    }
  }, []);
  // Whether the input xterm is sending now is a person's: set around a key,
  // a paste or an IME commit, and for the tick after (xterm sends a commit
  // from a timer).
  const typedRef = useRef({ depth: 0, until: 0 });
  const menu = useContextMenu();
  // The link under the pointer (the link providers' hover / leave): the
  // right-click menu's Open In ▸ is for it.
  const hovered = useRef<{ kind: "path"; match: FilePathLinkActivation } | { kind: "url"; url: string } | null>(null);
  /** The hovered link's items: Open In ▸ and its Copy. */
  const linkItems = async (): Promise<MenuItem[]> => {
    const link = hovered.current;
    if (!link) return [];
    const copy = (id: string, label: string, text: string): MenuItem => ({
      id,
      label,
      enabled: true,
      run: () => void copyText(text),
    });
    if (link.kind === "url") {
      const elsewhere = openInForRef(link.url);
      return withLinkOffers([...(elsewhere ? [elsewhere] : []), copy("copy-link", "Copy link", link.url)], link.url);
    }
    const abs = await resolveClickedPath(link.match.text, props.current.cwd, props.current.worktreePath);
    if (!abs) return [];
    // A path the terminal printed may be a file or a directory; one that
    // ends in `/` is a directory.
    const target = { kind: link.match.text.endsWith("/") ? ("dir" as const) : ("file" as const), path: abs.replace(/\/+$/, "") };
    const elsewhere = openInForPath(target.kind, target.path);
    return withLinkOffers([...(elsewhere ? [elsewhere] : []), copy("copy-path", "Copy path", abs)], linkRefOf(target));
  };
  const openMenu = (event: MouseEvent) => {
    const term = termRef.current;
    if (!term) return;
    const what = terminalSelectionWhat(term, uri);
    const build = (link: MenuItem[]) =>
      terminalMenuItems({
        link,
        selection: term.getSelection(),
        mouseCaptured: term.modes.mouseTrackingMode !== "none",
        mac: isMacPlatform(),
        ...(what?.around ? { around: what.around } : {}),
        uri,
        copy: (text) => void copyText(text),
        paste: () =>
          void readClipboard()
            .then((text) => {
              if (text) pasteTyped(term, text);
            })
            .catch((error) => logUi("warn", "terminal paste: clipboard read failed", { error: String(error) })),
        add: (what) => void addToContext(what),
      });
    menu.open(event, hovered.current ? linkItems().then(build) : build([]));
  };
  // Read at event time: the terminal is set up once.
  const props = useRef({ onOpened, onData, onBinary, onResize, onInterrupt, worktreePath, cwd, onOpenFile, isLinkablePath });
  props.current = { onOpened, onData, onBinary, onResize, onInterrupt, worktreePath, cwd, onOpenFile, isLinkablePath };

  useEffect(() => {
    // A terminal that starts while the person types in a field elsewhere (a
    // new thread's title) leaves them the focus.
    const host = hostRef.current;
    if (shown && !(host && typingElsewhere(host))) termRef.current?.focus();
  }, [shown]);

  // The agent input bus (`agent_input.write`, Repair with the Agent) fills
  // the terminal on screen: `term.paste` writes through xterm's input, so
  // `onData` sends it.
  useEffect(() => {
    if (!shown) return;
    return subscribeAgentInput((text) => {
      const term = termRef.current;
      if (!term) return;
      pasteTyped(term, text);
      term.focus();
    });
  }, [shown]);

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    // xterm's `fontFamily` is read once: `--font-mono`, else a mono stack.
    const resolvedMono =
      (typeof window !== "undefined" ? getComputedStyle(document.body).getPropertyValue("--font-mono").trim() : "") ||
      'ui-monospace, SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace';
    const term = new Terminal({
      fontFamily: resolvedMono,
      fontSize: TERMINAL_FONT_SIZE,
      theme: XTERM_THEME,
      scrollback: 5000,
      cursorBlink: true,
      scrollSensitivity: 2,
      fastScrollSensitivity: 4,
      scrollOnUserInput: true,
      // A right-click opens the menu over the selection as it is: xterm's
      // default on macOS selects the word under the pointer when it judges
      // the press outside the selection, and the menu then added that word.
      rightClickSelectsWord: false,
      // Option+drag selects in the terminal while its program has the mouse
      // (Claude Code draws a selection of its own the terminal can't read).
      macOptionClickForcesSelection: true,
    });
    termRef.current = term;
    const fit = new FitAddon();
    term.loadAddon(fit);
    // The room the pane has in cells of the base font: the size it asks the
    // terminal for, whatever smaller font the grid is drawn in now.
    const measurePane = () => {
      const drawn = term.options.fontSize;
      if (drawn === TERMINAL_FONT_SIZE) return fit.proposeDimensions();
      term.options.fontSize = TERMINAL_FONT_SIZE;
      try {
        return fit.proposeDimensions();
      } finally {
        term.options.fontSize = drawn;
      }
    };

    // A web URL: a click opens the browser. Registered first, so a path
    // inside a URL (`?next=/a/b.ts`) is the URL's, not a link of its own.
    const urlLinkDisp = installUrlLinkProvider(term, {
      onActivate: openInBrowser,
      onHover: (url) => {
        hovered.current = url ? { kind: "url", url } : null;
      },
    });
    // An extension's `links:` (an issue key): its URI, a click away.
    const ruleLinkDisp = installRuleLinkProvider(term, {
      rules: () => rulesOf(extensionsNow()),
      onActivate: followRuleLink,
      onHover: (uri) => {
        hovered.current = uri ? { kind: "url", url: uri } : null;
      },
    });
    const linkProviderDisp = installFilePathLinkProvider(term, {
      onActivate: (match: FilePathLinkActivation) => {
        const open = props.current.onOpenFile;
        if (!open) return;
        void resolveClickedPath(match.text, props.current.cwd, props.current.worktreePath).then((abs) => {
          if (abs) open(abs, match.line, match.column);
        });
      },
      validatePath: (path: string) => props.current.isLinkablePath?.(path) ?? true,
      onHover: (match) => {
        hovered.current = match ? { kind: "path", match } : null;
      },
    });
    term.attachCustomKeyEventHandler((event) => {
      if (event.type !== "keydown") return true;
      // Cmd+V: xterm doesn't paste itself. Ctrl+V stays a ^V byte for the
      // program (Claude Code pastes images on it).
      if (event.metaKey && !event.ctrlKey && !event.altKey && event.key.toLowerCase() === "v") {
        event.preventDefault();
        void readClipboard()
          .then((text) => {
            if (text) pasteTyped(term, text);
          })
          .catch((error) => logUi("warn", "terminal paste: clipboard read failed", { error: String(error) }));
        return false;
      }
      // Shift+Enter: ESC+CR, a newline to Claude Code's input, not a submit.
      if (event.key === "Enter" && event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
        event.preventDefault();
        props.current.onData("\x1b\r", true);
        return false;
      }
      // Option+Left/Right/Delete: the word keys a macOS terminal sends.
      const wordKey = optionKeySequence(event, isMacPlatform());
      if (wordKey) {
        event.preventDefault();
        props.current.onData(wordKey, true);
        return false;
      }
      if (shouldHandleTerminalPageKey(event)) {
        if (term.buffer.active.type === "normal") {
          term.scrollPages(event.key === "PageUp" ? -1 : 1);
          return false;
        }
        return true;
      }
      if (event.key === "Escape" && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey) {
        props.current.onInterrupt?.();
      }
      return true;
    });
    // A modified wheel is the page's (zoom), not the terminal's scroll.
    term.attachCustomWheelEventHandler((event) => !(event.ctrlKey || event.metaKey));
    // A selection made with Option (Shift) while the program has the mouse
    // stays until a left press: xterm would report a later move or
    // right-click to the program, and a reported event (SGR, as Claude
    // Code asks for) is input, which clears the selection. So with a
    // selection there, they stop here; the menu still opens on the
    // right-click's `contextmenu`.
    const keepSelection = (e: globalThis.MouseEvent) => {
      if (!term.hasSelection() || term.modes.mouseTrackingMode === "none") return;
      if (e.type === "mousedown" ? e.button === 2 : e.buttons === 0) e.stopPropagation();
    };
    host.addEventListener("mousemove", keepSelection, true);
    host.addEventListener("mousedown", keepSelection, true);
    // A finger's drag scrolls as a wheel does (`touchScroll.ts`).
    // xterm takes a wheel only from the pointer, so this does what its wheel
    // does in each mode (`wheelAction`).
    const cellSize = () => {
      const screen = host.querySelector<HTMLElement>(".xterm-screen");
      const box = screen?.getBoundingClientRect();
      return box && term.rows > 0 && term.cols > 0 ? { box, width: box.width / term.cols, height: box.height / term.rows } : null;
    };
    const stopTouchScroll = installTouchScroll(
      host,
      () => cellSize()?.height ?? 0,
      (lines, point) => {
        const cell = cellSize();
        const at = cell
          ? {
              col: Math.min(term.cols - 1, Math.max(0, Math.floor((point.x - cell.box.left) / cell.width))),
              row: Math.min(term.rows - 1, Math.max(0, Math.floor((point.y - cell.box.top) / cell.height))),
            }
          : { col: 0, row: 0 };
        const action = wheelAction(
          {
            mouse: term.modes.mouseTrackingMode !== "none",
            alternate: term.buffer.active.type === "alternate",
            applicationCursor: term.modes.applicationCursorKeysMode,
          },
          lines,
          at,
        );
        // A scroll is no typing: it never takes the terminal's size.
        if ("scroll" in action) term.scrollLines(action.scroll);
        else props.current.onData(action.send, false);
      },
    );
    const stopKeeping = () => {
      host.removeEventListener("mousemove", keepSelection, true);
      host.removeEventListener("mousedown", keepSelection, true);
    };
    // A key, a soft keyboard's input or an IME commit is typed; so is a
    // paste (`pasteTyped`). Seen in the capture phase, before xterm's own
    // handlers send the data, and held for a tick for a composition's
    // delayed commit.
    const typing = typedRef.current;
    const hold = () => {
      typing.until = performance.now() + 100;
    };
    const typingEvents = ["keydown", "beforeinput", "input", "compositionstart", "compositionupdate", "compositionend"] as const;
    for (const type of typingEvents) host.addEventListener(type, hold, true);
    const stopTyping = () => {
      for (const type of typingEvents) host.removeEventListener(type, hold, true);
    };
    const dataDisp = term.onData((data) => props.current.onData(data, typing.depth > 0 || performance.now() < typing.until));
    const binaryDisp = term.onBinary((data) => props.current.onBinary(data));

    let disposed = false;
    let ro: ResizeObserver | null = null;
    const cleanups: (() => void)[] = [];
    // Open once the host has a size, fit, then hand it over: the session
    // starts at the measured size.
    const start = () => {
      if (disposed) return;
      if (host.clientWidth < 2 || host.clientHeight < 2) {
        requestAnimationFrame(start);
        return;
      }
      term.open(host);
      try {
        fit.fit();
      } catch {}
      if (term.cols < 2 || term.rows < 2) {
        requestAnimationFrame(start);
        return;
      }
      const handleMouseDown = () => term.focus();
      host.addEventListener("mousedown", handleMouseDown);
      // The native Edit → Paste and any paste the key handler missed.
      const handlePaste = (event: ClipboardEvent) => {
        const text = event.clipboardData?.getData("text/plain");
        if (!text) return;
        event.preventDefault();
        event.stopPropagation();
        pasteTyped(term, text);
      };
      host.addEventListener("paste", handlePaste);
      cleanups.push(() => {
        host.removeEventListener("mousedown", handleMouseDown);
        host.removeEventListener("paste", handlePaste);
      });
      paneRef.current = { cols: term.cols, rows: term.rows };
      props.current.onOpened(term, paneRef.current);
      // Debounced refits; none while hidden (`display: none` has no size,
      // and a fit would shrink the program's screen for real).
      let resizeTimer: number | null = null;
      ro = new ResizeObserver(() => {
        if (resizeTimer !== null) clearTimeout(resizeTimer);
        resizeTimer = window.setTimeout(() => {
          if (host.clientWidth < 2 || host.clientHeight < 2) return;
          try {
            const pane = measurePane();
            if (!pane || pane.cols < 2 || pane.rows < 2) return;
            paneRef.current = { cols: pane.cols, rows: pane.rows };
            props.current.onResize(pane.cols, pane.rows);
            applyGrid();
          } catch {}
        }, 80);
      });
      ro.observe(host);
    };
    // xterm measures its cells when it opens, and again only after a
    // resize: opened in the fallback font, its rows overflow once the mono
    // web font lands. So it opens once the font is in.
    const fontLoaded: Promise<unknown> =
      typeof document !== "undefined" && document.fonts
        ? document.fonts.load(`${TERMINAL_FONT_SIZE}px ${resolvedMono}`).catch(() => undefined)
        : Promise.resolve();
    void fontLoaded.then(start);

    return () => {
      disposed = true;
      cleanups.forEach((c) => c());
      stopKeeping();
      stopTouchScroll();
      stopTyping();
      ro?.disconnect();
      dataDisp.dispose();
      binaryDisp.dispose();
      linkProviderDisp.dispose();
      urlLinkDisp.dispose();
      ruleLinkDisp.dispose();
      termRef.current = null;
      term.dispose();
    };
  }, []);

  return (
    <div
      style={{ position: "relative", width: "100%", flex: 1, display: "flex", flexDirection: "column", minHeight: 0 }}
      onContextMenu={openMenu}
    >
      {menu.menu}
      {/* The gutter is on this wrapper, never the mount: FitAddon measures
          the mount, and padding it makes the row count oscillate. */}
      <div
        style={{
          flex: 1,
          minHeight: 0,
          minWidth: 0,
          width: "100%",
          boxSizing: "border-box",
          padding: 8,
          background: XTERM_THEME.background,
          display: "flex",
        }}
      >
        {/* A grid larger than the pane at the smallest font is clipped here. */}
        <div ref={hostRef} data-testid="terminal-mount" style={{ flex: 1, minHeight: 0, minWidth: 0, overflow: "hidden" }} />
      </div>
    </div>
  );
}
