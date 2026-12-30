# Borax roadmap

The long-term test is whether a device can still validate the chain years
after deployment. Pruning old blocks does not bound the number of accounts
or the memory needed for reversible states. Measure both before promising
that a particular device can keep up.

These are proposed milestones, not dates or guarantees. For current
behaviour see the [architecture](docs/architecture.md) and
[deployment limits](docs/deployment.md#what-this-is-not-ready-for).

## 0.3.0 - Keep nodes running and make failures visible

Track completion on the release branch. Check an item only after its work
has landed on `master` and the relevant checks pass.

- [x] **Checkpoint bootstrap** (#7). A fresh node can start from a pruned
  source using an independently trusted pin, reject corrupt data, recover
  an interrupted installation and catch up. Genesis replay remains the default.
- [x] **Network resilience** (#9). Restore verified addresses after restart,
  fail over stalled block downloads, enforce connection and request limits,
  expire bans and produce blocks within the local frame budget.
- [x] **Runtime resilience** (#10). Expose head, finalised height, sync progress,
  peer count, pending transactions and failures through shared node statistics.
  Add desktop health and metrics endpoints and embedded diagnostics.
  Retry Wi-Fi and clock synchronisation. Keep direct-only networking unless relay
  certificates can be verified on the device.
- [ ] **Board measurements.** Confirm clock recovery and changed-address restart.
  Measure flash writes and memory before and after changes. See the
  [hardware evidence and outstanding checks](docs/validation.md).
- [x] **Release validation** (#11). Automate workspace tests, formatting, Clippy,
  `no_std` target builds and transport feature checks. Exercise partitions
  within the finality window and reconnects over real sockets. Record the
  ESP toolchain, firmware build and hardware results separately.
- [ ] **Release preparation** (#8). Reconcile with `master`, update the
  operator guide, check both lockfiles, verify packaged crates and dry-run
  publication. Publish only after merge and explicit release approval.

### Evidence to collect

Run two desktop validators and three ESP32 followers for seven days. Cycle
power, interrupt connectivity and add a fresh device after peers have pruned
the initial blocks. Supply a trusted checkpoint from a known operator. Compare
canonical hashes at a common finalized height after recovery, not just heights.
Record catch-up times, failed attempts and any manual intervention. A split
that produces conflicting finalized histories is outside this release's
recovery guarantee. Report untested scenarios explicitly.

For repeatable benchmarks, vary account count independently of chain height,
then vary fork depth and transaction load. Record peak RAM, snapshot bytes,
state-root time, block validation latency and bytes written per block alongside
hardware, build profile and workload. Use this baseline to set later budgets.

## Later milestones

Start 0.4.0 with the [checkpoint consensus design](docs/checkpoint-consensus.md).

| Release | Work | Evidence for completion |
| --- | --- | --- |
| **0.4.0 - Finality** | Specify safety, liveness and trust assumptions before implementing stake-weighted votes, quorum certificates, validator changes and improved epoch randomness. Decide how to handle offline validators. | Deterministic vectors and partition, restart and equivocation tests show no conflicting finalization under the stated assumptions. Verify checkpoint certificates from an explicit trust anchor. |
| **0.5.0 - State growth** | Replace full state copies with deltas or shared state, introduce storage-backed account access and incremental authenticated commitments. | Compare against full replay across forks, pruning and interrupted writes. Measure scaling against the 0.3 baseline and verify inclusion and absence proofs. |
| **0.6.0 - Light clients** | Verify headers, finality and account or transaction proofs in wallets without downloading the full ledger. | A wallet detects invalid proofs and wrong-chain responses, and distinguishes verified results from trusted RPC answers. |
| **0.7.0 - Operator security** | Encrypt software key storage, support hardware or remote signers, and document backup, migration and validator recovery. | Rehearse restore and signer outages without duplicate proposals or votes. Test migration from existing key files. |
| **0.8.0 - Resource guarantees** | Define archive, full, embedded and light profiles, including supported workloads and behaviour at capacity. | Publish measured RAM, storage, flash wear and latency budgets per profile. Repeat the soak test at the documented limits. |
| **0.9.0 - Compatibility** | Freeze candidate protocol and storage specifications. Run an extended mixed-version testnet with older firmware. | Demonstrate upgrade, recovery and clear refusal of incompatible peers, snapshots and stores. Publish test vectors and known limitations. |
| **1.0.0 - Stable release** | Stabilize public APIs and obtain independent review of consensus, networking, persistence and key management. | Publish review outcomes, remediation and retest evidence, compatibility policy and operational guidance. Do not release with unresolved critical findings. |

## Rules for every milestone

- Keep consensus deterministic and free of I/O. Keep node logic independent
  of executors and transports. Use the same validation rules on every full
  node, including embedded validators.
- Bound peer-controlled work and allocations. Define what happens at a
  limit. Give each durable change a crash-recovery test.
- For each consensus change, supply deterministic vectors and an activation
  plan. For wire, snapshot and store changes, document version negotiation,
  migration or explicit rejection before shipping, not just at 0.9.
- Keep the deployment limitations current. Peer scoring cannot guarantee
  honest bootstrap contacts, and certificates alone do not remove the need
  for a trustworthy starting point.
