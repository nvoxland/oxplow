//! The crate's integration tests, one binary (each file under tests/ would link
//! its own).

#![allow(clippy::unwrap_used)]

mod corpus_fixtures;
mod coverage_native;
mod fixtures;
mod junit_native;
mod lcov_cost;
mod worker;
mod worker_cost;
