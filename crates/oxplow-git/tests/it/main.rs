//! The crate's integration tests, one binary (each file under tests/ would link
//! its own).

#![allow(clippy::unwrap_used)]

mod ast_merge_spike;
mod commit_keeps_index;
mod gitignore_bytes;
mod literal_paths;
mod worktree_removal;
