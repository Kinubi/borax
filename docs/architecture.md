# Architecture

This document describes how Borax is put together: what each crate is
responsible for, how the pieces talk to each other, and what the design
deliberately leaves out.

## Layers

```text
  borax-runtime            borax-esp            borax-wallet
  (desktop node)        (ESP32 node)           (client)
       │                     │                     │
       │   store, identity, clock, transport       │
       ▼                     ▼                     │
  ┌─────────────────────────────────┐              │
  │        borax-node          │              │
  │  chain · mempool · sync · engine│              │
  └───────┬─────────────────┬───────┘              │
          │ rules           │ commands / events    │
          ▼                 ▼                      ▼
  ┌───────────────┐  ┌─────────────────────────────────┐
  │borax-core│  │       borax-network        │
  │ consensus     │  │    protocol · libp2p · iroh     │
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

## Consensus (`borax-core`)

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
- There are no smart contracts, light-client proofs or trustless state sync.

## The node (`borax-node`)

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

Genesis replay is the default. With an operator pin, a fresh node first
requests the matching finalized anchor from a peer on the same chain.
The pin is `tagged_hash("borax/checkpoint/v1", [genesis_hash, postcard(block),
state.to_bytes()])`. A peer supplies bytes, never authority to select a pin.
The block and state are concatenated in that order. Each reply carries the
total length and the next `min(remaining, negotiated frame size - 64)` bytes.
One request is outstanding at a time. The node retries at the current
offset after a timeout or reconnection; partial downloads are memory-only.
If the initial status exchange fails, an authenticated node peer becomes
eligible after the request timeout. The source lazily caches one encoded
bundle within its configured size limit until the anchor changes. Installation
emits `HeadChanged` before normal block catch-up.

The receiver checks the pin before decoding, then verifies the block
signature, transaction root and state root. It flushes the block and
snapshot before committing the `bootstrap` metadata (pin, hash, height).
If interrupted after that commit, opening the store completes the canonical
index and anchor. The bootstrap height remains a lower bound on history
even after subsequent snapshots replace the initial anchor.

On connecting, nodes exchange `Status`. A node that is behind requests
blocks by height range, one request at a time. Among eligible peers it
prefers the highest reliability score, breaking ties by advertised height.
Each connection starts at zero. A completed nonempty page earns one point;
timeouts, failed requests and responses of the wrong type or range cost two
points and put that source on cooldown for one request timeout. Scores
stay between -8 and 8. Another source can take over immediately.
When a peer announces a block whose parent
is unknown but whose height is not ahead, the peer is on another fork, and
the node downloads that fork from its last finalized height and lets fork
choice decide.

New blocks and transactions are announced to every connected node except
the one they came from. There is no gossip mesh; with the small peer
counts this design targets, announcing to everyone is the simpler choice.

### Block production

The node budgets transactions against its own frame size, reserving 64
bytes for protocol overhead and space for the signed header. If a transaction
does not fit, later nonces from that sender wait too. Other senders can
still fill the block. Only transactions successfully applied to the staged
state consume the budget. This is local policy, not a new consensus rule.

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

## The network (`borax-network`)

### Protocol

One request/response protocol:

| request | response |
|---|---|
| `Status` | head, finalized height, genesis hash |
| `Blocks { from, to }` | canonical blocks in that range, capped by count and size |
| `Checkpoint { pin, offset }` | total byte length and a chunk of the current finalized snapshot bundle |
| `AnnounceBlock(block)` | `Ack` |
| `AnnounceTransaction(tx)` | `Ack` |
| `Account { key }` | balance, nonce, stake |
| `SubmitTransaction(tx)` | accepted with its id, or rejected with a reason |
| `Peers` | signed address records of the responder and the nodes it is connected to |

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
| `iroh` | QUIC between public keys, with hole punching and relays. Built without its usual crypto backend (`iroh-core`) it also targets embedded devices that have `std` and Tokio |

### Peer discovery

A node needs one address to join. It finds the rest by asking.

Every driver reports the addresses it can be reached at. The node signs
them, with a sequence number, into a record under its chain key. On
connecting, and then once per discovery interval, a node sends `Peers` to
one of its peers and gets back that peer's record and the records of the
nodes that peer is connected to. While it has fewer connections than it
wants, it asks its drivers to dial some of the nodes it has learned of.

An address names its transport, and a driver only dials addresses of its
own. A record can therefore list a multiaddr and an iroh endpoint id side
by side, and discovery crosses transports the same way blocks do: a node
on two networks passes on records from both.

Records are free to produce, so the list a node keeps is defended rather
than trusted:

- Records are signed. A relay cannot alter one, and an old record cannot
  replace a newer one.
- The list has a fixed size, and any one peer can have supplied at most a
  quarter of it.
- When the list is full, only a record received from the node it
  describes is admitted, replacing the entry that has failed the most
  dial attempts.
- A node only passes on records of nodes it is connected to right now, so
  addresses of nodes that have gone away stop circulating.
- A node that cannot be reached is retried with doubling gaps and
  forgotten after four attempts. A peer dropped for breaking the rules is
  not learned again until its temporary ban ends.

This limits what one peer can do to another's view of the network. It
does not stop an attacker who controls every node a newcomer first talks
to; no discovery scheme does, which is why a node should be started with
more than one known address when it matters.

The node stores changed signed records and their sources in `Meta`.
It rechecks signatures and admission limits on restart. Disabling
discovery skips both cache loading and writes. Dial timers, connection
scores and bans are not persisted.

The default aggregate connection limit is 64 (8 for embedded nodes).
Each transport also counts pending handshakes toward its own limit.
An identity exceeding 512 requests in a fixed one-second window is
disconnected. Windows follow the identity across reconnects. At most twice
the connection limit can have active windows; new identities are refused
when that table is full. The default ban lasts 60 seconds, including for invalid
blocks and incompatible chains. The ban list holds at most as many entries
as the connection limit and evicts the earliest expiry first.

### Bridging

`MultiNetwork` presents several drivers as one. A node that runs two of
them is a peer on both networks. It needs no bridging logic: it receives a
block from one side, validates it, and announces it to all of its peers,
which include those on the other side.

```text
   ESP32 ────iroh────┐
                     ├── node with libp2p + iroh ──iroh── laptop behind NAT
   server ──libp2p───┘
```

## Runtimes

A runtime provides four things and one function that connects them.

| | `borax-runtime` | `borax-esp` |
|---|---|---|
| `KeyValueStore` | sled | NVS flash |
| `Identity` | key file | eFuse ECDSA key, or a key in NVS |
| clock | system time | system time after SNTP |
| transport | libp2p, optionally iroh | iroh, with a pure-Rust TLS backend |
| configuration | command line | build-time environment |
| executor | Tokio | Tokio, single-threaded |

To build another client, start from whichever is closer and replace the
part that differs.

## Identities and keys

| key | algorithm | used for |
|---|---|---|
| chain key | P-256 ECDSA | the account, block and transaction signatures, the hello |
| libp2p key | Ed25519 | the libp2p peer id |
| iroh key | Ed25519 | the iroh endpoint id |

All hashes are SHA-256 with a domain tag, so a hash computed for one
purpose can never be mistaken for another.
