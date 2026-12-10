//! Pages: oxplow's one unit of UI and of answers — a page's metadata, its
//! named loaders (`loaders:`), and the tree of nodes that shows them
//! (`view:`). See `.context/pages-and-tabs.md` "Page files".

pub mod actions;
pub(crate) mod anchors;
pub mod checks;
pub mod content;
pub(crate) mod grep;
pub mod label;
pub(crate) mod live;
pub mod open_runs;
pub mod options;
pub mod panels;
pub mod parse;
pub mod path_tree;
pub mod refs;
pub mod renderers;
pub mod runner;
pub mod schema;
pub mod spec;
pub mod text;

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod content_tests;
#[cfg(test)]
mod doc_examples_tests;
#[cfg(test)]
mod grep_tests;
#[cfg(test)]
mod open_runs_tests;
#[cfg(test)]
mod options_tests;
#[cfg(test)]
mod page_keys_tests;
#[cfg(test)]
mod panels_tests;
#[cfg(test)]
mod renderers_tests;
#[cfg(test)]
mod runner_tests;
#[cfg(test)]
mod schema_tests;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod text_tests;
