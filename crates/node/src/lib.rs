//! The Borax node engine.
//!
//! This crate turns the consensus rules of `borax-core` into a working
//! node: it follows the chain, keeps a transaction pool, syncs with peers,
//! handles forks, proposes blocks when it is a validator, and reports
//! validators that equivocate.
//!
//! It is `no_std + alloc` and does not know what a socket, a file or a
//! thread is. A host program (a *runtime*) supplies three things:
//!
//! - a [`store::KeyValueStore`] for durable data;
//! - a network transport speaking the `borax-network` driver contract;
//! - a [`runner::Platform`] that tells the time and can sleep.
//!
//! With those, the whole of a runtime's node logic is one call to
//! [`runner::run`].
//!
//! # Structure
//!
//! - [`engine::NodeEngine`] is a synchronous state machine: input in,
//!   actions out. All behaviour lives here.
//! - [`chain::Chain`] is the block tree and its on-disk layout.
//! - [`mempool::Mempool`] holds pending transactions.
//! - [`runner`] is the thin async loop around the engine.
//!
//! # Example
//!
//! A single-validator node stepped by hand, with no network at all:
//!
//! ```
//! use borax_core::crypto::SoftwareIdentity;
//! use borax_core::genesis::Genesis;
//! use borax_node::config::NodeConfig;
//! use borax_node::engine::{NodeEngine, NodeInput};
//! use borax_node::store::MemoryStore;
//!
//! let genesis = Genesis::development();
//! let validator = SoftwareIdentity::new(Genesis::development_signing_key());
//! let config = NodeConfig { produce_blocks: true, ..NodeConfig::default() };
//!
//! let mut node = NodeEngine::new(
//!     &genesis,
//!     Box::new(MemoryStore::new()),
//!     Box::new(validator),
//!     config,
//! )
//! .unwrap();
//!
//! // Each tick that lands in a new slot produces a block.
//! let slot_ms = genesis.params.slot_duration_ms;
//! node.step(slot_ms, NodeInput::Tick);
//! node.step(2 * slot_ms, NodeInput::Tick);
//! assert_eq!(node.status().head_height, 2);
//! ```
#![no_std]
#![forbid(unsafe_code)]
// Messages are moved through channels one at a time; boxing the large
// variants would cost an allocation per message for no benefit.
#![allow(clippy::large_enum_variant)]

extern crate alloc;

pub mod attestation_validation;
pub mod chain;
pub mod config;
mod discovery;
pub mod engine;
pub mod mempool;
pub mod nodestats;
pub mod runner;
pub mod signing_journal;
pub mod store;

#[cfg(test)]
mod tests;
