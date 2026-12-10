//! Consensus rules for the rust-proof proof-of-stake chain.
//!
//! This crate is the single source of truth for what a valid chain looks
//! like. It contains no networking, storage, clocks or async code, and it
//! builds for `no_std` targets with an allocator, so the same rules run on a
//! server and on a microcontroller.
//!
//! # Layout
//!
//! - [`genesis`]: chain parameters and the genesis allocation. Everything a
//!   node needs to agree on before block 1.
//! - [`models`]: transactions, block headers, blocks and slashing evidence.
//! - [`state`]: the account ledger and validator set, and how transactions
//!   change them.
//! - [`chain`]: block validation, block production and fork choice.
//! - [`crypto`]: P-256 ECDSA keys, hashing and the [`crypto::Identity`]
//!   signing abstraction.
//!
//! # Example
//!
//! ```
//! use rust_proof_core::chain::{apply_block, build_block};
//! use rust_proof_core::crypto::SoftwareIdentity;
//! use rust_proof_core::genesis::Genesis;
//!
//! let genesis = Genesis::development();
//! let validator = SoftwareIdentity::new(Genesis::development_signing_key());
//!
//! let parent = genesis.block();
//! let parent_state = genesis.state();
//!
//! // Slot 1 belongs to the only validator in the development genesis.
//! let built = build_block(
//!     &genesis.params,
//!     &parent.header,
//!     &parent_state,
//!     1,
//!     core::iter::empty(),
//!     &validator,
//! )
//! .unwrap();
//!
//! let next_state =
//!     apply_block(&genesis.params, &parent.header, &parent_state, &built.block).unwrap();
//! assert_eq!(next_state.state_root(), built.block.header.state_root);
//! ```
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod chain;
pub mod crypto;
pub mod errors;
pub mod genesis;
pub mod hex;
pub mod merkle;
pub mod models;
pub mod state;
pub mod traits;
