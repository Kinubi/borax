//! A rust-proof node for desktops and servers.
//!
//! This crate is deliberately small. The chain rules are in
//! `rust-proof-core`, the node's behaviour is in `rust-proof-node` and the
//! transports are in `rust-proof-network`. What remains here is the choice
//! of parts for one kind of machine:
//!
//! - [`store`]: sled as the database;
//! - [`keys`]: keys in files;
//! - [`genesis`]: the chain definition as a JSON file;
//! - [`platform`]: the system clock and Tokio timers;
//! - [`node`]: the function that connects them.
//!
//! It is a library as well as a binary so that it can be the starting
//! point for other clients: depend on it, call [`node::start`], and add
//! what you need around the running node.

pub mod genesis;
pub mod keys;
pub mod node;
pub mod platform;
pub mod store;
