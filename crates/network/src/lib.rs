//! Networking for rust-proof nodes and clients.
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
//!
//! The second is a set of transport drivers, each behind a cargo feature:
//!
//! | feature       | module          | for                                    |
//! |---------------|-----------------|----------------------------------------|
//! | `libp2p`      | `libp2p`        | desktop and server nodes               |
//! | `libp2p-lite` | `lite`          | microcontrollers; talks to `libp2p`    |
//! | `iroh`        | `iroh`          | nodes behind NAT, without port mapping |
//!
//! All three carry the same frames and present the same [`driver`]
//! interface. A node that enables more than one and joins them with
//! `MultiNetwork` relays between the networks simply by being a member of
//! both: a block announced by an embedded peer over the lite stack is
//! validated and then announced to iroh peers like any other block.
#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]
// Messages are moved through channels one at a time; boxing the large
// variants would cost an allocation per message for no benefit.
#![allow(clippy::large_enum_variant)]

extern crate alloc;

pub mod driver;
pub mod framing;
pub mod hello;
pub mod wire;

pub use driver::{NetworkCommand, NetworkEvent};
pub use hello::{LocalNode, PeerInfo, PeerRole};
pub use wire::{Request, Response};
