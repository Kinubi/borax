# 0.4.0 finality design workshop

Historical comparison exercise, not protocol rules. The
[checkpoint consensus design](checkpoint-consensus.md) supersedes the
round-based implementation plan below.

## Session 1: what can two honest nodes disagree about?

Read [fork choice](architecture.md#forks-and-finality), then trace
`advance_finality` in [chain storage](../crates/node/src/chain.rs).
Today a local depth calculation authorises pruning and snapshots. A vote
counter alone cannot replace it: we need a rule for which branch a node
may vote for, including after a crash.

Draw a common parent and two incompatible children X and Y. Give A, B, C
and D respectively 40, 30, 20 and 10 units of a fixed 100-unit stake.
For this exercise only, a quorum requires strictly more than two thirds
of the full stake, not just the stake currently reachable.

1. Partition A+B from C+D. Which side can form a quorum? Repeat with A+D
   against B+C. What goes wrong if each side recalculates the denominator?
2. A+B vote for X in round one. A+C+D vote for Y in round two. Nobody
   votes twice in one round. What must A remember before signing again?
3. Crash A just after its vote leaves the device. Mark the last safe point
   for a durable write. Repeat with storage restored from an older backup.
4. Heal the split. Explain both why a conflicting decision is impossible
   and how an honest node that voted for the losing branch can progress.

Deliverable: a message-by-message trace with round, phase, signer, target,
durable state and decision. Keep a failing trace as a regression fixture.

## Decisions before implementation

Proposed starting assumptions: less than one third Byzantine stake per
authorised set, authenticated votes, eventual network synchrony for progress,
and no rollback of honest signers' durable state. Safety means any two honest
finalised histories are prefix-compatible even during a partition. Progress
also requires a responsive quorum following the protocol. Never silently
fall back to depth or shrink the electorate during an outage.

Compare two approaches against the same traces:

| Candidate | Fit to test | Main cost to account for |
| --- | --- | --- |
| Tendermint-style rounds | Propose, prevote and precommit at each height | Round changes, locks and timeouts must coexist with slots |
| Finality gadget over the existing chain | Keep producing tentative blocks while voting on ancestors | Fork choice must respect votes; bound retained forks and state when finality stalls |

Record the selected protocol and rejected alternative here. Specify exactly
when votes are legal, when locks change, what a certificate proves and
which evidence allows progress in a later round. Give a safety argument
across rounds, not just quorum intersection within one round.

Before enabling changing membership, trace [validator rotation](../crates/core/src/state.rs)
and slashing on both forks. Decide which finalised state authorises the next
set, how to handle missed epochs and when stake can withdraw. A candidate
must not authorise its own electorate. Review seed selection separately:
describe the last proposer's withholding choices and compare deterministic
vectors before accepting a replacement.

## Review sequence and pairing

| Review | Driver | Navigator and independent checks |
| --- | --- | --- |
| 1. Protocol and failure traces | You draw the traces and choose rules | I challenge safety, progress and ESP memory assumptions |
| 2. Fixed-set votes and quorum | You implement portable types and arithmetic | I test exact thresholds, overflow, duplicate signers, wrong chain, set, phase and round |
| 3. Voting and recovery | You implement transitions; we review signing order together | I inject crashes around durable writes, equivocation and delayed messages |
| 4. Node and network | I integrate persistence, bounded gossip and certificate-driven pruning | You review restart behaviour, frame limits and stalled-finality resource bounds |
| 5. Membership, randomness and checkpoints | We design handover and trust rules; you drive verification | I test forked sets, invalid handovers, stale anchors and snapshot substitution |
| 6. Activation and release | I prepare compatibility tests, CI and operator notes | You review migration and run ESP measurements before activation |

Start with a fixed set in simulation only. Before deployment, decide whether
existing chains migrate at an agreed boundary or require fresh genesis.
Specify rejection of incompatible peers and stores. A 0.3.0 depth marker
is not a certificate. Bootstrap must verify the chain of authority from an
explicit trust anchor and bind the snapshot to the certified state.

Acceptance requires deterministic vectors, partition and restart simulations,
and checks that honest nodes never finalise conflicting hashes at a common
height. Test progress separately after communication recovers. Measure
certificate bytes, verification time, signer writes and peak memory on the
ESP32 before setting limits. Tests support but do not replace the argument.
