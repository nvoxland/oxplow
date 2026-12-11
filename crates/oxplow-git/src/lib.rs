//! Git integration for oxplow.
//!
//! Repo detection, branch listing, worktree management, and conflict
//! state. Uses `git2` for in-process ops where it's well-supported,
//! falling back to `Command::new("git")` for cases libgit2 doesn't
//! cover well (e.g. `git worktree add`).

pub mod ast_merge;
pub mod blame;
mod branch;
mod branch_changes;
mod branch_ops;
/// How git runs as a subprocess (bounded, no prompt): for any caller that
/// runs git itself.
pub mod cli;
mod conflict;
pub mod divergence;
pub mod log;
pub mod refs;
mod refs_watch;
mod remote;
mod repo;
pub mod smart_merge;
pub mod status;
pub mod sync;
pub mod tree;
mod worktree;

pub use ast_merge::{
    language_for_path as merge_language_for_path, merge_top_level, parse_top_level_items, AstMerge,
    BailReason, Item, Language as MergeLanguage,
};
pub use blame::{git_blame, parse_porcelain, BlameLine, BLAME_ZERO_SHA};
pub use branch::{list_branches, BranchRef, BranchRefKind};
pub use branch_changes::{get_change_scopes, BranchChangeEntry, ChangeKind, ChangeScopes};
pub use branch_ops::{
    append_to_gitignore, delete_branch, detect_default_branch, get_commits_ahead_of, rename_branch,
    restore_paths, BranchOpError,
};
pub use conflict::{
    detect_git_operation, get_repo_conflict_state, list_conflicted_paths, GitOperationKind,
    RepoConflictState,
};
pub use divergence::{compute_divergence, Divergence, MergeReadiness};
pub use log::{
    get_commit_detail, get_git_log, list_tags, CommitDetail, CommitDetailFile, GitLogCommit,
    GitLogOptions, GitLogResult,
};
pub use refs::{
    list_file_commits, list_recent_remote_branches, resolve_commit_ref_labels, CommitRefLabel,
    CommitRefLabelKind, RemoteBranchEntry,
};
pub use refs_watch::{GitRefsWatcher, RefsChangeEvent};
pub use remote::{list_remotes, GitRemote};
pub use repo::{
    detect_current_branch, init_repository, is_git_repo, is_git_worktree, main_checkout,
    merge_base, resolve_revision,
};
pub use smart_merge::{
    auto_resolve_conflicts, auto_resolve_paths, merge3, merge3_str, tokenize, AutoResolveReport,
};
pub use status::{
    head_commit_sha, ignored_untracked, list_git_statuses, list_staged_paths, read_blob,
    worktree_status, worktree_status_of, GitCleanBaseline, GitFileStatus, WorktreeStatus,
};
pub use sync::{
    add_path, checkout_branch, cherry_pick, commit, fetch, merge, publish, pull,
    pull_remote_into_current, push, push_current_to, rebase, revert, take_conflict_side, uncommit,
    GitOpResult,
};
pub use tree::{blob_at, git_blob_oid, stored_blob_oid, tree_at_commit};
pub use worktree::{
    check_removable, ensure_worktree, list_adoptable_worktrees, list_existing_worktrees,
    prune_worktrees, remove_worktree, EnsureWorktreeError, GitWorktreeEntry,
};
