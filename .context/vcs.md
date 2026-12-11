# VCS capability

How core reads and changes version control without knowing it's git
(P5). Git watching, the commit indexer
and the git-native extras live in [git-integration.md](./git-integration.md).

## The trait

`oxplow_domain::vcs::Vcs` is async and takes a **workspace root** on
every call, never a stream. A provider manages directories; routing a
stream to its directory is core's job (`WorktreeRouter`, below), so a
provider stays testable against a tempdir.

- **Revisions:** `head`, `resolve` (a branch, a short id, `HEAD` → the
  full id), `log`, `revision` (message and changed files),
  `revisions_between`, `file_history`.
- **Trees:** `files_at(rev)` (path → `ObjectId`), `object_at(rev,
  path)` (one path lookup — git's `tree.get_path` — what `Trees::read_at`
  uses, so reading one file at a revision never walks the whole tree),
  neither with a link: it is no file, as in a walk of the files on disk;
  `object_store(ws)` — a synchronous `ObjectStore` (`read(id)`,
  `id_of(bytes)`: the id without writing it) — and
  `clean_baseline(ws)`, a synchronous `CleanBaseline` that vouches, by
  file stat, for files still byte-for-byte their head object (git: the
  index's cached stat), and says whether a file is stored there as it is
  on disk (`stores_as_head`: one that git converts, line ends or LFS, is
  captured by its bytes on disk). Both are sync because snapshot capture and
  content hashing use them from blocking threads.
- **Status, branches, blame:** `status` (sorted entries plus the
  in-progress op; conflicted paths show as `Conflicted`), `branches`,
  `divergence(base, head)`, `merge_base(a, b)`, `blame(path, rev?)` —
  `None` blames the working file, where an uncommitted line's
  `BlameLine.revision` is `None`.
- **Mutations:** `commit`, `stage`, `discard`, `fetch`, `pull`, `push`,
  `merge`, `checkout_branch`, `rename_branch`, `delete_branch`,
  `resolve_conflict(path, Ours | Theirs | Auto)`. They run only through
  the `vcs.*` bus commands (below), which announce the change: a
  provider emits nothing.
- **Working copies:** `detect(root)` (`Primary`, `Secondary` — another
  checkout of a repository whose primary lives elsewhere — or `None`),
  and, feature `isolated_workspaces`, `create_workspace`,
  `list_workspaces` and `remove_workspace` — what backs streams
  (`StreamService` in `oxplow-session` takes the `Vcs`).
- **Watching and the graph:** `watch_refs(ws, on_change)` calls back
  when refs move until the returned guard drops (the workspace watch
  registry turns it into a **ref move**: `RefMoves::moved(stream)`,
  `ref_moves.rs` — the backend's listeners hear it on that channel, the
  renderer as `VcsRefsChanged`, P7.B6). The channel is bounded (256): a
  listener that falls behind hears `Moved::Missed` — any stream may have
  moved — and does its idempotent work as if its stream(s) did (the
  git-refs take takes, the reconciler reconciles every stream, the commit
  indexer refreshes). `revision_graph(ws)` is a
  synchronous `RevisionGraph` (ancestry, a revision's time, whether a file
  is at a revision — the link check's `has_file`) that metric
  visibility caches over. Ancestry is asked in bulk — `ancestry(revisions)`
  returns an `Ancestry` (each known revision indexed, with a bitset of its
  ancestors-or-self among them) from one parents-first walk — never per
  pair, and never as a map of pairs.

`rev_kind()` names the provider's revisions in a ref's `@<kind>:<rev>`
slot (`git`); `features()` says what it supports beyond the floor. The
types are neutral (`RevisionInfo`, `FileStatus`, `Branch`, `OpOutcome`,
…). The only git types that cross IPC are the git provider's own, behind
the `git_*` RPCs (`ChangeScopes`, `CommitRefLabel`, `RemoteBranchEntry`,
re-exported from `oxplow_app::vcs`).

## The git provider

`oxplow_app::vcs::GitProvider`, a stateless unit struct over `oxplow_git`
that runs each call under `spawn_blocking`. `Services.vcs` holds it as
`Arc<dyn Vcs>`. Notes:

- There is no provider diff: `Trees::diff` compares `files_at` trees
  (`oxplow_domain::diff_trees`), one mechanism for every pair, so
  `rename_detection` is `false`: a rename is a delete plus an add.
- `merge` and `pull` run oxplow's smart merge over what they left
  conflicted (see [smart-merge.md](./smart-merge.md)); `OpOutcome`
  reports how many it auto-resolved and which paths remain.
- `resolve_conflict(Auto)` is that same pass, refused for a path whose
  edits overlap.
- `blame` takes a revision (`git blame --porcelain <rev>`), so history
  views blame the version they show.

## Around the provider

- **`WorktreeRouter`** (`Services.worktrees`): stream → directory. The
  stream store is the truth (`stream.worktree_path` never changes); the
  router memoizes lookups and `forget`s a deleted stream. `resolve`
  falls back to the primary checkout for no stream or an unknown one.
  `resolve_strict` refuses instead, and any stream-scoped write uses it
  (see git-integration.md "Stream-scoped destructive ops"). What it
  answers is a **`WorktreeRoot`** (`resolve`, `resolve_strict`, `all`):
  the worktree's host (`HostId`, `oxplow_domain::stream`) and its path
  there, with no `Deref` to a path. The only way to one is
  `local_path()` / `into_local_path()`, which says the caller reads this
  machine's filesystem. The host is the stream's `streams.host` (V35;
  every stream so far is `HostId::LOCAL`), and the primary checkout is
  local.
  `source_guards::only_workspace_providers_take_a_local_path` pins who
  does: the providers proper (workspace files, VCS reads and commands, the
  branch reconciler and commit indexer, language servers, collectors,
  collection) and, as a ratchet, the callers that still reach the
  filesystem themselves (`WORKTREE_PATH_USERS`, each with its reason). A
  new caller goes through a provider; the list only shrinks.
- **`WorkspaceFiles`** (`Services.workspace_files`): list, read, write,
  create, rename and delete under a stream's workspace, with
  path-traversal protection (a path with a `..` component is refused even
  when it stays inside the root, since a symlink before it need not, and a
  path whose first component is `.git` — the repository's hooks and config —
  is refused; a nested `.git` is only a name). Where a symlink leads is
  **not** checked, on purpose: people link what they want the project to work
  with, also from outside it. These checks catch slips, not attacks (an agent
  has a shell). A link to a folder lists as a folder and opens as one; a walk
  of the whole tree doesn't enter it, as snapshots don't: the tree names it,
  and quick open, the text search and the file index, which list files, have
  neither it nor what is in it. Listings are annotated with `vcs.status`. Writes
  announce `WorkspaceChanged`. Every change (write, create, rename,
  delete) resolves its stream with `resolve_strict` — no stream, a bad
  id or an unknown stream is refused (`NoStream`, IPC `INVALID`), never
  sent to the primary — and a path naming the workspace itself (`""`,
  `.`, `/`) is refused (`WholeWorkspace`), so an empty path can't delete
  the worktree. Reads still default to the primary. The desktop reads a
  worktree's files from the live dataset `v_file` (the local filesystem when
  no `filesystem` is named; one folder:
  `WHERE parent = ?`; the whole tree for Quick Open, the link index and the
  Project panel's search), through `workspaceFiles.ts`; the
  `list_workspace_entries` / `list_workspace_files` IPCs are gone. A
  folder's change marker is derived from the files that have a status.
- **`BranchReconciler`** (`Services.branch_reconciler`, spawned at
  boot): keeps `stream.branch` equal to the checked-out branch (from
  `vcs.head`), once per stream at boot and on each ref move (`RefMoves`). A
  detached head leaves the row alone.

## Revisions and `Trees`

**`Revision`** (`oxplow_domain::vcs`) is the one "which version" type:
`working`, `snap:<id>` or `<rev_kind>:<rev>` (`git:HEAD`). On the wire,
in tab ids and in `v_change.base_revision` / `head_revision` and
`v_code_quality_scan.revision` it is that string; in a URI it
is the `rev` param, where the working tree is the omitted param
(`rev_slot` / `from_rev_slot`). The desktop mirror is
`apps/desktop/src/revision.ts`. It replaced `TreeVersion` (and the
`oxplow-tree-source` crate), `DiffEndpoint` and the desktop's
`FileVersion`. A revision of another VCS than the workspace's is
refused, naming the workspace's.

**`Trees`** (`crates/oxplow-app/src/trees.rs`, `Services.trees`) is the
engine behind the `oxplow:local` filesystem ([filesystems.md](./filesystems.md)):
`LocalFs` delegates its reads and its past-revision listings to it, and
`Revision` is that filesystem's private word for `rev`. A file's content is
read through the `FileSystem` registry (`Services.filesystems`); `Trees`
itself stays the engine for diffs, the code-quality corpus and change
analysis, which name a root and a `Revision` directly. It reads
any revision of a workspace: `files_at`, `read_at`, `corpus` (text files,
for the code-quality scans), `changes(from?, to)` (paths and statuses
only: ids compared, no changed file read) and `diff(from?, to)` (the same
with line counts). `diff` reads and counts every changed file in one
`spawn_blocking` task: that work is CPU-bound, and on the async workers
a branch-sized diff (thousands of files) starved the daemon's whole
runtime, so terminal input and thread switches stalled.
Snapshots read their blobs from the blob store and VCS-backed rows
through the object store; the working tree reuses the head's object id
for a file `status` calls clean and hashes the rest (`ObjectStore::id_of`). Every side honours the workspace filter
(the one tracking rule: `.gitignore` does not count, `build-output` kinds are out) — the working-tree corpus has
no skip list of its own. Only `Trees::diff_from_status` is git's view: an added file git ignores is left out there. Two VCS revisions diff like any other pair — their
filtered `files_at` trees through `diff_trees` (a provider-side diff
used to skip the filter); two snapshots settle un-hashed rows
first (`resolve_for_compare`); a mixed pair normalizes the snapshot side
into VCS ids.

The neutral RPCs are `read_at { streamId, path, filesystem?, rev? }` and
`stat_file` (the filesystem registry's `read` and `stat`; `rev` is the
filesystem's own word, absent the working tree), `files_at`,
`diff { streamId, from, to }` (UI only), and, for an agent, MCP `read` of `oxplow:oxplow/file?path=<path>&rev=<revision>` (add `filesystem=<id>` for a filesystem other than the local one). The daemon finishes every request it gets (dropping a
result in the UI doesn't cancel the work), so a view that refreshes on
workspace events should not start a diff per event (a page re-runs once per
change). The MCP VCS
reads (`oxplow_diff`, `oxplow_vcs_blame` and `oxplow_read` of a file at a revision) default
a missing `stream_id` to the caller's own stream — its header, else its
thread's — and to the primary only for an anonymous caller (the
extension, page and change tools do the same); they replaced
`read_file`, `read_file_at_ref` and `diff_endpoints`. Change analysis
and the duplicate scan read through `Trees`, so a finished turn's
end snapshot is scanned too. (The wiki's old `@<rev>` link syntax went
in P5.C3: a link names a file; its version is the edge's pin —
[knowledge.md](./knowledge.md).)

## The agent's VCS reads

An agent reads the repository through the provider, as `vcs.read`
operations declared as commands (`oxplow.vcs.*`, run with `run_command`):
`log` (history from `from` — a branch, tag or id, the head by default —
optionally narrowed to a `path`, newest first, paged: `limit` 50 and at
most 500, `cursor` the previous page's `next_cursor`; the walk starts at
the revision and skips through the cursor, so there is no horizon and any
branch works), `status` (the changed files against the head, plus the
operation in progress), `branches`, `diff` and `blame`. `LogQuery` carries
`from`, `path` and `after` for it, so any provider answers the same
query (`vcs_conformance` "Log queries"). The stream is the caller's own
unless the call names one; a named stream that doesn't exist is refused
(`resolve_strict`), never read from the primary. The datasets keep the
indexed history (`v_commit`) for joins.

## The stream's reads (P5.B4)

`oxplow_app::vcs::reads` is what the UI and agent tools call:
`status` (agents only: `oxplow_vcs_status`), `blame(path, revision)`,
`revision(revision)` (a commit's message and files) and
`merge_base(a, b)` — each routed by stream and naming versions as
`Revision`s (a snapshot answers with the revision its tree equals). RPCs
`vcs_blame`, `vcs_revision`, `vcs_merge_base`
(and the head and status reads, now `v_stream.head_sha` and the working change's `v_change_file`)
replaced `get_repo_conflict_state`,
`get_workspace_status_summary`, `git_blame`, `local_blame`,
`get_commit_detail` and `get_branch_changes`; MCP `git_diff` became
`diff { from?, to, since_fork }`. On the desktop: the changed-files lists
diff `head → working` (`streamHead` + `diffRevisions`), the Directory page's branch and unpushed scopes read the `v_change` of kind range
from the merge base (`v_branch_divergence.merge_base`) to the working tree, the rail's counts and conflicts come from
`vcsStatus` (`countStatus`), the commit page and dashboard stats from
`vcsRevision`, and the blame overlay from `vcsBlame(…, WORKING)`.
The page smoke tests render the commit page
over a command Proxy that records any git-shaped call.

## History and branches on the datasets (P5.B5)

The commit indexer walks every stream's head (`Vcs::log`, `revision`)
into `v_commit` (with `parents`, v2) and `v_commit_file`, and restates
`v_branch` (`is_default`, v2; `upstream` / `ahead` / `behind`, v2 of the
dataset — a local branch's tracked branch and how far they have parted,
from `Vcs::branches`) and `v_tag` from `Vcs::branches` / `tags`, and
`v_stream.head_sha` (v4: each stream's workspace HEAD, detached or not,
from the same scan, `commit_indexer::refresh_refs`).
The desktop reads history from the datasets (`apps/desktop/src/vcsHistory.ts`):
a stream's history is a recursive CTE over `json_each(parents)` from its
head (`streamHead`: `v_stream.head_sha`), re-run on `datasetsChanged` (`useRerunOnChange`), and
put in `topoOrder` — every child before its parents, else newest first:
commit times are whole seconds and clocks skew, so a time order can list
a rebase's parent before its child and break the graph's lanes (
the dashboard finds the head commit by sha, not as the first row). Git
History's own view is foundation's `git-history` page: the lane graph
(a table with a `lanes` column while no filter is set, its loader reading
down to the revealed commit; the table draws each child before its
parents, `childrenFirst`), a table of the matches while one is. A file's
or folder's history is the same page with `path` in its URI's `?` (a
resource param, so it opens a tab of its own named "<file> history"; every
link to a file's history opens it), each match with the path's lines added and
removed (the whole commit's with no path); it draws no lanes, because a
file's commits aren't a connected graph without `git log`'s parent
rewriting. The
branch picker, compare list and new-stream form read `v_branch` /
`v_tag`. `v_branch.stream_id` is the stream whose workspace has the
branch checked out, read from that workspace's head at each refresh —
not the stream row, which the branch reconciler updates after (it
writes only `branch`/`branch_ref`, `StreamStore::set_branch`, so a
rename in between stays). A `v_branch.name` is the branch's local name for both kinds
(a remote-tracking branch's remote is its own column), so the picker
checks out and shows `name` as is (`pickedBranch`). What is computed stays live, as live datasets (`.context/semantic-layer.md` "Live datasets"): `v_branch_divergence` (any pair of revisions — `ahead`, `behind`, `merge_base`, `overlapping_files`, `readiness` from `Vcs::divergence`: a stream against the default branch, a remote branch against HEAD; a branch against its own upstream is `v_branch.ahead` / `behind`) and `v_commit_between` (`Vcs::revisions_between`, 100 per pair), both narrowed to the pair the query pins (`base`, `head`; one side pinned, the other ranges over `Vcs::branches`; neither, each local branch against the default) and announced on `VcsRefsChanged` and with `v_branch`. The Git Dashboard's `streams`, `readiness` and `between` pages read them. `vcs_file_history` (the index keeps 500
commits per head; a file's full history can be older) stays an IPC, and agents read `v_commit`,
`v_commit_file`, `v_branch` and the two live datasets through `oxplow_query_sql`. Git-native reads keep `git_` names:
`git_resolve_commit_ref_labels`,
`git_list_recent_remote_branches`. Deleted: `get_git_log`,
`get_commits_ahead_of`, `list_file_commits`, `list_branches`,
`list_local_branches`, `get_default_branch`, `get_ahead_behind`,
`list_stream_divergences`, `list_adoptable_worktrees`, `list_all_refs`
(the "Compare with…" list it fed had been casting a grouped object to a
flat list; it now reads `readRefOptions`).

## Mutations are commands (P5.B6)

Every change to a repository is a bus command (`commands/vcs.rs`,
table in [commands.md](./commands.md)): `oxplow.vcs.commit`, `oxplow.vcs.stage`,
`oxplow.vcs.discard`, `oxplow.vcs.fetch`, `oxplow.vcs.pull`, `oxplow.vcs.push`, `oxplow.vcs.merge`,
`oxplow.vcs.checkout_branch`, `oxplow.vcs.rename_branch`, `oxplow.vcs.delete_branch`,
`oxplow.vcs.resolve_conflict`, `oxplow.vcs.uncommit`, and git's own `oxplow.git.publish`, `oxplow.git.rebase`, `oxplow.git.cherry_pick`,
`oxplow.git.revert`, `oxplow.git.ignore` (inherent methods on `GitProvider`). They are
`External` (the VCS isn't the bus's to roll back), a person's or an
agent's — an agent's on its own stream only, as its terminal's `git`
reaches only its own worktree (a destructive one becomes a proposal a
person decides). `commit` is refused while a path is still conflicted (staging it would mark it resolved, markers and all). `checkout_branch` runs `git switch`, never `checkout` (which restores a path named like a branch over its edits, and detaches HEAD on a tag or commit). `discard` takes each path back to HEAD, index included (`restore --source=HEAD --staged --worktree --`), and deletes one HEAD and the index don't have: only the files `ls-files --others --exclude-standard` lists, so an ignored file, git's own folder and anything past a symlink stay (a folder they empty goes too); a folder holding another repository is refused whole, nothing in it deleted. What stands where HEAD has something else (a folder in a deleted file's place, a file in a deleted folder's) is never deleted to make room: the whole discard is refused, naming it, unless it is one of the paths too (`restore_paths`). The path is a name, never a pattern (`--literal-pathspecs`); an empty path, one outside the repository or one under `.git` is refused. Every git subprocess goes through `oxplow_git::cli` (`git()`, `bounded_output`): stdin closed, `GIT_TERMINAL_PROMPT=0`, and killed after 15 minutes, so a hung remote, a credential prompt or a hook that reads stdin can't hold a command run for ever. They are not undoable except `commit` (its inverse is `uncommit { stream, rev, parent }`, a soft reset: `Vcs::uncommit`, `oxplow_git::uncommit`; refused, nothing changed, when the head is no longer `rev`, any remote-tracking ref contains it, the working tree has changes (they would be staged with the commit's), or a merge/rebase/cherry-pick/revert is in progress, or the commit is a merge (the reset would keep only its first parent and lose the merge); a first commit has no parent, so no inverse; `Confirm::Never`, as Undo is the person acting and a soft reset loses nothing), and name their `stream` (`WorktreeRouter::resolve_strict`).
Discard, merge, branch delete, rebase and revert are `Destructive`. The
command run record keeps the returned `OpOutcome`, so a merge's conflicts are on
record. The desktop runs them with `runCommand` through `api.ts`
wrappers (`vcsMerge`, `vcsPush`, `gitRebase`, …); a destructive one
passes `confirmed` only from behind the person's own confirmation
(the branch picker's and commit page's inline confirms, the Files
panel's rollback confirm, the dashboard's), and an unconfirmed call is
refused `NEEDS_CONFIRMATION`. Long ones still run inside a background
task row (`GitOpKickoff`), whose result is the `OpOutcome`;
`apps/desktop/src/git-op.ts` normalizes it. `OpOutcome` is exported to
the bindings by `specta_builder().typ`, since no RPC returns it.

Deleted with them: the `git_*` mutation RPCs (`git_commit_all`,
`git_add_path`, `restore_path`, `append_to_gitignore`, `git_fetch`,
`git_pull`, `git_pull_remote_into_current`, `git_push`,
`git_push_current_to`, `git_merge_into`, `git_rebase_onto`,
`git_cherry_pick`, `git_revert`), `rename_branch`, `delete_branch`,
`checkout_stream_branch` (which shelled `git checkout` itself; the
branch reconciler now records a checkout, so
`StreamService::record_branch_checkout` went too), `GitService`'s
mutations, and the Push/Pull dialog's force, set-upstream and rebase
checkboxes, which the old RPCs had never passed on.

## Snapshots and revisions

A snapshot taken on a clean workspace *is* its head revision:
`snapshot.revision` (V112, was `git_commit`) holds it as a `Revision`
string (`git:<sha>`), and `snapshot.branch` (was `git_branch`) the
branch. `SnapshotCaptureService::clean_head` reads `Vcs::head`,
`Vcs::status`, then `Vcs::head` again, and stamps only when the tree is
clean and both head reads agree (`clean_revision`) — a commit
in between leaves the snapshot unstamped rather than paired with the
wrong head. The git-refs listener re-stamps the latest snapshot's
revision when the head moves onto an unchanged tree (`vcs.head.moved`).
`Trees::revision_of(snapshot)` maps a snapshot to its revision (the
reverse lookup, `snapshots_at`, had no caller and went).

Capture reads git only through the capability: the sweep's clean files
come from `Vcs::clean_baseline` and are stored by object id (storage
class `git`, the VCS object store); `same_content` compares an un-hashed
VCS row by `ObjectStore::id_of`. Reading a captured file's bytes is
`SnapshotContent` (`Services.snapshot_content`: the blob store plus the
VCS object store — every workspace shares one), which also hashes VCS
objects into the content-identity space for `resolve_for_compare`.
`file_ref_version::resolve` reads the head through `Vcs::head`.

## Conformance

The VCS pages also render complete with every enhancement off: with only
oxplow-foundation on, Git History, the commit page and Uncommitted changes
show their own content and nothing another extension adds
(`tests-e2e/specs/pages/plain.spec.ts`; the page-run half is every
foundation fixture's, which runs with only foundation on —
[tasks.md](./tasks.md), "Conformance"). The commit and
Uncommitted pages are foundation documents (their mounts are
`oxplow/commit.sections` and
`oxplow/uncommitted-changes.sections`; Git Status embeds the
Uncommitted page); Git History is a
declared page with a replaceable part.

`oxplow_app::vcs_conformance` (test-only) holds the contract as
`async fn(&dyn Vcs, &Path)` checks over a fresh workspace, so a second
provider runs the same list:

1. a commit reads back what it captured, whatever the working tree
   holds now, through the object store; the clean baseline vouches for
   an untouched committed file by its stat and never for an edited one;
2. two revisions diff to what changed, deletions included;
3. status reports added/modified/deleted/untracked — a file in a new
   folder by its own path, never the folder — and is clean after a
   commit;
4. two lines of history meet at their merge base (checkout creates and
   switches branches);
5. the head resolves (a short id too; an unknown rev errors) and the
   log walks newest first;
6. blame attributes each line to its revision, at any revision, and in
   the working tree leaves uncommitted lines unattributed;
8. a merged branch deletes; an unmerged one (its head reachable from
   neither HEAD nor its upstream) is refused as "not fully merged"
   unless forced — libgit2 never refuses, so `oxplow_git::delete_branch`
   checks, and the branch picker's second confirmation is that refusal.

7 (a snapshot taken on a clean workspace maps to its head revision
and back, and diffs empty against it) needs the snapshot store, so it
runs in `trees.rs`. Still to come: branch listing and divergence, and
isolated workspaces sharing history.

**Names never become options**: `Revision::from_str` refuses
a revision starting with `-`, and the git provider refuses any rev,
branch or remote name starting with `-` (`not_an_option`) before it
reaches git's command line — `oxplow_vcs_blame { rev: "git:--contents=…" }`
or a remote `--upload-pack=…` are errors, not flags.

**`only_the_git_provider_touches_git`** (`vcs/mod.rs`) scans the
crates' production code: `oxplow_git::` and `git2::` appear only in
`vcs/git.rs`. Test code — after `#[cfg(test)]`, a `#![cfg(test)]`
module, `tests/` and `benches/` — is exempt; it builds real repositories
as fixtures. (Through B3–B6 a `NOT_YET_ON_VCS` list held the files still
to move; it emptied in B7.) Since the provider is its only caller,
`oxplow-git` keeps only what `vcs/git.rs` (or the crate itself) uses:
what the moved callers left behind — `get_ahead_behind`, `list_all_refs`
and its ref-option shapes, `clean_head_blob_oids`, `status_for_path` —
was deleted with its tests.

**Watching, end to end** is one Rust test, `real_watch_tests.rs` in
`oxplow-app`: services booted as the daemon boots them over a real temp git
project and its real watcher. A file edit, a folder made after the watch
started, a 3,000-file burst, a `generated` rule
in `oxplow.files.kinds` (an edit of `project.yaml`), and a stream made later (its own filter, its
commits) each reach `v_change_file`, `v_snapshot_file`,
`v_file` or `v_commit`. No browser is involved, so it is not an e2e spec.

## The last callers (P5.B7)

- **Streams**: `StreamService` validates the project with `detect` (not
  under version control → `NotARepo`, a secondary checkout →
  `InWorktree`), reads a branch with `head`, and creates and removes
  worktrees with `create_workspace` / `remove_workspace` — the raw `git
  worktree remove/prune` shell-outs went. Its tests need a real
  provider, so they live in `oxplow-app` (`stream_service_tests.rs`).
- **Branch stamps** on facts and captures (collection, metrics) read `Vcs::head`.
- **Workspace context** asks `detect` and the default branch from
  `branches()`.
- **Text search** is `WorkspaceFiles::search_text`, no longer `git grep`.
  It and `list_files` build
  the filter from the stream's own workspace (`filter_for`), so a
  worktree stream judges by its own `.oxplow/.gitignore`.
- **Co-change** reads the commit index (`crate::co_change`,
  [git-integration.md](./git-integration.md) "Commit indexer").
- **Metric visibility** asks `revision_graph` (it had opened libgit2
  itself).
- `GitService` is gone: its git-native reads are `GitProvider` methods,
  and `Services.git` is the provider.

The last git-named surfaces went in their own change: the
version columns on `metric_capture` and `page_ref` are
`closest_vcs_rev` / `vcs_rev_exact` (V119 — the VCS's own revision id,
`Revision::vcs_rev`; pinned dashboard tiles rewritten; `v_capture`,
`v_test_run` at v2), the metric dimension is
`oxplow.vcs_rev`, the event is `VcsRefsChanged`, the workspace context
says `vcs_enabled` (the desktop's `vcsEnabled`), the background task
kind is `vcs`, and the project-root watcher asks `Vcs::detect` instead
of looking for `.git`.
