//! Code graph analysis and flows.
//!
//! This crate indexes a codebase into one graph artifact, freezes agent-written
//! flows with clusters against that graph, and builds the catalog that the
//! viewer reads.
//!
//! # Modules
//!
//! `analysis` turns a codebase root into a graph.
//! `store` owns the store folder and the graph artifact.
//! `flow` imports and verifies frozen flows.
//! `catalog` builds the catalog of graphs and flows for the viewer.
//! `query` searches graph nodes and lists their neighbors for agents.
//! `relay_ext` runs tekdek as a Relay extension: its worker and its commands.
//! `semantic` resolves the semantic edges of some nodes into the cache of a graph.
//! `serve` serves the embedded viewer and the listed files of one store.
//! `source_view` cuts the source of the step functions of one flow for the viewer.

#[cfg(not(any(feature = "python", feature = "rust", feature = "typescript")))]
compile_error!("enable the python, rust, or typescript feature");

pub mod analysis;
pub mod catalog;
pub mod diff;
pub mod flow;
pub mod query;
#[cfg(unix)]
pub mod relay_ext;
pub mod semantic;
pub mod serve;
mod source_view;
pub mod store;
