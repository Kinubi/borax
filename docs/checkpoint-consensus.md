# Borax 0.4.0: checkpoint consensus

**Decision for simulation:** combine checkpoint links with latest-message
fork choice. **Not authorised for activation.** The first implementation
has a fixed validator set. Keep the 0.3.0 network, storage and depth rule
unchanged until the activation gates below pass.

The design borrows from [Casper FFG](https://arxiv.org/abs/1710.09437)
and [Combining GHOST and Casper](https://arxiv.org/abs/2003.03052).
It is not Ethereum-compatible. Individual P-256 signatures, one vote per
epoch, simple direct-child finalisation and the fork filter below are
Borax choices. The papers do not establish liveness for this combination.

## Why this design

Keep slot production independent of finality. A temporarily unreachable
quorum need not stop proposals, but tentative blocks are reversible. At
the development settings of 32 slots per epoch and five seconds per slot,
one attestation per epoch means 540 scheduled attestations per day versus
34,560 votes for two voting phases per slot. These are not measured flash
writes. The cost is slower finality, stale head votes and potentially
unbounded tentative history. Compare against the [round-based alternative](finality.md)
if recovery or storage experiments fail.

## First pairing task: immutable validator commitment

Extend [ValidatorSet](../crates/core/src/consensus/validator_set.rs), not
the ledger. Only after existing validation, commit to the sorted snapshot:

```text
payload = count:u64be || (compressed_key:33 || stake:u64be) repeated count times
root    = tagged_hash("borax/validator-set/v1", [payload])
```

Sort by ascending raw key bytes, not by stake. Use the existing
[tagged hash](../crates/core/src/crypto.rs), not Serde. Cache the root once.
An index is a zero-based `u32` in this ordering. Reject unrepresentable
indices rather than truncating. Provide checked lookup in both directions.
The root identifies membership and weights, not an epoch or chain.

Independent fixture (hex, no separators): one validator, stake 100.

```text
key  036b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296
root 5355641e040490bd8bc9377ca8fc1b1deb81bd71cbe16d5467b62a3838e49f6e
```

Test input permutation, changed stake, changed membership, unknown keys,
index equal to length and reverse lookup. A certificate cannot establish
authority merely by supplying a snapshot with a matching root.

## Fixed-set state and events

Trust a configured genesis block hash, protocol version and genesis
electorate. Assume less than one third of its stake violates voting rules,
secure keys, durable non-rollback signer state and deterministic block
validation. Safety must survive arbitrary delays. For progress experiments
assume eventual timely delivery, bounded clock skew, available block data,
honest proposal opportunities and responsive honest stake above two thirds.
Never recompute the denominator from reachable peers.

Maintain a validated block tree, immutable electorate, justified checkpoints
with proofs, a finalised checkpoint, latest votes per signer, equivocation
evidence and link tallies. Keep the local signer's journal separate from
reversible chain state. The protocol consumes slot ticks, validated blocks,
attestations and certificates; it emits proposed head changes, evidence,
requests for missing data and durable finality updates.

* A checkpoint is `(epoch, block_hash)`. Genesis is justified and finalised
  at epoch zero. For epoch `e > 0`, take the last ancestor of the voted
  head at or before slot `e * epoch_length`, including the head itself.
  Use checked arithmetic. Empty boundaries carry the prior block forward;
  equal hashes at distinct epochs are distinct checkpoints.
* During epoch `e`, after the local proposal window, choose a validated
  head and its boundary checkpoint. Use the highest justified compatible
  source strictly earlier than `e`. Abstain if missing data, unsafe signing
  state or no eligible source. Do not translate nil votes into attestations.
  First simulation schedule: sign at the last slot of each epoch after
  processing available blocks. Simulate delayed delivery across boundaries.
* Verify an attestation against its historical context, not today's clock
  or head. Require `source.epoch < target.epoch`, both boundary mappings
  on the signed head's ancestry, head no later than the attestation slot,
  and target epoch equal to the slot's epoch. A head may predate the epoch
  after empty slots. Future messages wait until their slot; bound queues.
  Missing ancestors or source proofs trigger retrieval, not immediate credit.

## Signed data and certificates

Use a new domain, not the existing round vote encoding. All integers below
are unsigned big-endian; hashes are 32 bytes. Define the network by genesis
and an independently configured fork version. Distinct deployments sharing
genesis must use different fork versions.

```text
context = genesis_hash || fork_version:u32 || validator_root
link    = source_epoch:u64 || source_hash || target_epoch:u64 || target_hash
message = context || link || slot:u64 || head_hash
digest  = tagged_hash("borax/attestation/v1", [message])
```

Use the existing identity signing and verification API over the digest.
An individual attestation carries its signer index and signature. The
verifier reconstructs context from local trust and checks any advertised
root against it. No caller-supplied stake, tally or quorum flag is trusted.

**Different heads can support the same link.** A link certificate shares
the context and link, but keeps `(index:u32, slot:u64, head_hash, signature:64)`
per signer. Do not discard the signed head or reconstruct all signatures
against a single head. Each entry costs 108 bytes before framing. Bootstrap
also needs validated ancestry for the individual heads; a compact link alone
does not prove it. If this exceeds the embedded budget, compare separately
signed head and link messages before freezing the format.

Check length limits before allocation. Require strictly increasing in-range
indices; reject duplicates, trailing data, invalid signatures, invalid
ancestry and context mismatch. Sum each eligible stake once in `u128`.
Use [strict quorum](../crates/core/src/consensus/quorum.rs) against the full
snapshot. Repeated delivery is idempotent. Retain conflicting evidence;
never count a signer twice in one link or retroactively revoke finality.

## Justification, finalisation and head choice

1. A verified supermajority link from a justified source justifies its
   target. A gap is permitted. If the target epoch is exactly the source
   epoch plus one, finalise the **source**, not the target.
2. Advance finality monotonically along descendants. Persist the proof,
   anchor and state before pruning. A conflicting finality proof triggers
   a safety halt and evidence retention, never a longest-chain tie-break.
   Reprocess dependent links when their source becomes justified.
3. For simulation, start fork choice at the highest justified checkpoint
   compatible with finality, breaking equal epochs by lowest hash. Require
   boundary compatibility, not just block descent, including skipped slots.
   At each step pick the eligible child with most latest-message stake in
   its subtree, ties by lowest hash. Continue to a leaf. No proposer boost.
4. Keep the greatest target epoch per signer for head weighting. Ignore
   older arrivals for head choice, not for link proofs. Remove proven
   equivocators from local head weighting for the fixed-set experiment;
   do not shrink the quorum denominator. A stale vote outside the selected
   subtree adds no child weight. Recompute from evidence, not arrival order.

The existing [fork choice](../crates/core/src/chain.rs) and
[depth-based pruning](../crates/node/src/chain.rs) are not fallbacks in
this mode. Separate tentative head notifications from durable finality.

## Signing and evidence

For a single signer and network, distinct signed messages with the same
target epoch are a double vote, including different heads on one link.
Compare messages, not signature bytes. Two links surround one another if
`s1 < s2 < t2 < t1` or vice versa. Verify both signatures and historical
authority before accepting evidence. Do not require a conflicting branch
to remain eligible for local fork choice to recognise evidence.

For local signing, require strictly increasing target epochs and non-decreasing
source epochs. An identical latest request may replay the stored signature.
This conservative guard prevents both offences without retaining all votes:
a newer target cannot be inside an earlier link, and a non-decreasing source
cannot surround it. It may decline otherwise legal late votes. Keep the
guard across set changes; never reset it on a fork or epoch boundary.

Serialise signing per chain and key. Durably reserve the exact message
before invoking the signer; after a crash only that reservation may finish.
Persist the signed result before gossip. On corrupt, missing previously
initialised or potentially rolled-back journals, disable signing until
trusted recovery. A local file cannot itself detect restoration of an old
backup. Prevent concurrent use of the same key on multiple devices.

### M1: fixed-electorate signing prototype

The [journal](../crates/node/src/signing_journal.rs) is not enabled in the
running consensus engine. Provision only a genuinely new identity. On
restart use `Recovered::open` with the trusted key, context, electorate and
validated parameters. Missing history is not permission to provision again.

`validate_and_reserve` checks the genesis and [historical boundaries](../crates/node/src/attestation_validation.rs)
before advancing the guard. The caller supplies the clock, eligible head,
source justification and lookup budget. Missing blocks, unavailable proofs,
future slots and exhausted budgets defer the proposal without writing.
History read errors leave the ready journal intact. An uncertain journal
write returns only storage: recover before attempting another signature.
`sign_and_commit` releases the result only after durable replacement.
Recovery completes a reservation unchanged or restores a verified signed
decision. A checksum detects corruption, not unauthorised edits or rollback.

* [Desktop](../examples/borax-runtime/src/store.rs): dedicate a sled directory
  to each validator, separate from chain data. Replace one key and flush.
  The process-exit test skips normal shutdown after reservation and completion;
  it does not simulate power loss.
* [ESP32](../examples/borax-esp/src/store.rs): one validator per device.
  Use native NVS blob replacement and commit in `borax_signing`; the pinned
  Rust wrapper erases first. Reboot after an uncertain write. Never erase
  signing history during chain recovery.

Before activation, test actual power cuts on a disposable test identity
during both writes, including NVS page reclamation. Compare recovered records
against an external trace of acknowledged decisions. Require no regression,
no conflicting signature and no release before durable completion. Test
missing and corrupt history separately. Fork choice, proof retrieval and
the active engine's signing path remain integration work.

## Required traces and safety review

| Input | Expected result |
| --- | --- |
| Stake 60 of 90, then 61 of 90 | Reject quorum, then accept |
| Links `0 -> 1`, `1 -> 2` with quorum | Justify 1 then 2; finalise 1 |
| `0 -> 2`, then `2 -> 3` | First only justifies 2; second finalises 2 |
| Same target epoch, distinct head | Double vote; no second contribution |
| `(1,5)` and `(2,4)` in either order | Surround evidence |
| `(1,3)` and `(1,4)` | Neither offence |
| Two heads sharing a link, 40 and 30 of 100 | Link has quorum; head weights remain separate |
| 50/50 split, then heal | No quorum on either side; measure convergence after healing |
| Crash before signing, after signing, after persistence | No conflicting release; replay only the reserved decision |

Fixed-set safety argument to test: two conflicting justified targets at one
epoch imply intersecting quorums with more than one third double voting.
For a finalised checkpoint at epoch `a`, its direct child is justified at
`a+1`. On a conflicting justification path reaching a later finalised
checkpoint, consider the first target above `a`. A conflicting justification
at `a` or `a+1` gives the same-epoch case. Otherwise the crossing link starts
below `a` and ends above `a+1`, surrounding the finalising link. Its quorum
intersects that link's quorum by more than one third. This argument depends
on fixed weights and verified ancestry. It proves neither eventual progress
nor security across changing sets.

## Gates before deployment

* **Progress:** simulate withheld justifications, asymmetric delivery, stale
  head votes, empty epochs and partitions longer than the old depth window.
  Seek traces where honest validators cannot resume voting after healing.
  Specify timing and recovery rules and independently review the argument.
* **Membership:** do not use tentative [epoch rotation](../crates/core/src/state.rs)
  as authority. Evaluate a finalised handover committing old and new roots,
  activation epoch and weight changes, with separate quorums of both sets
  during transition. Specify delayed exits, churn limits, overlapping
  transitions, evidence retention and withdrawal timing. Prove cross-set
  safety before enabling any change, including slashing-induced reweighting.
* **Randomness:** keep selection unchanged only for baseline simulations.
  Compare delayed finalised seeds with a specified contribution protocol;
  measure withholding bias, missing contributions and embedded cost. Do not
  assume finalisation alone makes a proposer-controlled seed unbiased.
* **Bootstrap:** start from genesis or a recent explicit operator anchor.
  Verify each authorised transition, justification path, direct-child proof
  and snapshot state root. Define anchor freshness against withdrawal and
  evidence windows. Reject unsupported gaps; never trust a self-certified set.
* **Resources:** derive signer, message, orphan, fork and unfinalised-history
  caps from measured frame, RAM and flash budgets. Enforce before allocating.
  At capacity pause unsafe imports and signing, preserve finalised data and
  reserve space for recovery proofs. Test ESP32 restart and journal wear.
* **Activation:** version genesis parameters, messages, storage and handshake.
  Choose fresh genesis or a coordinated trusted migration explicitly. Never
  promote a depth marker into a certificate. Require deterministic cross-host
  fixtures and independent review before changing defaults.

## Pairing sequence

1. You implement snapshot commitment and index lookup. I test the fixture,
   permutations and boundaries. No changes to signed votes yet.
2. You define checkpoints, links and attestations; I test canonical bytes,
   historical context and mixed-head certificates. Retire round-only types
   once replacement tests cover the relevant behaviour.
3. You implement signing decisions and link tallying. I implement crash
   fixtures, storage and independent certificate verification tests.
4. Together model finality and fork choice. I build the event scheduler and
   replayable partition tests. Review traces before integrating the node.
5. Together specify handover and randomness. I handle networking, migration,
   performance measurements and CI after the gates above are satisfied.
