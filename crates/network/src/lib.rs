//! Networking for Borax nodes and clients.
//!
//! The crate has two layers.
//!
//! The first is always available and is `no_std + alloc`:
//!
//! - [`wire`]: the request/response protocol.
//! - [`hello`]: the handshake that ties a transport connection to a chain
//!   identity.
//! - [`framing`]: how messages are laid out on a byte stream.
//! - [`driver`]: the command/event contract every transport implements.
//! - [`discovery`]: signed address records, by which nodes find each other.
//!
//! The second needs `std` and is enabled by cargo features:
//!
//! | feature       | adds                                                     |
//! |---------------|----------------------------------------------------------|
//! | `std`         | `service`, `multi`, `client`, `io`, `error`              |
//! | `libp2p`      | `libp2p`: rust-libp2p, for desktop and server nodes      |
//! | `libp2p-lite` | `lite`: a small stack for microcontrollers that          |
//! |               | interoperates with `libp2p`                              |
//! | `iroh`        | `iroh`: for nodes that cannot accept inbound connections |
//!
//! Each driver is a `service::Transport` (how to reach other machines)
//! wrapped in a `service::Service` (the hello handshake, peer tracking,
//! requests, limits and timeouts). All three therefore behave the same and
//! carry the same frames.
//!
//! `multi::MultiNetwork` joins several drivers into one. A node that runs
//! two of them is a peer on both networks, and relays between them in the
//! ordinary course of validating and announcing blocks. Nothing needs to
//! be translated.
//!
//! `client::Client` is a request/response helper for programs such as
//! wallets that only ask questions.
#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]
// Messages are moved through channels one at a time; boxing the large
// variants would cost an allocation per message for no benefit.
#![allow(clippy::large_enum_variant)]

extern crate alloc;

pub mod discovery;
pub mod driver;
pub mod framing;
pub mod hello;
pub mod wire;

#[cfg(feature = "std")]
pub mod client;
#[cfg(feature = "std")]
pub mod error;
#[cfg(feature = "std")]
pub mod io;
#[cfg(feature = "std")]
pub mod multi;
#[cfg(feature = "std")]
pub mod service;

#[cfg(feature = "iroh")]
pub mod iroh;
#[cfg(feature = "libp2p")]
pub mod libp2p;
#[cfg(feature = "libp2p-lite")]
pub mod lite;

pub use discovery::{PeerAddress, PeerRecord};
pub use driver::{NetworkCommand, NetworkEvent};
pub use hello::{LocalNode, PeerInfo, PeerRole};
pub use wire::{Request, Response};
