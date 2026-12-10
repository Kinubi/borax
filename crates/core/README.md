# rust-proof-core

The consensus rules of the rust-proof proof-of-stake chain.

This crate defines what a valid chain is and nothing else. It has no
networking, storage, clock or async code. Every function is a pure function
of its arguments, and the crate builds for `no_std` targets with an
allocator, so a server and a microcontroller run exactly the same rules.

## What is in it

- `genesis`: `ChainParams` (slot length, epoch length, block reward,
  minimum stake and so on) and `Genesis`, the parameters plus the accounts
  that exist before block 1.
- `models`: `Transaction`, `BlockHeader`, `Block` and `SlashProof`.
- `state`: `State`, the account ledger and validator set, and how each
  kind of transaction changes it.
- `chain`: `apply_block` (validate a block and return the state after it),
  `build_block` (produce a signed block) and `is_better_head` (fork
  choice).
- `crypto`: P-256 ECDSA keys, SHA-256 with domain separation, and the
  `Identity` trait, which lets signing happen in software or in hardware
  that never reveals the key.

## Example

```rust
use rust_proof_core::chain::{apply_block, build_block};
use rust_proof_core::crypto::SoftwareIdentity;
use rust_proof_core::genesis::Genesis;

let genesis = Genesis::development();
let validator = SoftwareIdentity::new(Genesis::development_signing_key());

let parent = genesis.block();
let parent_state = genesis.state();

// Produce a block for slot 1 on top of genesis...
let built = build_block(
    &genesis.params,
    &parent.header,
    &parent_state,
    1,
    core::iter::empty(),
    &validator,
)
.unwrap();

// ...and validate it the way every other node would.
let next_state =
    apply_block(&genesis.params, &parent.header, &parent_state, &built.block).unwrap();
assert_eq!(next_state.state_root(), built.block.header.state_root);
```

## The rules

**Accounts.** An account is a P-256 public key with a balance, a nonce, a
stake and a list of pending withdrawals. A transaction must carry the
account's current nonce, which then increases by one.

**Transactions.** `Transfer` moves coins. `Stake` locks coins as validator
stake. `Unstake` removes stake at once and returns the coins after
`unstake_lock_epochs` epochs. `Slash` presents two headers signed by the
same validator for the same slot and destroys that validator's stake and
pending withdrawals. Each transaction pays a fee to the proposer of the
block that includes it. Signatures cover the chain id, so a transaction is
valid on one chain only. A transaction either applies completely or leaves
the state untouched.

**Slots and proposers.** Slot `n` begins at
`genesis_time_ms + n * slot_duration_ms`. For each slot one validator is
selected with probability proportional to its stake, using a seed that is
fixed for the epoch. Only that validator's block is valid for the slot. An
absent proposer leaves the slot empty.

**Epochs.** Every `epoch_length` slots the validator set is recomputed as
every account with at least `min_stake` staked, and the seed is re-derived
from the old seed and the hash of the last block before the boundary.

**Blocks.** A header holds the height, the slot, the parent hash, the
proposer, a Merkle root over the transactions and a root over the entire
state after the block. A block is valid if it extends its parent, its slot
is later than its parent's, its proposer is the one selected for the slot,
its signature verifies, every transaction applies, and both roots match.
The proposer receives the fees and `block_reward` new coins.

**Fork choice.** The higher block wins; at equal height the earlier slot,
then the lower hash.

## Limits

- The epoch seed can be influenced by whoever proposes the last block of
  an epoch. A production design would use a VRF or commit-reveal.
- There is no finality vote. Nodes built on this crate treat blocks
  `finality_depth` below their head as final, which is a local convention.
- A slashed validator's stake is destroyed, not redistributed.
- If every validator is slashed the chain stops.
- Merkle roots are computed, but there are no inclusion proofs yet, so
  light clients are not supported.
- `Genesis::development()` uses a published private key. It is for tests.

## Encoding

Hashes and signatures are computed over a fixed binary encoding defined by
the `ToBytes` trait, not over a serde format, so they do not depend on any
serialisation library. The serde implementations are for storage and
transport. In text formats such as JSON, keys are written as hex.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you state otherwise, any contribution you submit
for inclusion in this work shall be dual licensed as above, without any
additional terms or conditions.
