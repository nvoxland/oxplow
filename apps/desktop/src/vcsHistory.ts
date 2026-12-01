/**
 * History, branches and tags read through the datasets (P5.B5,
 * `.context/vcs.md`): `v_commit`, `v_branch`, `v_tag`. The commit indexer
 * keeps them from every stream's head, so a stream's history is a
 * recursive walk over `parents` from its head — no VCS call. Each read
 * returns what it read (`reads`) so a caller re-runs with
 * `useRerunOnChange` when a dataset changes.
 */
import { querySql } from "./api.js";
import { keyOf } from "./uri/uri.js";
import type { Reads } from "./tauri-bridge/generated/bindings.js";

/** A branch as the pickers show it: a git ref name (`refs/heads/main`,
 *  `refs/remotes/origin/main`) and, for a remote one, its remote. */
export interface BranchRef {
  kind: "local" | "remote";
  name: string;
  ref: string;
  remote?: string;
  /** The stream whose worktree has it checked out (`str3`), and its title. */
  streamId?: string | null;
  streamTitle?: string | null;
  /** Commits it has that its upstream lacks, and the other way. */
  ahead?: number;
  behind?: number;
  /** When its head commit was made (RFC 3339). */
  committedAt?: string | null;
}

/** The refs grouped as the branch picker shows them ([`readRefGroups`]). */
export interface GroupedGitRefs {
  local: BranchRef[];
  remote: BranchRef[];
  /** Per remote, its branches. */
  remotes?: { remote: string; branches: BranchRef[] }[];
  tags: { name: string; ref: string }[];
  /** Names of the local branches with the newest commits, newest first. */
  recent?: string[];
}

/** A branch as `v_branch` holds it. */
export interface BranchRow {
  name: string;
  /** The remote it tracks a copy of; null for a local branch. */
  remote: string | null;
  /** The commit it points at. */
  head: string | null;
  isDefault: boolean;
  /** The stream whose worktree has it checked out (`str3`), if any, and its title. */
  streamId: string | null;
  streamTitle?: string | null;
  ahead?: number;
  behind?: number;
  committedAt?: string | null;
}

/** A tag as `v_tag` holds it. */
export interface TagRow {
  name: string;
  sha: string;
}

/** Every branch, local first then remote-tracking, each by name. */
export async function readBranches(): Promise<{ branches: BranchRow[]; reads: Reads }> {
  const res = await querySql(
    `SELECT b.name, b.remote, b.head_sha, b.is_default, s.uri, s.title, b.ahead, b.behind, b.committed_at
       FROM v_branch b LEFT JOIN v_stream s ON s.id = b.stream_id
      ORDER BY b.kind = 'remote', b.remote, b.name`,
  );
  const text = (v: unknown): string | null => (v === null || v === undefined ? null : String(v));
  return {
    branches: res.rows.map(([name, remote, head, isDefault, streamUri, streamTitle, ahead, behind, committedAt]) => ({
      name: String(name),
      remote: text(remote),
      head: text(head),
      isDefault: Number(isDefault) === 1,
      streamId: streamUri === null ? null : keyOf(String(streamUri)),
      streamTitle: text(streamTitle),
      ahead: Number(ahead ?? 0),
      behind: Number(behind ?? 0),
      committedAt: text(committedAt),
    })),
    reads: res.reads,
  };
}

/** Every tag, by name. */
export async function readTags(): Promise<{ tags: TagRow[]; reads: Reads }> {
  const res = await querySql("SELECT name, sha FROM v_tag ORDER BY name");
  return {
    tags: res.rows.map(([name, sha]) => ({ name: String(name), sha: String(sha) })),
    reads: res.reads,
  };
}

/** A branch row as the pickers' `BranchRef` (a git ref name: branch
 *  switching and stream creation still take git refs). */
export function branchRefOf(row: BranchRow): BranchRef {
  const facts = {
    streamId: row.streamId,
    streamTitle: row.streamTitle ?? null,
    ahead: row.ahead ?? 0,
    behind: row.behind ?? 0,
    committedAt: row.committedAt ?? null,
  };
  if (row.remote === null) {
    return { kind: "local", name: row.name, ref: `refs/heads/${row.name}`, ...facts };
  }
  return {
    kind: "remote",
    name: row.name,
    ref: `refs/remotes/${row.remote}/${row.name}`,
    remote: row.remote,
    ...facts,
  };
}

/** How many branches Recent lists. */
const RECENT_COUNT = 5;

/** Branches and tags grouped the way the branch picker shows them. */
export async function readRefGroups(): Promise<GroupedGitRefs> {
  const [{ branches }, { tags }] = await Promise.all([readBranches(), readTags()]);
  const local = branches.filter((b) => b.remote === null).map(branchRefOf);
  const remote = branches.filter((b) => b.remote !== null).map(branchRefOf);
  const byRemote = new Map<string, BranchRef[]>();
  for (const b of remote) byRemote.set(b.remote!, [...(byRemote.get(b.remote!) ?? []), b]);
  return {
    local,
    remote,
    remotes: [...byRemote.entries()].map(([name, list]) => ({ remote: name, branches: list })),
    tags: tags.map((t) => ({ name: t.name, ref: `refs/tags/${t.name}` })),
    // The local branches worked on last: by their head commit's date.
    recent: [...local]
      .filter((b) => b.committedAt)
      .sort((a, b) => (b.committedAt ?? "").localeCompare(a.committedAt ?? ""))
      .slice(0, RECENT_COUNT)
      .map((b) => b.name),
  };
}
