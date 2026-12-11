import { useActionAnchor, useRunner } from "../commands/RunnerContext.js";
import { InlineError } from "../kit/InlineError.js";
import type { CSSProperties, ReactNode } from "react";
import { useEffect, useMemo, useRef, useState } from "react";
import { gitRebase, runCommand, runCommandInBackground, vcsDeleteBranch, vcsMerge, vcsRenameBranch } from "../api.js";
import { copyText } from "../clipboard.js";
import { openRefInWindow } from "../tabs/openRef.js";
import { pageUri, streamUri } from "../uri/uri.js";
import type { BranchRef, GroupedGitRefs } from "../vcsHistory.js";
import { readRefGroups } from "../vcsHistory.js";
import { awaitGitOp, gitOpErrorMessage } from "../git-op.js";
import type { MenuItem } from "../menu.js";
import { useRowContextMenu } from "./useRowContextMenu.js";
import { DisclosureGlyph } from "../kit/Disclosure.js";
import { formatRelative } from "./format.js";
import { InlineConfirm } from "./InlineConfirm.js";
import { Slideover } from "./Slideover.js";

export interface PickedRef {
  kind: "branch" | "tag";
  /** Branch local name (e.g. "main") for kind=branch, or tag name for kind=tag. */
  name: string;
  /** For branches, the original BranchRef (local or remote). Undefined for tags. */
  branch?: BranchRef;
}

interface Props {
  label: ReactNode;
  title?: string;
  currentBranch?: string | null;
  disabled?: boolean;
  anchor?: "top" | "bottom";
  align?: "left" | "right";
  /**
   * `select-only` — the default — renders branches as plain picker rows.
   * `manage` adds a right-click context menu on local-branch rows with
   * Checkout / Rename… / Delete actions (+ Delete (force) for unmerged
   * branches) and surfaces IntelliJ-style branch management.
   */
  mode?: "select-only" | "manage";
  /** Required when mode === "manage" for Merge/Rebase (operates on this stream's worktree). */
  streamId?: string | null;
  onPick(target: PickedRef): void | Promise<void>;
  buttonStyle?: CSSProperties;
}

/** What picking `branch` hands `onPick`. A branch's name is already its
 *  local name for both kinds (`v_branch.name`; a remote-tracking
 *  branch's remote is separate), so it checks out under that name. */
export function pickedBranch(branch: BranchRef): PickedRef {
  return { kind: "branch", name: branch.name, branch };
}

type Confirming =
  | { kind: "delete"; branch: string; force: boolean; message: string }
  | { kind: "merge" | "rebase"; other: string; message: string };

function confirmLabel(c: Confirming): string {
  if (c.kind === "delete") return c.force ? "Force delete" : "Delete";
  return c.kind === "merge" ? "Merge" : "Rebase";
}

/**
 * IntelliJ-style branch picker: button that opens a popover tree with
 * Recent / Local / Remote (grouped per-remote) / Tags sections and a filter
 * box. `onPick` runs when the user selects an entry; `currentBranch` is
 * highlighted as the active row.
 */
export function BranchPicker({
  label,
  title,
  currentBranch,
  disabled,
  anchor = "top",
  align = "right",
  mode = "select-only",
  streamId = null,
  onPick,
  buttonStyle,
}: Props) {
  const [open, setOpen] = useState(false);
  const [grouped, setGrouped] = useState<GroupedGitRefs | null>(null);
  const [loading, setLoading] = useState(false);
  const [filter, setFilter] = useState("");
  // What couldn't be read, or a missing stream; a failed command is the
  // runner's (`failure`), recorded and shown at the picker's foot.
  const [error, setError] = useState<string | null>(null);
  const runner = useRunner();
  const failure = useActionAnchor(BRANCH_PICKER);
  const [busy, setBusy] = useState(false);
  // One section open at a time (Recent first), as in the launcher; a search
  // opens every section that has a match.
  const [openSection, setOpenSection] = useState<SectionKey | null>("recent");
  const btnRef = useRef<HTMLButtonElement | null>(null);
  const popRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const [popoverCoords, setPopoverCoords] = useState<CSSProperties>({});
  const [renaming, setRenaming] = useState<{ from: string; value: string } | null>(null);
  // A destructive branch op waiting on the person's inline confirmation
  // (delete, merge and rebase are `Confirm::Destructive` commands).
  const [confirming, setConfirming] = useState<Confirming | null>(null);

  useEffect(() => {
    if (!open) return;
    function place() {
      const btn = btnRef.current;
      if (!btn) return;
      const rect = btn.getBoundingClientRect();
      const width = 340;
      const coords: CSSProperties = { position: "fixed", width };
      if (align === "right") {
        coords.left = Math.max(8, Math.min(window.innerWidth - width - 8, rect.right - width));
      } else {
        coords.left = Math.max(8, Math.min(window.innerWidth - width - 8, rect.left));
      }
      if (anchor === "top") {
        coords.bottom = window.innerHeight - rect.top + 4;
      } else {
        coords.top = rect.bottom + 4;
      }
      setPopoverCoords(coords);
    }
    place();
    window.addEventListener("resize", place);
    window.addEventListener("scroll", place, true);
    return () => {
      window.removeEventListener("resize", place);
      window.removeEventListener("scroll", place, true);
    };
  }, [open, anchor, align]);

  useEffect(() => {
    if (!open) return;
    const t = setTimeout(() => inputRef.current?.focus(), 0);
    function onKey(e: KeyboardEvent) {
      // Escape closes what is on top first: a row's menu (drawn in the
      // picker), the rename or a confirmation, each of which handles it;
      // then the picker.
      if (renaming || confirming || popRef.current?.querySelector("[data-oxplow-menu]")) return;
      if (e.key === "Escape") setOpen(false);
    }
    function onDocClick(e: MouseEvent) {
      const t = e.target as Node;
      if (popRef.current?.contains(t)) return;
      if (btnRef.current?.contains(t)) return;
      // Don't auto-close while a secondary UI (context menu, rename, delete
      // confirmation) is open on top of the popover — those render outside
      // popRef but are semantically part of this picker.
      if (renaming || confirming) return;
      setOpen(false);
    }
    window.addEventListener("keydown", onKey);
    window.addEventListener("mousedown", onDocClick);
    return () => {
      clearTimeout(t);
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("mousedown", onDocClick);
    };
  }, [open, renaming, confirming]);

  async function refresh() {
    try {
      const next = await readRefGroups();
      setGrouped(next);
    } catch (e) {
      setError(String(e));
    }
  }

  /** Run a person's git command from the picker: a failure is recorded and
   *  shows at the foot of the picker (`BRANCH_PICKER`). */
  async function act<T>(label: string, call: () => Promise<T>): Promise<T | null> {
    setBusy(true);
    setError(null);
    try {
      const ran = await runner.run(label, call, { anchor: BRANCH_PICKER });
      return ran.ok ? ran.value : null;
    } finally {
      setBusy(false);
    }
  }

  async function handleRename() {
    if (!renaming) return;
    const to = renaming.value.trim();
    const from = renaming.from;
    setRenaming(null);
    if (!to || to === from) return;
    if (!streamId) { setError("No stream selected"); return; }
    await act(`Rename ${from} to ${to}`, async () => {
      await vcsRenameBranch(streamId, from, to);
      await refresh();
    });
  }

  /** A git op's result that didn't succeed is its failure. */
  async function gitOp(start: Promise<Parameters<typeof awaitGitOp>[0]>, what: string) {
    const result = await awaitGitOp(await start);
    if (!result.success) throw new Error(gitOpErrorMessage(result, `${what} failed`));
  }

  async function handleMerge(other: string) {
    if (!streamId) { setError("No stream selected"); return; }
    const done = await act(`Merge ${other}`, async () => {
      await gitOp(vcsMerge(streamId, other, true), "merge");
      return true;
    });
    if (done) { await refresh(); setOpen(false); }
  }

  async function handleRebase(onto: string) {
    if (!streamId) { setError("No stream selected"); return; }
    const done = await act(`Rebase onto ${onto}`, async () => {
      await gitOp(gitRebase(streamId, onto, true), "rebase");
      return true;
    });
    if (done) { await refresh(); setOpen(false); }
  }

  async function handleDelete(branch: string, force: boolean) {
    if (!streamId) { setError("No stream selected"); return; }
    // Git refuses `-d` on an unmerged branch: that is a question for the
    // person (delete anyway?), not a failure.
    const unmerged = await act(`Delete ${branch}`, async () => {
      try {
        await vcsDeleteBranch(streamId, branch, force, true);
      } catch (e) {
        const msg = e instanceof Error ? e.message : String(e);
        if (!force && /not fully merged/i.test(msg)) return true;
        throw e;
      }
      await refresh();
      return false;
    });
    if (unmerged) {
      setConfirming({
        kind: "delete",
        branch,
        force: true,
        message: `Branch "${branch}" is not fully merged. Delete anyway (will discard unmerged commits)?`,
      });
    }
  }

  function runConfirmed(c: Confirming) {
    setConfirming(null);
    if (c.kind === "delete") void handleDelete(c.branch, c.force);
    else if (c.kind === "merge") void handleMerge(c.other);
    else void handleRebase(c.other);
  }

  async function toggle() {
    if (disabled) return;
    if (open) { setOpen(false); return; }
    setOpen(true);
    setError(null);
    setFilter("");
    // Read at each open: a commit, a fetch or another stream may have moved
    // them. What the last read gave shows meanwhile.
    try {
      setLoading(grouped === null);
      const next = await readRefGroups();
      setGrouped(next);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }

  const q = filter.trim().toLowerCase();

  const filtered = useMemo(() => {
    if (!grouped) return { recent: [], local: [], remotes: [], tags: [] };
    const match = (s: string) => !q || s.toLowerCase().includes(q);
    return {
      recent: grouped.recent.filter(match),
      local: grouped.local.filter((b) => match(b.name)),
      remotes: grouped.remotes
        .map((g) => ({ remote: g.remote, branches: g.branches.filter((b) => match(`${g.remote}/${b.name}`)) }))
        .filter((g) => g.branches.length > 0 || match(g.remote)),
      tags: grouped.tags.filter((t) => match(t.name)),
    };
  }, [grouped, q]);

  const isOpen = (key: SectionKey) => !!q || openSection === key;

  /** A branch row's menu (a right-click, a long press or its ›), in manage
   *  mode. */
  const menuOf = (branch: BranchRef | undefined): (() => MenuItem[]) | undefined =>
    mode === "manage" && branch ? () => branchMenu(branch) : undefined;

  /** Open `uri` in the window, and close the picker. */
  function openPage(uri: string) {
    setOpen(false);
    openRefInWindow(uri, {});
  }

  /** Put `branch` in a stream of its own, and go there. */
  async function openInNewStream(branch: string) {
    const made = await act(`New stream on ${branch}`, async () => {
      const outcome = await runCommand("oxplow.stream.create", { source: "existing", existing_branch: branch });
      return (outcome.result as { id?: string } | null)?.id ?? null;
    });
    if (made) openPage(streamUri(made));
  }

  /** What a branch's menu offers. */
  function branchMenu(b: BranchRef): MenuItem[] {
    const isLocal = b.kind === "local";
    const isCurrent = isLocal && b.name === currentBranch;
    // How git names it: a remote one with its remote (`origin/main`).
    const other = b.remote ? `${b.remote}/${b.name}` : b.name;
    const inOther = elsewhere(b, streamId);
    return [
      {
        id: "branch.checkout",
        label: "Checkout",
        enabled: !busy && !isCurrent && !elsewhere(b, streamId),
        run: () => { void pickBranch(b); },
      },
      ...(isCurrent && streamId
        ? [
            {
              id: "branch.pull",
              label: "Pull",
              enabled: !busy,
              run: () => { void act("Pull", () => runCommandInBackground("Pull", "oxplow.vcs.pull", { stream: streamId })); },
            },
            {
              id: "branch.push",
              label: "Push",
              enabled: !busy,
              run: () => { void act("Push", () => runCommandInBackground("Push", "oxplow.vcs.push", { stream: streamId })); },
            },
          ]
        : []),
      {
        id: "branch.compare",
        label: currentBranch ? `Compare with "${currentBranch}"` : "Compare with current",
        enabled: !isCurrent && !!currentBranch,
        run: () => openPage(pageUri("branch-divergence", { base: currentBranch!, head: other })),
      },
      {
        id: "branch.history",
        label: "Show History",
        enabled: true,
        run: () => openPage(pageUri("git-history", {}, { branch: other })),
      },
      inOther
        ? {
            id: "branch.go_to_stream",
            label: `Go to Stream "${b.streamTitle ?? b.streamId}"`,
            enabled: true,
            run: () => openPage(streamUri(b.streamId!)),
          }
        : {
            id: "branch.new_stream",
            label: "Open in New Stream",
            enabled: !busy && !isCurrent,
            run: () => { void openInNewStream(other); },
          },
      {
        id: "branch.new_stream_from",
        label: "New Stream from Here…",
        enabled: true,
        run: () => openPage(pageUri("new-stream", { tab: "new" }, { start_point: other })),
      },
      {
        id: "branch.copy_name",
        label: "Copy Name",
        enabled: true,
        run: () => { void copyText(other); },
      },
      {
        id: "branch.merge",
        label: currentBranch ? `Merge "${other}" into "${currentBranch}"` : `Merge "${other}" into current`,
        enabled: !busy && !isCurrent && !!streamId && !!currentBranch,
        run: () => setConfirming({ kind: "merge", other, message: `Merge "${other}" into "${currentBranch}"?` }),
      },
      {
        id: "branch.rebase",
        label: currentBranch ? `Rebase "${currentBranch}" onto "${other}"` : `Rebase current onto "${other}"`,
        enabled: !busy && !isCurrent && !!streamId && !!currentBranch,
        run: () => setConfirming({ kind: "rebase", other, message: `Rebase "${currentBranch}" onto "${other}"? Its commits are rewritten.` }),
      },
      {
        id: "branch.rename",
        label: "Rename…",
        enabled: !busy && isLocal,
        run: () => setRenaming({ from: b.name, value: b.name }),
      },
      {
        id: "branch.delete",
        label: "Delete",
        enabled: !busy && isLocal && !isCurrent,
        run: () => setConfirming({ kind: "delete", branch: b.name, force: false, message: `Delete branch "${b.name}"?` }),
      },
    ];
  }

  async function pickBranch(branch: BranchRef) {
    const done = await act(`Switch to ${branch.name}`, async () => {
      await onPick(pickedBranch(branch));
      return true;
    });
    if (done) setOpen(false);
  }

  async function pickTag(tag: string) {
    const done = await act(`Check out ${tag}`, async () => {
      await onPick({ kind: "tag", name: tag });
      return true;
    });
    if (done) setOpen(false);
  }

  function pickRecent(name: string) {
    const branch = grouped?.local.find((b) => b.name === name);
    if (branch) void pickBranch(branch);
  }

  function groupHeader(key: SectionKey, label: string, count: number) {
    const shown = isOpen(key);
    return (
      <button
        type="button"
        data-testid={`branch-section-${key}`}
        aria-expanded={shown}
        onClick={() => setOpenSection((open) => (open === key ? null : key))}
        style={groupHeaderStyle}
        disabled={!!q}
      >
        <span style={{ display: "inline-flex", color: "var(--muted)" }}><DisclosureGlyph open={shown} /></span>
        <span style={{ flex: 1, textAlign: "left", fontWeight: 600 }}>{label}</span>
        <span style={{ color: "var(--muted)", fontSize: "var(--text-xs)" }}>{count}</span>
      </button>
    );
  }


  return (
    <span style={{ position: "relative", display: "inline-block" }}>
      <button
        ref={btnRef}
        type="button"
        onClick={() => void toggle()}
        disabled={disabled}
        title={title}
        style={{
          ...chipStyle,
          ...(buttonStyle ?? {}),
          cursor: disabled ? "default" : "pointer",
          opacity: disabled ? 0.6 : 1,
          background: open ? "var(--bg)" : (buttonStyle?.background ?? "transparent"),
        }}
      >
        {label}
      </button>
      {open ? (
        <div ref={popRef} style={{ ...popoverStyle, ...popoverCoords }}>
          <div style={popoverHeaderStyle}>
            <input
              ref={inputRef}
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              placeholder="Search branches, tags…"
              style={inputStyle}
            />
          </div>
          {confirming ? (
            <div
              style={{
                display: "flex",
                alignItems: "center",
                gap: 8,
                padding: "8px 10px",
                borderBottom: "1px solid var(--border)",
                background: "var(--bg-2)",
                fontSize: "var(--text-xs)",
              }}
            >
              <span style={{ flex: 1, color: "var(--fg)" }}>{confirming.message}</span>
              <InlineConfirm
                triggerLabel={confirmLabel(confirming)}
                confirmLabel={confirmLabel(confirming)}
                onConfirm={() => runConfirmed(confirming)}
              />
              <button
                type="button"
                onClick={() => setConfirming(null)}
                style={dialogButtonStyle}
              >
                Dismiss
              </button>
            </div>
          ) : null}
          <div style={listStyle}>
            {loading ? (
              <div style={emptyStyle}>Loading…</div>
            ) : !grouped ? (
              <div style={emptyStyle}>No data</div>
            ) : (
              <>
                {filtered.recent.length > 0 ? (
                  <div>
                    {groupHeader("recent", "Recent", filtered.recent.length)}
                    {isOpen("recent") ? filtered.recent.map((name) => {
                      const branch = grouped?.local.find((b) => b.name === name);
                      return (
                        <BranchRow
                          key={`recent:${name}`}
                          testId={`branch-row-local-${name}`}
                          onPick={() => branch ? void pickBranch(branch) : pickRecent(name)}
                          menuItems={menuOf(branch)}
                          clickOpensMenu={!!branch && mode === "manage" && elsewhere(branch, streamId)}
                          disabled={busy}
                          current={name === currentBranch}
                          icon="⟲"
                          name={name}
                          branch={branch}
                          streamId={streamId}
                        />
                      );
                    }) : null}
                  </div>
                ) : null}

                {filtered.local.length > 0 ? (
                  <div>
                    {groupHeader("local", "Local", filtered.local.length)}
                    {isOpen("local") ? filtered.local.map((b) => (
                      <BranchRow
                        key={b.ref}
                        testId={`branch-row-local-${b.name}`}
                        onPick={() => void pickBranch(b)}
                        menuItems={menuOf(b)}
                        clickOpensMenu={mode === "manage" && elsewhere(b, streamId)}
                        disabled={busy}
                        current={b.name === currentBranch}
                        icon="⎇"
                        name={b.name}
                        branch={b}
                        streamId={streamId}
                      />
                    )) : null}
                  </div>
                ) : null}

                {filtered.remotes.length > 0 ? (
                  <div>
                    {groupHeader("remote", "Remote", filtered.remotes.reduce((n, g) => n + g.branches.length, 0))}
                    {isOpen("remote") ? filtered.remotes.map((g) => (
                      <RemoteGroup
                        key={g.remote}
                        remote={g.remote}
                        branches={g.branches}
                        busy={busy}
                        onPick={(b) => void pickBranch(b)}
                        menuOf={menuOf}
                        streamId={streamId}
                        // One remote needs no heading of its own.
                        flat={filtered.remotes.length === 1}
                        forceOpen={!!q}
                      />
                    )) : null}
                  </div>
                ) : null}

                {filtered.tags.length > 0 ? (
                  <div>
                    {groupHeader("tags", "Tags", filtered.tags.length)}
                    {isOpen("tags") ? filtered.tags.map((tag) => (
                      <BranchRow
                        key={`tag:${tag.name}`}
                        testId={`branch-row-tag-${tag.name}`}
                        onPick={() => void pickTag(tag.name)}
                        disabled={busy}
                        current={false}
                        icon="🏷"
                        name={tag.name}
                      />
                    )) : null}
                  </div>
                ) : null}

                {filtered.local.length === 0 && filtered.remotes.length === 0 && filtered.tags.length === 0 && filtered.recent.length === 0 ? (
                  <div style={emptyStyle}>No matches</div>
                ) : null}
              </>
            )}
          </div>
          {error ? <div style={errorStyle}>{error}</div> : failure ? <div style={errorStyle}><InlineError failure={failure} testId="branch-picker-error" /></div> : null}
        </div>
      ) : null}
      <Slideover
        open={!!renaming}
        onClose={() => setRenaming(null)}
        title={renaming ? `Rename branch "${renaming.from}"` : "Rename branch"}
        testId="branch-rename-slideover"
        footer={(
          <>
            <button type="button" onClick={() => setRenaming(null)} style={dialogButtonStyle}>Cancel</button>
            <button
              type="button"
              onClick={() => void handleRename()}
              style={dialogButtonStyle}
              disabled={busy || !renaming}
            >
              Rename
            </button>
          </>
        )}
      >
        {renaming ? (
          <form
            onSubmit={(e) => { e.preventDefault(); void handleRename(); }}
            style={{ display: "flex", flexDirection: "column", gap: 8 }}
          >
            <div style={{ fontSize: "var(--text-xs)", color: "var(--muted)" }}>New name</div>
            <input
              autoFocus
              value={renaming.value}
              onChange={(e) => setRenaming({ ...renaming, value: e.target.value })}
              style={inputStyle}
            />
          </form>
        ) : null}
      </Slideover>
    </span>
  );
}

function RemoteGroup({ remote, branches, busy, onPick, menuOf, streamId, flat, forceOpen }: {
  remote: string;
  branches: BranchRef[];
  busy: boolean;
  onPick(branch: BranchRef): void;
  menuOf(branch: BranchRef): (() => MenuItem[]) | undefined;
  streamId: string | null;
  flat: boolean;
  forceOpen: boolean;
}) {
  const [open, setOpen] = useState(false);
  const isOpen = flat || forceOpen || open;
  return (
    <div>
      {flat ? null : (
        <button type="button" onClick={() => setOpen((v) => !v)} style={{ ...groupHeaderStyle, paddingLeft: 18, fontWeight: "var(--weight-regular)" }}>
          <span style={{ display: "inline-flex", color: "var(--muted)" }}><DisclosureGlyph open={isOpen} /></span>
          <span style={{ flex: 1, textAlign: "left" }}>{remote}</span>
          <span style={{ color: "var(--muted)", fontSize: "var(--text-xs)" }}>{branches.length}</span>
        </button>
      )}
      {isOpen ? branches.map((b) => (
        <BranchRow
          key={b.ref}
          testId={`branch-row-remote-${remote}/${b.name}`}
          onPick={() => onPick(b)}
          menuItems={menuOf(b)}
          disabled={busy}
          current={false}
          icon="⎇"
          name={flat ? `${remote}/${b.name}` : b.name}
          branch={b}
          streamId={streamId}
          indent={flat ? 18 : 30}
        />
      )) : null}
    </div>
  );
}

/** Whether another stream has `branch` checked out: git keeps a branch in
 *  one working copy, so it can't be checked out here. */
function elsewhere(branch: BranchRef, streamId: string | null): boolean {
  return !!branch.streamId && branch.streamId !== streamId;
}

/** One branch (or tag): a click or Enter takes it (`onPick`); with
 *  `menuItems`, a right-click, a long press, Menu / Shift+F10 and the › at
 *  its end open its menu (the shared row menu, `useRowContextMenu`), and
 *  with `clickOpensMenu` a click does too. It says what is known of it: the
 *  current branch is marked, a branch another stream has names that
 *  stream, and a branch shows its upstream counts and its last commit's
 *  age. */
function BranchRow({ testId, onPick, menuItems, clickOpensMenu = false, disabled, current, icon, name, branch, streamId, indent = 18 }: {
  testId: string;
  onPick(): void;
  menuItems?: () => MenuItem[];
  clickOpensMenu?: boolean;
  disabled: boolean;
  current: boolean;
  icon: string;
  name: string;
  branch?: BranchRef;
  streamId?: string | null;
  indent?: number;
}) {
  const { menu, openAt, ...menuProps } = useRowContextMenu(menuItems ?? NO_MENU);
  const inStream = branch && elsewhere(branch, streamId ?? null) ? branch.streamTitle ?? branch.streamId : null;
  const counts = [branch?.ahead ? `↑${branch.ahead}` : null, branch?.behind ? `↓${branch.behind}` : null].filter(Boolean).join(" ");
  const openBeside = (el: HTMLElement) => {
    const r = el.getBoundingClientRect();
    openAt({ x: r.right, y: r.top });
  };
  return (
    <div
      role="button"
      tabIndex={disabled ? -1 : 0}
      data-testid={testId}
      aria-current={current ? "true" : undefined}
      aria-disabled={disabled || undefined}
      title={branch?.committedAt ? `Last commit ${formatRelative(branch.committedAt)}` : undefined}
      {...(menuItems ? menuProps : {})}
      onClick={(e) => {
        if (disabled) return;
        if (clickOpensMenu && menuItems) openAt({ x: e.clientX, y: e.clientY });
        else onPick();
      }}
      onKeyDown={(e) => {
        // A key on the row's › is that button's.
        if (disabled || e.target !== e.currentTarget) return;
        if (e.key === "Enter") {
          if (clickOpensMenu && menuItems) openBeside(e.currentTarget);
          else onPick();
        } else if (menuItems) menuProps.onKeyDown(e);
      }}
      style={{
        ...itemStyle,
        paddingLeft: indent,
        fontWeight: current ? 600 : 400,
        background: current ? "var(--bg-2)" : "transparent",
        opacity: disabled ? 0.6 : 1,
      }}
    >
      <span style={{ width: 14, color: current ? "var(--accent)" : "var(--muted)", fontSize: "var(--text-xs)" }}>{current ? "✓" : icon}</span>
      <span style={{ flex: 1, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>{name}</span>
      {inStream ? <span style={metaStyle} title={`Checked out in stream ${inStream}`}>in {inStream}</span> : null}
      {counts ? <span style={metaStyle} title="Commits ahead of / behind its upstream">{counts}</span> : null}
      {branch?.committedAt ? <span style={metaStyle}>{formatRelative(branch.committedAt)}</span> : null}
      {menuItems ? (
        <button
          type="button"
          data-testid={`branch-row-menu-${name}`}
          aria-label={`Actions for ${name}`}
          disabled={disabled}
          onClick={(e) => { e.stopPropagation(); openBeside(e.currentTarget); }}
          style={menuButtonStyle}
        >
          ›
        </button>
      ) : null}
      {menu}
    </div>
  );
}

const NO_MENU = (): MenuItem[] => [];

type SectionKey = "recent" | "local" | "remote" | "tags";

const metaStyle: CSSProperties = {
  flexShrink: 0,
  fontSize: "var(--text-xs)",
  color: "var(--muted)",
  whiteSpace: "nowrap",
};

const menuButtonStyle: CSSProperties = {
  flexShrink: 0,
  minWidth: "var(--hit-min)",
  background: "transparent",
  border: "none",
  color: "var(--muted)",
  cursor: "pointer",
  fontFamily: "inherit",
  fontSize: "var(--text-sm)",
  padding: 0,
};

const chipStyle: CSSProperties = {
  display: "inline-flex",
  alignItems: "center",
  gap: 6,
  border: "1px solid transparent",
  borderRadius: 3,
  padding: "2px 8px",
  color: "var(--fg)",
  fontFamily: "inherit",
  fontSize: "var(--text-xs)",
  height: 20,
};

const popoverStyle: CSSProperties = {
  maxHeight: 420,
  background: "var(--bg)",
  border: "1px solid var(--border-strong)",
  borderRadius: 6,
  boxShadow: "var(--shadow-modal)",
  display: "flex",
  flexDirection: "column",
  zIndex: 1200,
};

const popoverHeaderStyle: CSSProperties = {
  padding: 6,
  borderBottom: "1px solid var(--border)",
};

const inputStyle: CSSProperties = {
  width: "100%",
  background: "var(--bg)",
  color: "var(--fg)",
  border: "1px solid var(--border)",
  padding: "4px 6px",
  borderRadius: 3,
  fontFamily: "inherit",
  fontSize: "var(--text-xs)",
  boxSizing: "border-box",
};

const listStyle: CSSProperties = {
  flex: 1,
  overflowY: "auto",
  padding: 4,
  display: "flex",
  flexDirection: "column",
  gap: 1,
};

const groupHeaderStyle: CSSProperties = {
  display: "flex",
  alignItems: "center",
  gap: 6,
  background: "transparent",
  border: "none",
  padding: "4px 8px",
  cursor: "pointer",
  fontFamily: "inherit",
  fontSize: "var(--text-xs)",
  color: "var(--muted)",
  width: "100%",
  textAlign: "left",
};

const itemStyle: CSSProperties = {
  display: "flex",
  alignItems: "center",
  gap: 6,
  background: "transparent",
  border: "none",
  padding: "3px 8px",
  borderRadius: 3,
  cursor: "pointer",
  fontFamily: "inherit",
  fontSize: "var(--text-xs)",
  textAlign: "left",
  color: "var(--fg)",
  width: "100%",
};

const emptyStyle: CSSProperties = {
  padding: "8px 10px",
  color: "var(--muted)",
  fontSize: "var(--text-xs)",
};

const dialogButtonStyle: CSSProperties = {
  background: "var(--bg-2)",
  color: "var(--fg)",
  border: "1px solid var(--border)",
  padding: "4px 10px",
  borderRadius: 4,
  cursor: "pointer",
  fontFamily: "inherit",
  fontSize: "var(--text-xs)",
};

/** The key the picker's failed commands show by. */
const BRANCH_PICKER = "branch-picker";

const errorStyle: CSSProperties = {
  padding: "6px 10px",
  color: "#ff6b6b",
  fontSize: "var(--text-xs)",
  borderTop: "1px solid var(--border)",
  whiteSpace: "pre-wrap",
};
