//! The crate's integration tests, one binary (each file under tests/ would link
//! its own).

#![allow(clippy::unwrap_used)]

mod common;
mod hook_goldens;
mod hook_marshaling;
mod mcp_wire;
mod observe_conformance;
mod replayed_harnesses;
