# Borax

A small proof-of-stake blockchain in Rust that runs the same node on a
server and on a microcontroller.

The name is from blacksmithing: borax is the flux that keeps steel from
oxidising at the weld, so that separate pieces can be joined cleanly. The
project began as "rust-proof", and the pun survives.

It is three library crates and three example programs built from them.

## Crates

| crate | what it is | `no_std` |
|---|---|---|
| [`borax-core`](crates/core) | The consensus rules: transactions, blocks, the account ledger, staking, slashing, block validation and fork choice. Pure functions over plain data. | yes |
| [`borax-node`](crates/node) | The node: chain storage, fork handling, sync, transaction pool, block production. A synchronous state machine with no I/O of its own. | yes |
| [`borax-network`](crates/network) | The peer protocol, and two transports that carry it: rust-libp2p and iroh. | protocol layer only |

The split is by what each crate has to know. `core` knows nothing about
time, storage or peers. `node` knows what to do with blocks and peers but
not how bytes reach them. `network` moves bytes and knows nothing about
what a block means.

## Examples

| program | what it is |
|---|---|
| [`borax-runtime`](examples/borax-runtime) | A node for desktops and servers: sled, key files, libp2p and iroh. |
| [`borax-esp`](examples/borax-esp) | The same node as firmware for the ESP32-P4: NVS flash, an eFuse key, iroh for the network. |
| [`borax-wallet`](examples/borax-wallet) | A command-line wallet. |

The two runtimes are thin on purpose. Each is a few hundred lines that
pick a database, a key store, a clock and a transport, and hand them to the
shared node. They are meant to be read and copied as the starting point for
other clients.

## Quick start

```sh
# A development chain with one validator.
cargo run -p borax-runtime -- run --dev --validator

# In another terminal: a wallet.
cargo run -p borax-wallet -- new
cargo run -p borax-wallet -- --dev --dev-validator transfer <address printed above> 5000
cargo run -p borax-wallet -- --dev balance
```

See each example's README for more, including how to start a chain of your
own and how to add an ESP32 to it.

## How it works, briefly

Time is divided into slots. For each slot one validator is chosen, weighted
by stake, and may propose one block. Nodes follow the longest valid chain
and treat blocks a configured depth below the head as final. A validator
that signs two blocks for the same slot can be reported by anyone and loses
its stake.

Accounts are P-256 public keys. Transactions transfer coins, stake them,
start a stake withdrawal, or report a double-signing validator. Every block
header commits to its transactions and to the full state after it.

Peers speak one request/response protocol over whichever transport
connects them. A node on two transports relays between them, which is how
an embedded device on a LAN and a laptop behind a NAT end up on the same
chain. A node needs the address of one other node to join; it learns the
rest from its peers, which exchange signed address records.

[docs/architecture.md](docs/architecture.md) describes all of this in
detail, including what the design does not attempt.
[docs/deployment.md](docs/deployment.md) explains how to set up a network
of your own: creating the chain, running validators, and letting other
nodes, wallets and embedded boards join.
The [roadmap](ROADMAP.md) lists release goals and how to verify them.

## Status

Version 0.3 adds optional [trusted checkpoint bootstrap](docs/deployment.md#joining-from-a-trusted-checkpoint)
for fresh nodes joining from pruned peers. Genesis replay remains the default.

The code is tested, including multi-node tests over real
sockets, but it has not been audited and the consensus design has known
limits that are listed in the architecture document. It is suitable for
learning, experiments and private test networks. Do not use it to hold
anything of value.

## Building

```sh
cargo test --workspace --all-features
```

`examples/borax-esp` is a separate cargo workspace that needs the ESP
toolchain; see its README.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you state otherwise, any contribution you submit
for inclusion in this work shall be dual licensed as above, without any
additional terms or conditions.
