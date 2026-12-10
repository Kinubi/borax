# Architecture

This document describes how rust-proof is put together: what each crate is
responsible for, how the pieces talk to each other, and what the design
deliberately leaves out.

## Layers

```text
  rp-runtime            erp-runtime            rp-wallet
  (desktop node)        (ESP32 node)           (client)
       │                     │                     │
       │   store, identity, clock, transport       │
       ▼                     ▼                     │
  ┌─────────────────────────────────┐              │
  │        rust-proof-node          │              │
  │  chain · mempool · sync · engine│              │
  └───────┬─────────────────┬───────┘              │
          │ rules           │ commands / events    │
          ▼                 ▼                      ▼
  ┌───────────────┐  ┌─────────────────────────────────┐
  │rust-proof-core│  │       rust-proof-network        │
  │ consensus     │  │ protocol · libp2p · lite · iroh │
  └───────────────┘  └─────────────────────────────────┘
```

Each layer knows only what it has to:

- **core** knows what a valid block is. It has no notion of time passing,
  of storage, or of other nodes.
- **node** knows what to do: which chain to follow, what to ask peers for,
  when to propose. It does not know how bytes are stored or sent.
- **network** knows how to reach peers and exchange messages. It does not
  know what the messages mean.
- A **runtime** supplies the things that differ between machines and wires
  the layers together.

## Consensus (`rust-proof-core`)

### Time

The chain's clock is the wall clock. Slot `n` starts at
`genesis_time_ms + n * slot_duration_ms`. Nothing in core reads a clock;
callers pass slot numbers in.

### Who may propose

Each slot has exactly one eligible proposer. It is chosen by hashing the
epoch seed with the slot number and using the result to pick a validator
with probability proportional to stake. The validator set and the seed are
fixed for `epoch_length` slots. At an epoch boundary the set becomes every
account with at least `min_stake` at stake, and the seed is rehashed with
the hash of the last block before the boundary.

If the proposer does not produce a block the slot is simply empty. The
next proposer builds on the same parent.

### State

The state is a map from public key to account (balance, nonce, stake,
pending withdrawals), plus the current epoch, seed and validator set. Its
root is a hash over a Merkle root of the accounts and the epoch data, and
every block header carries the root of the state after that block. Two
nodes that disagree about any balance therefore disagree about the block.

### Blocks

`apply_block(params, parent_header, parent_state, block)` returns the next
state or an error. It checks linkage, slot order, the proposer, the
signature, the transaction Merkle root, each transaction, and the state
root. `build_block` is its mirror: it runs the same steps to produce a
block, skipping candidate transactions that do not apply.

### Forks and finality

Between two valid chains a node prefers the one with the higher head; at
equal height the head with the earlier slot, then the lower hash.

There is no voting on finality. A node treats a block as final once it is
`finality_depth` blocks below its head, and will not switch to a chain that
does not contain it.

### Slashing

Signing two different headers for one slot is the offence the protocol
punishes. The two signed headers are the proof, anyone may submit them in
a `Slash` transaction, and the offender's stake and pending withdrawals
are destroyed.

### What this design does not do

- The proposer of an epoch's last block has some influence over the next
  seed, because it can choose what to put in that block.
- Depth-based finality is a convention among honest nodes, not a
  guarantee. A network split for longer than the finality window does not
  heal by itself.
- Nothing penalises a validator for being offline.
- There are no smart contracts, no light-client proofs and no state sync.

## The node (`rust-proof-node`)

### A state machine without I/O

`NodeEngine::step(now_ms, input)` takes the time and one input and returns
a list of actions. Inputs are a timer tick, a network event, or a locally
submitted transaction. Actions are network commands and notifications. The
engine never waits, never spawns and never reads a clock, which is what
lets one implementation serve a server, a microcontroller and the test
suite, where several engines are stepped against a simulated network.

`runner::run` is the small async loop that most hosts use to drive it: it
waits for whichever comes first of a network event, a local command or the
engine's next deadline.

### Storage

The engine owns a `KeyValueStore`, a synchronous get/put/delete interface
with four columns:

| column | key | value |
|---|---|---|
| `Blocks` | block hash | the block |
| `Canonical` | height | hash of the canonical block at that height |
| `Snapshots` | block hash | the full state after that block |
| `Meta` | name | genesis hash, anchor, pruning floor, last proposed slot |

Blocks above the last finalized block live in memory as a tree, each with
its state, so switching forks is a pointer change. When a block becomes
final the branches that do not contain it are dropped. Every
`snapshot_interval` finalized blocks the state at that point is written as
the new *anchor*. On restart the engine loads the anchor and replays the
blocks above it.

With `block_retention` set, blocks older than that many below the anchor
are deleted, which bounds storage on small devices.

### Sync

On connecting, nodes exchange `Status`. A node that is behind requests
blocks by height range from the peer that is furthest ahead, one request at
a time, until it has caught up. When a peer announces a block whose parent
is unknown but whose height is not ahead, the peer is on another fork, and
the node downloads that fork from its last finalized height and lets fork
choice decide.

New blocks and transactions are announced to every connected node except
the one they came from. There is no gossip mesh; with the small peer
counts this design targets, announcing to everyone is the simpler choice.

### Block production

On a tick in a new slot, a node with `produce_blocks` set asks core to
build a block. If the node's identity is not the slot's proposer this
fails immediately and cheaply. Before a block leaves the node, the slot
number is written to storage; after a crash the node will not sign for
that slot again.

### Transaction pool

Per sender, transactions are held in sequence order; a gap of more than 16
ahead of the account's nonce is refused. Across senders, block production
takes the highest fees first while respecting each sender's order. A full
pool evicts the lowest fee. Transactions from blocks that are reorganised
away return to the pool.

## The network (`rust-proof-network`)

### Protocol

One request/response protocol:

| request | response |
|---|---|
| `Status` | head, finalized height, genesis hash |
| `Blocks { from, to }` | canonical blocks in that range, capped by count and size |
| `AnnounceBlock(block)` | `Ack` |
| `AnnounceTransaction(tx)` | `Ack` |
| `Account { key }` | balance, nonce, stake |
| `SubmitTransaction(tx)` | accepted with its id, or rejected with a reason |

Messages are postcard-encoded and framed with a varint length. Each
request uses its own stream.

### The hello

A transport authenticates its own identifier: a libp2p peer id, an iroh
endpoint id. The chain identifies participants by P-256 keys. The first
exchange on every connection ties the two together. Each side sends its
chain key, the transport identifier the other side has already verified
for it, the genesis hash, its role and its limits, all signed with the
chain key. A hello copied from one connection is useless on another,
because the transport identifier would not match.

Roles are `Node` and `Client`. Nodes never send requests to clients, and a
client may hold the same key as a node, so a validator's operator can use a
wallet against their own node.

### Drivers

A driver is a future that takes `NetworkCommand`s from a channel and puts
`NetworkEvent`s on another. Peers are named by chain key in both
directions, so nothing above a driver depends on the transport.

All drivers share one implementation of the protocol, `service::Service`.
A transport only has to report connections, deliver inbound streams and
open outbound ones:

| driver | transport |
|---|---|
| `libp2p` | rust-libp2p: TCP, Noise, Yamux |
| `lite` | the same protocols, implemented in about a thousand lines with no runtime dependency, for microcontrollers |
| `iroh` | QUIC between public keys, with hole punching and relays |

### Bridging

`MultiNetwork` presents several drivers as one. A node that runs two of
them is a peer on both networks. It needs no bridging logic: it receives a
block from one side, validates it, and announces it to all of its peers,
which include those on the other side.

```text
   ESP32 ──lite/TCP──┐
                     ├── node with libp2p + iroh ──iroh── laptop behind NAT
   server ──libp2p───┘
```

## Runtimes

A runtime provides four things and one function that connects them.

| | `rp-runtime` | `erp-runtime` |
|---|---|---|
| `KeyValueStore` | sled | NVS flash |
| `Identity` | key file | eFuse ECDSA key, or a key in NVS |
| clock | system time | system time after SNTP |
| transport | libp2p, optionally iroh | lite |
| configuration | command line | build-time environment |
| executor | Tokio | one thread, `block_on` |

To build another client, start from whichever is closer and replace the
part that differs.

## Identities and keys

| key | algorithm | used for |
|---|---|---|
| chain key | P-256 ECDSA | the account, block and transaction signatures, the hello |
| libp2p key | Ed25519 (desktop), the chain key (lite) | the libp2p peer id |
| iroh key | Ed25519 | the iroh endpoint id |

The embedded stack reuses the chain key as its libp2p key so that a device
with one hardware-protected key needs no second key in flash.

All hashes are SHA-256 with a domain tag, so a hash computed for one
purpose can never be mistaken for another.
