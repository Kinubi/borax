//! End-to-end tests that run several engines against a simulated network.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec;
use alloc::vec::Vec;

use borax_core::chain::build_block;
use borax_core::crypto::{Identity, PeerId, SoftwareIdentity};
use borax_core::genesis::{Genesis, GenesisAccount};
use borax_core::models::block::Block;
use borax_core::models::transaction::{Transaction, TransactionData};
use borax_network::discovery::PeerAddress;
use borax_network::driver::{NetworkCommand, NetworkEvent};
use borax_network::hello::{PeerInfo, PeerRole};
use borax_network::wire::{RejectReason, Request, Response};

use crate::config::NodeConfig;
use crate::engine::{DropReason, NodeAction, NodeEngine, NodeInput, Notification};
use crate::store::{KeyValueStore, MemoryStore};

struct SimNode {
    engine: NodeEngine,
    peer: PeerId,
    notifications: Vec<Notification>,
}

/// A fake network: routes commands between engines instantly and in order.
struct Sim {
    genesis: Genesis,
    nodes: Vec<SimNode>,
    links: BTreeSet<(usize, usize)>,
    now_ms: u64,
    /// Driver-side request id to (requesting node, its own id).
    inflight: BTreeMap<u64, (usize, u64)>,
    next_id: u64,
    queue: VecDeque<(usize, NodeInput)>,
    /// Responses seen by nodes that are plain clients in a test.
    disconnects: Vec<(usize, PeerId)>,
    /// Addresses nodes can be dialled at.
    addresses: BTreeMap<PeerAddress, usize>,
    /// Every dial attempt: who dialled, and what.
    dials: Vec<(usize, PeerAddress)>,
    /// Nodes that have been switched off.
    stopped: BTreeSet<usize>,
}

fn identity(seed: u8) -> SoftwareIdentity {
    SoftwareIdentity::from_bytes(&[seed; 32]).unwrap()
}

fn dev_validator() -> SoftwareIdentity {
    SoftwareIdentity::new(Genesis::development_signing_key())
}

fn producing() -> NodeConfig {
    NodeConfig {
        produce_blocks: true,
        ..NodeConfig::default()
    }
}

impl Sim {
    fn new(genesis: Genesis) -> Self {
        Self {
            genesis,
            nodes: Vec::new(),
            links: BTreeSet::new(),
            now_ms: 0,
            inflight: BTreeMap::new(),
            next_id: 1_000_000,
            queue: VecDeque::new(),
            disconnects: Vec::new(),
            addresses: BTreeMap::new(),
            dials: Vec::new(),
            stopped: BTreeSet::new(),
        }
    }

    fn add(&mut self, identity: SoftwareIdentity, config: NodeConfig) -> usize {
        self.add_with_store(identity, config, Box::new(MemoryStore::new()))
    }

    fn add_with_store(
        &mut self,
        identity: SoftwareIdentity,
        config: NodeConfig,
        store: Box<dyn KeyValueStore + Send>,
    ) -> usize {
        let peer = identity.peer_id();
        let engine = NodeEngine::new(&self.genesis, store, Box::new(identity), config).unwrap();
        self.nodes.push(SimNode {
            engine,
            peer,
            notifications: Vec::new(),
        });
        self.nodes.len() - 1
    }

    fn info(&self, index: usize, role: PeerRole) -> PeerInfo {
        let local = self.nodes[index].engine.local_node();
        PeerInfo {
            peer: self.nodes[index].peer,
            public_key: self.nodes[index].engine.identity().verifying_key(),
            role,
            max_frame_len: local.max_frame_len,
            max_blocks_per_response: local.max_blocks_per_response,
        }
    }

    fn link(a: usize, b: usize) -> (usize, usize) {
        (a.min(b), a.max(b))
    }

    fn connect(&mut self, a: usize, b: usize) {
        self.links.insert(Self::link(a, b));
        let info_a = self.info(a, PeerRole::Node);
        let info_b = self.info(b, PeerRole::Node);
        self.queue.push_back((
            a,
            NodeInput::Network(NetworkEvent::PeerConnected { info: info_b }),
        ));
        self.queue.push_back((
            b,
            NodeInput::Network(NetworkEvent::PeerConnected { info: info_a }),
        ));
        self.run();
    }

    fn disconnect(&mut self, a: usize, b: usize) {
        if self.links.remove(&Self::link(a, b)) {
            let (peer_a, peer_b) = (self.nodes[a].peer, self.nodes[b].peer);
            self.queue.push_back((
                a,
                NodeInput::Network(NetworkEvent::PeerDisconnected { peer: peer_b }),
            ));
            self.queue.push_back((
                b,
                NodeInput::Network(NetworkEvent::PeerDisconnected { peer: peer_a }),
            ));
            self.run();
        }
    }

    /// Gives a node an address others can dial, and tells the node.
    fn listen(&mut self, index: usize) -> PeerAddress {
        let address = PeerAddress::new("sim", alloc::format!("node-{index}"));
        self.addresses.insert(address.clone(), index);
        self.input(
            index,
            NodeInput::Network(NetworkEvent::LocalAddress {
                address: address.clone(),
            }),
        );
        address
    }

    /// Advances time by `ms` and ticks every node.
    fn advance(&mut self, ms: u64) {
        self.now_ms += ms;
        for index in 0..self.nodes.len() {
            self.queue.push_back((index, NodeInput::Tick));
        }
        self.run();
    }

    fn linked(&self, a: usize, b: usize) -> bool {
        self.links.contains(&Self::link(a, b))
    }

    fn index_of(&self, peer: &PeerId) -> Option<usize> {
        self.nodes.iter().position(|node| node.peer == *peer)
    }

    fn input(&mut self, index: usize, input: NodeInput) {
        self.queue.push_back((index, input));
        self.run();
    }

    fn run(&mut self) {
        while let Some((index, input)) = self.queue.pop_front() {
            if self.stopped.contains(&index) {
                continue;
            }
            let actions = self.nodes[index].engine.step(self.now_ms, input);
            for action in actions {
                match action {
                    NodeAction::Notify(notification) => {
                        self.nodes[index].notifications.push(notification);
                    }
                    NodeAction::Network(command) => self.route(index, command),
                }
            }
        }
    }

    fn route(&mut self, from: usize, command: NetworkCommand) {
        let from_peer = self.nodes[from].peer;
        match command {
            NetworkCommand::Request { peer, id, request } => {
                let target = self
                    .index_of(&peer)
                    .filter(|to| self.links.contains(&Self::link(from, *to)));
                match target {
                    Some(to) => {
                        let driver_id = self.next_id;
                        self.next_id += 1;
                        self.inflight.insert(driver_id, (from, id));
                        self.queue.push_back((
                            to,
                            NodeInput::Network(NetworkEvent::Request {
                                peer: from_peer,
                                id: driver_id,
                                request,
                            }),
                        ));
                    }
                    None => self.queue.push_back((
                        from,
                        NodeInput::Network(NetworkEvent::RequestFailed { peer, id }),
                    )),
                }
            }
            NetworkCommand::Respond { id, response, .. } => {
                if let Some((requester, original_id)) = self.inflight.remove(&id) {
                    self.queue.push_back((
                        requester,
                        NodeInput::Network(NetworkEvent::Response {
                            peer: from_peer,
                            id: original_id,
                            response,
                        }),
                    ));
                }
            }
            NetworkCommand::Disconnect { peer } => {
                self.disconnects.push((from, peer));
                if let Some(to) = self.index_of(&peer) {
                    self.disconnect(from, to);
                }
            }
            NetworkCommand::Dial { address } => {
                self.dials.push((from, address.clone()));
                if let Some(&to) = self.addresses.get(&address)
                    && to != from
                    && !self.stopped.contains(&to)
                    && !self.links.contains(&Self::link(from, to))
                {
                    self.connect(from, to);
                }
            }
        }
    }

    /// Moves time to the start of `slot` and ticks every node.
    fn slot(&mut self, slot: u64) {
        self.now_ms = self.genesis.params.slot_start_ms(slot);
        for index in 0..self.nodes.len() {
            self.queue.push_back((index, NodeInput::Tick));
        }
        self.run();
    }

    fn slots(&mut self, range: core::ops::RangeInclusive<u64>) {
        for slot in range {
            self.slot(slot);
        }
    }

    fn height(&self, index: usize) -> u64 {
        self.nodes[index].engine.status().head_height
    }

    fn head(&self, index: usize) -> [u8; 32] {
        self.nodes[index].engine.status().head_hash
    }

    /// Sends a request to `to` as if from a connected client and returns
    /// the answer.
    fn ask(&mut self, to: usize, client: &SoftwareIdentity, request: Request) -> Response {
        let info = PeerInfo {
            peer: client.peer_id(),
            public_key: client.verifying_key(),
            role: PeerRole::Client,
            max_frame_len: 64 * 1024,
            max_blocks_per_response: 16,
        };
        let peer = info.peer;
        let mut actions = self.nodes[to].engine.step(
            self.now_ms,
            NodeInput::Network(NetworkEvent::PeerConnected { info }),
        );
        actions.extend(self.nodes[to].engine.step(
            self.now_ms,
            NodeInput::Network(NetworkEvent::Request {
                peer,
                id: 7,
                request,
            }),
        ));

        let mut answer = None;
        for action in actions {
            match action {
                NodeAction::Network(NetworkCommand::Respond {
                    peer: p,
                    id: 7,
                    response,
                }) if p == peer => {
                    answer = Some(response);
                }
                NodeAction::Network(NetworkCommand::Request { peer: p, .. }) if p == peer => {
                    panic!("nodes must not send requests to clients");
                }
                NodeAction::Network(command) => self.route(to, command),
                NodeAction::Notify(notification) => {
                    self.nodes[to].notifications.push(notification);
                }
            }
        }
        self.run();
        self.input(
            to,
            NodeInput::Network(NetworkEvent::PeerDisconnected { peer }),
        );
        answer.expect("node answered the client")
    }
}

fn transfer(
    genesis: &Genesis,
    sender: &SoftwareIdentity,
    receiver: &SoftwareIdentity,
    amount: u64,
    sequence: u64,
    fee: u64,
) -> Transaction {
    Transaction::sign(
        sender,
        genesis.params.chain_id,
        TransactionData::Transfer {
            receiver: receiver.verifying_key(),
            amount,
        },
        sequence,
        fee,
    )
    .unwrap()
}

/// A genesis with two equally staked validators and a short finality window.
fn two_validator_genesis(a: &SoftwareIdentity, b: &SoftwareIdentity) -> Genesis {
    let mut genesis = Genesis::development();
    genesis.params.finality_depth = 64;
    genesis.accounts = vec![
        GenesisAccount {
            key: a.verifying_key(),
            balance: 10_000,
            stake: 50_000,
        },
        GenesisAccount {
            key: b.verifying_key(),
            balance: 10_000,
            stake: 50_000,
        },
    ];
    genesis
}

#[test]
fn stats_measure_uptime_from_first_step_even_when_idle() {
    let mut sim = Sim::new(Genesis::development());
    let node = sim.add(identity(2), NodeConfig::default());
    let engine = &mut sim.nodes[node].engine;
    let fresh = engine.stats(100);
    assert_eq!(fresh.uptime_ms, 0);
    assert_eq!(fresh.sync_target, None);
    assert_eq!(fresh.node_counters.blocks_produced, 0);
    assert_eq!(fresh.node_counters.blocks_imported, 0);
    assert_eq!(fresh.node_counters.transactions_received(), 0);
    assert_eq!(fresh.node_counters.transactions_included, 0);
    assert_eq!(fresh.node_counters.reorgs, 0);
    assert_eq!(fresh.node_counters.storage_errors, 0);

    engine.step(200, NodeInput::Tick);
    engine.step(300, NodeInput::Tick);
    assert_eq!(engine.stats(550).uptime_ms, 350);
    assert_eq!(engine.stats(150).uptime_ms, 0);
}

#[test]
fn stats_track_sync_sources_not_wallet_connections() {
    let mut sim = Sim::new(Genesis::development());
    let source = sim.add(dev_validator(), producing());
    sim.slots(1..=3);
    let follower = sim.add(identity(2), NodeConfig::default());
    let wallet = sim.add(identity(3), NodeConfig::default());
    let info = sim.info(wallet, PeerRole::Client);
    sim.input(
        follower,
        NodeInput::Network(NetworkEvent::PeerConnected { info }),
    );
    assert_eq!(
        sim.nodes[follower].engine.stats(sim.now_ms).sync_target,
        None
    );
    sim.connect(source, follower);
    let stats = sim.nodes[follower].engine.stats(sim.now_ms);
    assert_eq!(stats.connected_peers, 2);
    assert_eq!(stats.sync_target, Some(3));
    assert_eq!(stats.node_counters.blocks_imported, 3);
    assert_eq!(stats.node_counters.blocks_produced, 0);
    sim.disconnect(source, follower);
    assert_eq!(
        sim.nodes[follower].engine.stats(sim.now_ms).sync_target,
        None
    );
}

#[test]
fn stats_count_submission_outcomes_and_local_imports_once() {
    let mut sim = Sim::new(Genesis::development());
    let node = sim.add(dev_validator(), producing());
    let tx = transfer(&sim.genesis, &dev_validator(), &identity(9), 250, 0, 3);
    sim.input(node, NodeInput::SubmitTransaction(tx.clone()));
    sim.input(node, NodeInput::SubmitTransaction(tx));
    let before = sim.nodes[node].engine.stats(sim.now_ms);
    assert_eq!(before.pending_transactions, 1);
    assert_eq!(before.node_counters.transactions_accepted, 1);
    assert_eq!(before.node_counters.transactions_rejected, 1);
    assert_eq!(before.node_counters.transactions_received(), 2);

    sim.slot(1);
    sim.slot(1);
    let after = sim.nodes[node].engine.stats(sim.now_ms);
    assert_eq!(after.head_height, 1);
    assert_eq!(after.pending_transactions, 0);
    assert_eq!(after.node_counters.blocks_produced, 1);
    assert_eq!(after.node_counters.blocks_imported, 1);
    assert_eq!(after.node_counters.transactions_included, 1);
    assert_eq!(after.node_counters.reorgs, 0);
    assert_eq!(before.node_counters.transactions_included, 0);
}

#[test]
fn stats_at_slot_boundary_do_not_skip_production() {
    use crate::runner::{LocalCommand, NodeChannels, Platform, run};
    use core::cell::Cell;
    use core::task::{Context, Waker};

    struct Clock(Cell<u64>);
    impl Platform for &Clock {
        fn now_ms(&self) -> u64 {
            self.0.get()
        }

        async fn sleep_ms(&self, duration_ms: u64) {
            let deadline = self.now_ms() + duration_ms;
            core::future::poll_fn(|_| {
                if self.now_ms() >= deadline {
                    core::task::Poll::Ready(())
                } else {
                    core::task::Poll::Pending
                }
            })
            .await
        }
    }

    let genesis = Genesis::development();
    let clock = Clock(Cell::new(genesis.params.slot_start_ms(0)));
    let engine = NodeEngine::new(
        &genesis,
        Box::new(MemoryStore::new()),
        Box::new(dev_validator()),
        producing(),
    )
    .unwrap();
    let (_events, network_events) = async_channel::unbounded();
    let (network_commands, _commands) = async_channel::unbounded();
    let (local, local_commands) = async_channel::unbounded();
    let (notify, notifications) = async_channel::unbounded();
    let channels = NodeChannels {
        network_events,
        network_commands,
        local_commands,
        notifications: Some(notify),
    };
    let mut runner = core::pin::pin!(run(engine, &clock, channels));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(runner.as_mut().poll(&mut cx).is_pending());
    clock.0.set(genesis.params.slot_start_ms(1));
    let (reply, stats) = async_channel::bounded(1);
    local.try_send(LocalCommand::GetStats(reply)).unwrap();
    assert!(runner.as_mut().poll(&mut cx).is_pending());
    assert!(stats.try_recv().is_ok());
    assert!(
        core::iter::from_fn(|| notifications.try_recv().ok())
            .any(|n| matches!(n, Notification::BlockProduced { height: 1, .. }))
    );
}

#[test]
fn validator_produces_and_follower_follows() {
    let mut sim = Sim::new(Genesis::development());
    let validator = sim.add(dev_validator(), producing());
    let follower = sim.add(identity(2), NodeConfig::default());
    sim.connect(validator, follower);

    sim.slots(1..=5);

    assert_eq!(sim.height(validator), 5);
    assert_eq!(sim.height(follower), 5);
    assert_eq!(
        sim.nodes[follower].engine.stats(sim.now_ms).sync_target,
        Some(5)
    );
    assert_eq!(sim.head(validator), sim.head(follower));
    assert!(
        sim.nodes[validator]
            .notifications
            .iter()
            .any(|n| matches!(n, Notification::BlockProduced { height: 5, .. }))
    );
}

#[test]
fn ticking_twice_in_one_slot_produces_one_block() {
    let mut sim = Sim::new(Genesis::development());
    let validator = sim.add(dev_validator(), producing());
    sim.slot(1);
    sim.slot(1);
    sim.now_ms += 1;
    sim.input(validator, NodeInput::Tick);
    assert_eq!(sim.height(validator), 1);
}

#[test]
fn late_joiner_syncs_in_pages() {
    let mut sim = Sim::new(Genesis::development());
    let validator = sim.add(dev_validator(), producing());
    sim.slots(1..=23);

    let small_pages = NodeConfig {
        max_blocks_per_response: 4,
        ..NodeConfig::default()
    };
    let joiner = sim.add(identity(3), small_pages);
    sim.connect(validator, joiner);

    assert_eq!(sim.height(joiner), 23);
    assert_eq!(sim.head(joiner), sim.head(validator));
}

#[test]
fn pinned_joiner_syncs_from_pruned_peer_and_restarts() {
    let mut genesis = Genesis::development();
    genesis.params.finality_depth = 4;
    let mut sim = Sim::new(genesis);
    let source = sim.add(
        dev_validator(),
        NodeConfig {
            block_retention: Some(5),
            ..producing()
        },
    );
    sim.slots(1..=17);
    let chain = sim.nodes[source].engine.chain();
    assert_eq!(chain.earliest_height(), 12);
    let pin = chain.checkpoint_pin().unwrap();
    let config = NodeConfig {
        trusted_checkpoint: Some(pin),
        max_frame_len: 320,
        max_blocks_per_response: 1,
        ..NodeConfig::default()
    };
    let joiner = sim.add(identity(3), config.clone());
    sim.connect(source, joiner);
    assert_eq!(sim.head(joiner), sim.head(source));
    assert_eq!(sim.nodes[joiner].engine.chain().earliest_height(), 12);
    assert_eq!(
        sim.nodes[joiner].engine.chain().head_state().state_root(),
        sim.nodes[source].engine.chain().head().state_root
    );
    sim.slots(18..=23);
    sim.disconnect(source, joiner);
    let store = sim.nodes.remove(joiner).engine.into_store();
    let restarted = sim.add_with_store(identity(3), config, store);
    assert_eq!(sim.head(restarted), sim.head(source));
    let store = sim.nodes.remove(restarted).engine.into_store();
    assert!(matches!(
        NodeEngine::new(
            &sim.genesis,
            store,
            Box::new(identity(3)),
            NodeConfig {
                trusted_checkpoint: Some([0; 32]),
                ..NodeConfig::default()
            }
        ),
        Err(crate::chain::ChainError::CheckpointMismatch)
    ));
}

#[test]
fn unavailable_pin_never_falls_back_to_announcements_or_production() {
    let mut sim = Sim::new(Genesis::development());
    let source = sim.add(dev_validator(), producing());
    let joiner = sim.add(
        identity(3),
        NodeConfig {
            trusted_checkpoint: Some([1; 32]),
            ..NodeConfig::default()
        },
    );
    sim.connect(source, joiner);
    sim.slots(1..=3);
    assert_eq!(sim.height(joiner), 0);
    let mut isolated = Sim::new(Genesis::development());
    let validator = isolated.add(
        dev_validator(),
        NodeConfig {
            trusted_checkpoint: Some([1; 32]),
            ..producing()
        },
    );
    isolated.slot(1);
    assert_eq!(isolated.height(validator), 0);
}

#[test]
fn checkpoint_rejects_corruption_and_wrong_genesis_before_install() {
    use crate::chain::{Chain, ChainConfig};
    let mut genesis = Genesis::development();
    genesis.params.finality_depth = 1;
    let mut sim = Sim::new(genesis.clone());
    let source = sim.add(dev_validator(), producing());
    sim.slots(1..=2);
    let chain = sim.nodes[source].engine.chain();
    let pin = chain.checkpoint_pin().unwrap();
    let (total, mut bytes) = chain
        .checkpoint_chunk(pin, 0, 65536, 65536)
        .unwrap()
        .unwrap();
    assert_eq!(bytes.len(), total as usize);
    let open = |g: &Genesis| {
        Chain::open(
            g,
            Box::new(MemoryStore::new()),
            ChainConfig {
                snapshot_interval: 1,
                block_retention: None,
            },
        )
        .unwrap()
    };
    let mut target = open(&genesis);
    genesis.params.chain_id += 1;
    assert_eq!(
        open(&genesis).install_checkpoint(pin, &bytes).unwrap(),
        None
    );
    *bytes.last_mut().unwrap() ^= 1;
    assert_eq!(target.install_checkpoint(pin, &bytes).unwrap(), None);
    assert_eq!(target.head().height, 0);
    assert_eq!(target.canonical_hash(1).unwrap(), None);
}

#[test]
fn checkpoint_resumes_at_the_same_offset_after_timeout_and_bounds_total() {
    let mut sim = Sim::new(Genesis::development());
    let source = sim.add(dev_validator(), producing());
    let peer = sim.nodes[source].peer;
    let info = sim.info(source, PeerRole::Node);
    let status = sim.nodes[source].engine.status();
    let joiner = sim.add(
        identity(3),
        NodeConfig {
            trusted_checkpoint: Some([7; 32]),
            max_frame_len: 320,
            max_checkpoint_bytes: 512,
            request_timeout_ms: 100,
            discovery_interval_ms: None,
            ..NodeConfig::default()
        },
    );
    let engine = &mut sim.nodes[joiner].engine;
    let request = |actions: Vec<NodeAction>| {
        actions
            .into_iter()
            .find_map(|a| match a {
                NodeAction::Network(NetworkCommand::Request { id, request, .. }) => {
                    Some((id, request))
                }
                _ => None,
            })
            .unwrap()
    };
    let reply = |id, response| NodeInput::Network(NetworkEvent::Response { peer, id, response });
    let (id, _) = request(engine.step(0, NodeInput::Network(NetworkEvent::PeerConnected { info })));
    let (id, _) = request(engine.step(0, reply(id, Response::Status(status))));
    let (_, chunk) = request(engine.step(
        0,
        reply(
            id,
            Response::Checkpoint {
                total: 512,
                bytes: vec![0; 256],
            },
        ),
    ));
    assert!(matches!(chunk, Request::Checkpoint { offset: 256, .. }));
    let (id, retry) = request(engine.step(100, NodeInput::Tick));
    assert_eq!(retry, chunk);
    let actions = engine.step(
        100,
        reply(
            id,
            Response::Checkpoint {
                total: u32::MAX,
                bytes: vec![0; 256],
            },
        ),
    );
    assert!(actions.is_empty());
    assert_eq!(engine.next_wake_ms(100), Some(200));
    let (_, restarted) = request(engine.step(200, NodeInput::Tick));
    assert!(matches!(restarted, Request::Checkpoint { offset: 0, .. }));
}

#[test]
fn checkpoint_survives_lost_status_and_reports_installed_head() {
    let mut genesis = Genesis::development();
    genesis.params.finality_depth = 1;
    let mut sim = Sim::new(genesis);
    let source = sim.add(dev_validator(), producing());
    sim.slots(1..=2);
    let info = sim.info(source, PeerRole::Node);
    let peer = info.peer;
    let chain = sim.nodes[source].engine.chain();
    let pin = chain.checkpoint_pin().unwrap();
    let hash = chain.finalized().hash();
    let (total, bytes) = chain
        .checkpoint_chunk(pin, 0, 65536, 65536)
        .unwrap()
        .unwrap();
    let joiner = sim.add(
        identity(3),
        NodeConfig {
            trusted_checkpoint: Some(pin),
            request_timeout_ms: 100,
            discovery_interval_ms: None,
            ..NodeConfig::default()
        },
    );
    let engine = &mut sim.nodes[joiner].engine;
    engine.step(0, NodeInput::Network(NetworkEvent::PeerConnected { info }));
    let id = engine
        .step(100, NodeInput::Tick)
        .into_iter()
        .find_map(|a| match a {
            NodeAction::Network(NetworkCommand::Request {
                id,
                request: Request::Checkpoint { offset: 0, .. },
                ..
            }) => Some(id),
            _ => None,
        })
        .unwrap();
    let actions = engine.step(
        101,
        NodeInput::Network(NetworkEvent::Response {
            peer,
            id,
            response: Response::Checkpoint { total, bytes },
        }),
    );
    assert!(actions.iter().any(
        |a| matches!(a, NodeAction::Notify(Notification::HeadChanged {
        height: 1, slot: 1, hash: h, transactions: 0, reverted: 0
    }) if *h == hash)
    ));
    assert!(actions.iter().any(|a| matches!(
        a,
        NodeAction::Network(NetworkCommand::Request {
            request: Request::Status,
            ..
        })
    )));
}

#[test]
fn checkpoint_install_recovers_before_anchor_publication() {
    use crate::chain::{Chain, ChainConfig};
    use crate::store::{Column, StoreError};

    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicUsize, Ordering};

    struct Interrupted(MemoryStore, bool, Arc<AtomicUsize>);
    impl KeyValueStore for Interrupted {
        fn get(&self, column: Column, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
            if column == Column::Snapshots {
                self.2.fetch_add(1, Ordering::Relaxed);
            }
            self.0.get(column, key)
        }

        fn put(&mut self, column: Column, key: &[u8], bytes: &[u8]) -> Result<(), StoreError> {
            if !self.1 && column == Column::Canonical && key == 1u64.to_be_bytes() {
                self.1 = true;
                return Err(StoreError::Backend);
            }
            self.0.put(column, key, bytes)
        }

        fn delete(&mut self, column: Column, key: &[u8]) -> Result<(), StoreError> {
            self.0.delete(column, key)
        }
    }

    let mut genesis = Genesis::development();
    genesis.params.finality_depth = 1;
    let mut sim = Sim::new(genesis.clone());
    let source = sim.add(dev_validator(), producing());
    sim.slots(1..=2);
    let chain = sim.nodes[source].engine.chain();
    let pin = chain.checkpoint_pin().unwrap();
    let (_, bytes) = chain
        .checkpoint_chunk(pin, 0, 65536, 65536)
        .unwrap()
        .unwrap();
    let config = ChainConfig {
        snapshot_interval: 1,
        block_retention: None,
    };
    let reads = Arc::new(AtomicUsize::new(0));
    let mut target = Chain::open(
        &genesis,
        Box::new(Interrupted(MemoryStore::new(), false, reads.clone())),
        config,
    )
    .unwrap();
    assert_eq!(
        target.install_checkpoint(pin, &bytes),
        Err(StoreError::Backend)
    );
    assert_eq!(target.head().height, 0);
    let reopened = Chain::open(&genesis, target.into_store(), config).unwrap();
    assert_eq!(reopened.head_hash(), chain.finalized().hash());
    assert_eq!(reopened.checkpoint_pin(), Some(pin));
    assert_eq!(
        reopened.canonical_hash(1).unwrap(),
        Some(reopened.head_hash())
    );
    let mut store = reopened.into_store();
    store
        .delete(Column::Canonical, &1u64.to_be_bytes())
        .unwrap();
    let repaired = Chain::open(&genesis, store, config).unwrap();
    reads.store(0, Ordering::Relaxed);
    assert_eq!(
        repaired.canonical_hash(1).unwrap(),
        Some(repaired.head_hash())
    );
    assert_eq!(
        repaired
            .checkpoint_chunk(pin, 0, 32, 65536)
            .unwrap()
            .unwrap()
            .1,
        bytes[..32]
    );
    assert_eq!(
        repaired
            .checkpoint_chunk(pin, 32, 65536, 65536)
            .unwrap()
            .unwrap()
            .1,
        bytes[32..]
    );
    assert_eq!(reads.load(Ordering::Relaxed), 1);
}

#[test]
fn blocks_relay_across_a_middle_node() {
    // validator -- relay -- edge: the edge never talks to the validator.
    let mut sim = Sim::new(Genesis::development());
    let validator = sim.add(dev_validator(), producing());
    let relay = sim.add(identity(4), NodeConfig::default());
    let edge = sim.add(identity(5), NodeConfig::default());
    sim.connect(validator, relay);
    sim.connect(relay, edge);

    sim.slots(1..=3);
    assert_eq!(sim.height(edge), 3);

    // A transaction submitted at the edge reaches the validator and is
    // included in the next block.
    let genesis = sim.genesis.clone();
    let tx = transfer(&genesis, &dev_validator(), &identity(9), 250, 0, 3);
    sim.input(edge, NodeInput::SubmitTransaction(tx));
    assert_eq!(sim.nodes[validator].engine.mempool().len(), 1);

    sim.slot(4);
    for node in [validator, relay, edge] {
        let engine = &sim.nodes[node].engine;
        assert_eq!(engine.account(&identity(9).verifying_key()).balance, 250);
        assert!(engine.mempool().is_empty());
    }
}

#[test]
fn production_splits_transactions_across_sendable_frames() {
    let mut sim = Sim::new(Genesis::development());
    let validator = sim.add(
        dev_validator(),
        NodeConfig {
            max_frame_len: 480,
            ..producing()
        },
    );
    for nonce in 0..2 {
        let tx = transfer(&sim.genesis, &dev_validator(), &identity(9), 250, nonce, 3);
        sim.input(validator, NodeInput::SubmitTransaction(tx));
    }
    for slot in 1..=2 {
        sim.slot(slot);
        let engine = &sim.nodes[validator].engine;
        let block = engine.chain().block(&sim.head(validator)).unwrap().unwrap();
        assert_eq!(block.transactions.len(), 1);
        assert!(borax_network::framing::encode(&Request::AnnounceBlock(block), 480).is_ok());
        assert_eq!(engine.mempool().len(), 2 - slot as usize);
    }
}

#[test]
fn clients_can_query_and_submit() {
    let mut sim = Sim::new(Genesis::development());
    let node = sim.add(dev_validator(), producing());
    sim.slot(1);

    let genesis = sim.genesis.clone();
    let wallet = identity(20);
    let validator = dev_validator();

    let Response::Status(status) = sim.ask(node, &wallet, Request::Status) else {
        panic!("expected status");
    };
    assert_eq!(status.head_height, 1);
    assert_eq!(status.genesis_hash, genesis.block().hash());

    let tx = transfer(&genesis, &validator, &wallet, 500, 0, 1);
    let id = tx.id();
    assert_eq!(
        sim.ask(node, &wallet, Request::SubmitTransaction(tx.clone())),
        Response::TransactionAccepted(id)
    );
    assert_eq!(
        sim.ask(node, &wallet, Request::SubmitTransaction(tx)),
        Response::TransactionRejected(RejectReason::Duplicate)
    );

    // The pool counts towards the nonce a wallet should use next.
    let Response::Account(info) = sim.ask(
        node,
        &wallet,
        Request::Account {
            key: validator.verifying_key(),
        },
    ) else {
        panic!("expected account");
    };
    assert_eq!((info.nonce, info.pending_nonce), (0, 1));

    let broke = transfer(&genesis, &wallet, &validator, 1, 0, 0);
    assert_eq!(
        sim.ask(node, &wallet, Request::SubmitTransaction(broke)),
        Response::TransactionRejected(RejectReason::InsufficientBalance)
    );

    sim.slot(2);
    let Response::Account(info) = sim.ask(
        node,
        &wallet,
        Request::Account {
            key: wallet.verifying_key(),
        },
    ) else {
        panic!("expected account");
    };
    assert_eq!(info.balance, 500);
}

#[test]
fn node_restarts_from_its_store() {
    let mut sim = Sim::new(Genesis::development());
    let validator = sim.add(dev_validator(), producing());
    // Past the finality depth of 32, so a snapshot anchor has been written.
    sim.slots(1..=70);
    let head = sim.head(validator);
    let root = sim.nodes[validator].engine.chain().head().state_root;

    let node = sim.nodes.remove(validator);
    let store = node.engine.into_store();
    let restarted = sim.add_with_store(dev_validator(), producing(), store);

    assert_eq!(sim.height(restarted), 70);
    assert_eq!(sim.head(restarted), head);
    assert_eq!(
        sim.nodes[restarted]
            .engine
            .chain()
            .head_state()
            .state_root(),
        root
    );

    // The restarted validator must not propose a second block for slot 70.
    sim.slot(70);
    assert_eq!(sim.height(restarted), 70);
    sim.slot(71);
    assert_eq!(sim.height(restarted), 71);
}

#[test]
fn store_rejects_a_different_genesis() {
    let mut sim = Sim::new(Genesis::development());
    let node = sim.add(dev_validator(), producing());
    let store = sim.nodes.remove(node).engine.into_store();

    let mut other = Genesis::development();
    other.params.chain_id += 1;
    let result = NodeEngine::new(
        &other,
        store,
        Box::new(dev_validator()),
        NodeConfig::default(),
    );
    assert!(matches!(
        result,
        Err(crate::chain::ChainError::GenesisMismatch)
    ));
}

#[test]
fn memory_and_storage_stay_bounded_with_retention() {
    let mut genesis = Genesis::development();
    genesis.params.finality_depth = 4;
    let mut sim = Sim::new(genesis);
    let config = NodeConfig {
        produce_blocks: true,
        block_retention: Some(8),
        ..NodeConfig::default()
    };
    let validator = sim.add(dev_validator(), config.clone());
    sim.slots(1..=60);

    let chain = sim.nodes[validator].engine.chain();
    assert_eq!(chain.finalized().height, 56);
    assert_eq!(
        chain.tree_len(),
        5,
        "only the unfinalized window is in memory"
    );
    assert!(chain.earliest_height() >= 48);
    assert!(
        chain
            .canonical_blocks(1, 5, 16, usize::MAX)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        chain
            .canonical_blocks(57, 60, 16, usize::MAX)
            .unwrap()
            .len(),
        4
    );

    // The pruned node still restarts.
    let head = sim.head(validator);
    let store = sim.nodes.remove(validator).engine.into_store();
    let restarted = sim.add_with_store(dev_validator(), config, store);
    assert_eq!(sim.head(restarted), head);
}

#[test]
fn stored_block_count_is_bounded() {
    let mut genesis = Genesis::development();
    genesis.params.finality_depth = 4;
    let config = NodeConfig {
        produce_blocks: true,
        block_retention: Some(8),
        ..NodeConfig::default()
    };
    let mut engine = NodeEngine::new(
        &genesis,
        Box::new(MemoryStore::new()),
        Box::new(dev_validator()),
        config,
    )
    .unwrap();
    for slot in 1..=200u64 {
        engine.step(genesis.params.slot_start_ms(slot), NodeInput::Tick);
    }
    assert_eq!(engine.status().head_height, 200);

    // Count what is left by probing the canonical index.
    let chain = engine.chain();
    let kept = (0..=200u64)
        .filter(|height| chain.canonical_hash(*height).unwrap().is_some())
        .count();
    assert!(kept <= 14, "kept {kept} canonical blocks");
}

#[test]
fn partition_after_finalization_preserves_the_shared_prefix() {
    let (a, b) = (identity(31), identity(32));
    let mut genesis = two_validator_genesis(&a, &b);
    genesis.params.finality_depth = 16;
    let mut sim = Sim::new(genesis);
    let left = sim.add(a, producing());
    let right = sim.add(b, producing());
    sim.connect(left, right);
    sim.slots(1..=20);
    assert_eq!(sim.head(left), sim.head(right));
    let shared = sim.head(left);
    assert!(sim.nodes[left].engine.stats(sim.now_ms).finalized_height > 0);
    sim.disconnect(left, right);
    sim.slots(21..=32);
    assert_ne!(sim.head(left), sim.head(right));
    sim.connect(left, right);
    sim.slots(33..=52);
    assert_eq!(sim.head(left), sim.head(right));
    assert!(sim.nodes[left].engine.stats(sim.now_ms).finalized_height > 20);
    for index in [left, right] {
        let chain = sim.nodes[index].engine.chain();
        assert_eq!(chain.canonical_hash(20).unwrap(), Some(shared));
    }
}

#[test]
fn partitioned_validators_converge_after_reconnecting() {
    let (a, b) = (identity(31), identity(32));
    let mut sim = Sim::new(two_validator_genesis(&a, &b));
    let node_a = sim.add(a, producing());
    let node_b = sim.add(b, producing());

    // Apart, each extends its own chain in the slots it owns.
    sim.slots(1..=12);
    assert!(sim.height(node_a) > 0 && sim.height(node_b) > 0);
    assert_ne!(sim.head(node_a), sim.head(node_b));

    sim.connect(node_a, node_b);
    sim.slots(13..=20);

    assert_eq!(sim.head(node_a), sim.head(node_b));
    assert!(
        sim.nodes[node_a]
            .notifications
            .iter()
            .chain(&sim.nodes[node_b].notifications)
            .any(|n| matches!(n, Notification::HeadChanged { reverted, .. } if *reverted > 0))
    );
}

#[test]
fn reverted_transactions_return_to_the_pool() {
    let (a, b) = (identity(31), identity(32));
    let genesis = two_validator_genesis(&a, &b);
    let mut sim = Sim::new(genesis.clone());
    let node_a = sim.add(a.clone(), producing());
    let node_b = sim.add(b.clone(), producing());

    // Each side has a transaction the other has never seen, and includes
    // it in its own first block.
    let receiver = [identity(40), identity(41)];
    let tx_a = transfer(&genesis, &a, &receiver[0], 100, 0, 1);
    let tx_b = transfer(&genesis, &b, &receiver[1], 100, 0, 1);
    let ids = [tx_a.id(), tx_b.id()];
    sim.input(node_a, NodeInput::SubmitTransaction(tx_a));
    sim.input(node_b, NodeInput::SubmitTransaction(tx_b));

    // Run apart until both have a block and one chain is strictly longer.
    let mut slot = 0;
    while sim.height(node_a).min(sim.height(node_b)) == 0
        || sim.height(node_a) == sim.height(node_b)
    {
        slot += 1;
        sim.slot(slot);
        assert!(slot < 500, "validators never diverged as needed");
    }
    let loser = if sim.height(node_a) < sim.height(node_b) {
        0
    } else {
        1
    };
    let nodes = [node_a, node_b];
    let balance = |sim: &Sim| {
        sim.nodes[nodes[loser]]
            .engine
            .account(&receiver[loser].verifying_key())
            .balance
    };
    assert_eq!(balance(&sim), 100);

    // Reconnecting within the same slot makes the shorter side reorganise.
    sim.connect(node_a, node_b);
    assert_eq!(sim.head(node_a), sim.head(node_b));

    // The replaced block's transaction is undone and pending again.
    assert_eq!(balance(&sim), 0);
    assert!(
        sim.nodes[nodes[loser]]
            .engine
            .mempool()
            .contains(&ids[loser])
    );

    // It is then included on the shared chain.
    let mut next = slot;
    while balance(&sim) != 100 {
        next += 1;
        sim.slot(next);
        assert!(next < slot + 200, "transaction was never included again");
    }
}

#[test]
fn equivocation_is_detected_and_slashed() {
    let (a, b) = (identity(31), identity(32));
    let genesis = two_validator_genesis(&a, &b);
    let mut sim = Sim::new(genesis.clone());
    // A is driven by hand; B is a real node that watches.
    let node_b = sim.add(b.clone(), producing());

    let parent = genesis.block();
    let state = genesis.state();
    let build = |slot: u64, transactions: Vec<Transaction>| -> Option<Block> {
        build_block(
            &genesis.params,
            &parent.header,
            &state,
            slot,
            transactions,
            &a,
        )
        .ok()
        .map(|built| built.block)
    };

    // Find a slot A owns and sign two different blocks for it.
    let slot = (1..200)
        .find(|slot| build(*slot, vec![]).is_some())
        .unwrap();
    let first = build(slot, vec![]).unwrap();
    let second = build(slot, vec![transfer(&genesis, &a, &b, 1, 0, 0)]).unwrap();
    assert_ne!(first.hash(), second.hash());

    sim.now_ms = genesis.params.slot_start_ms(slot);
    let reporter = identity(50);
    for block in [first, second] {
        assert_eq!(
            sim.ask(node_b, &reporter, Request::AnnounceBlock(block)),
            Response::Ack
        );
    }

    assert!(
        sim.nodes[node_b]
            .notifications
            .iter()
            .any(|n| matches!(n, Notification::EquivocationDetected { slot: s, .. } if *s == slot))
    );
    assert_eq!(
        sim.nodes[node_b].engine.mempool().len(),
        1,
        "the slash transaction"
    );

    // B includes the slash in its next block.
    let mut next = slot;
    while sim.nodes[node_b].engine.account(&a.verifying_key()).stake != 0 {
        next += 1;
        sim.slot(next);
        assert!(next < slot + 200, "slash was never included");
    }
    let state = sim.nodes[node_b].engine.chain().head_state();
    assert_eq!(state.stake(&b.verifying_key()), 50_000);
}

#[test]
fn peer_sending_an_invalid_block_is_dropped() {
    let mut sim = Sim::new(Genesis::development());
    let honest = sim.add(identity(2), NodeConfig::default());
    let attacker = sim.add(identity(3), NodeConfig::default());
    sim.connect(honest, attacker);

    // A block for slot 1 signed by someone who is not the validator.
    let genesis = sim.genesis.clone();
    // Not 0x42, which is the development validator key.
    let stranger = identity(7);
    let mut header = build_block(
        &genesis.params,
        &genesis.block().header,
        &genesis.state(),
        1,
        vec![],
        &dev_validator(),
    )
    .unwrap()
    .block
    .header;
    header.validator = stranger.verifying_key();
    let forged = Block::sign(header, vec![], &stranger).unwrap();

    sim.now_ms = genesis.params.slot_start_ms(1);
    let attacker_peer = sim.nodes[attacker].peer;
    sim.input(
        honest,
        NodeInput::Network(NetworkEvent::Request {
            peer: attacker_peer,
            id: 1,
            request: Request::AnnounceBlock(forged),
        }),
    );

    assert!(sim.disconnects.contains(&(honest, attacker_peer)));
    assert!(sim.nodes[honest].notifications.iter().any(|n| matches!(
        n,
        Notification::PeerDropped {
            reason: DropReason::InvalidBlock(_),
            ..
        }
    )));
    assert_eq!(sim.height(honest), 0);
    assert_eq!(sim.nodes[honest].engine.peer_count(), 0);
}

#[test]
fn blocks_from_the_future_are_ignored() {
    let mut sim = Sim::new(Genesis::development());
    let node = sim.add(identity(2), NodeConfig::default());
    let genesis = sim.genesis.clone();
    let block = build_block(
        &genesis.params,
        &genesis.block().header,
        &genesis.state(),
        10,
        vec![],
        &dev_validator(),
    )
    .unwrap()
    .block;

    sim.now_ms = genesis.params.slot_start_ms(3);
    sim.ask(node, &identity(9), Request::AnnounceBlock(block.clone()));
    assert_eq!(sim.height(node), 0);

    // One slot early is tolerated.
    sim.now_ms = genesis.params.slot_start_ms(9);
    sim.ask(node, &identity(9), Request::AnnounceBlock(block));
    assert_eq!(sim.height(node), 1);
}

#[test]
fn wake_time_follows_slots_and_request_deadlines() {
    let genesis = Genesis::development();
    let engine = NodeEngine::new(
        &genesis,
        Box::new(MemoryStore::new()),
        Box::new(dev_validator()),
        producing(),
    )
    .unwrap();
    assert_eq!(engine.next_wake_ms(12_000), Some(15_000));

    let mut follower = NodeEngine::new(
        &genesis,
        Box::new(MemoryStore::new()),
        Box::new(identity(2)),
        NodeConfig::default(),
    )
    .unwrap();
    assert_eq!(follower.next_wake_ms(12_000), None);

    // Connecting to a peer sends a status request, which has a deadline.
    let peer = identity(3);
    follower.step(
        12_000,
        NodeInput::Network(NetworkEvent::PeerConnected {
            info: PeerInfo {
                peer: peer.peer_id(),
                public_key: peer.verifying_key(),
                role: PeerRole::Node,
                max_frame_len: 1024,
                max_blocks_per_response: 4,
            },
        }),
    );
    assert_eq!(follower.next_wake_ms(12_000), Some(27_000));
    follower.step(27_000, NodeInput::Tick);
    // With a peer connected, the next thing due is the discovery round,
    // one interval after the first step.
    assert_eq!(follower.next_wake_ms(27_000), Some(42_000));
}

#[test]
fn failed_block_download_uses_another_peer_and_retries_after_cooldown() {
    for timeout in [true, false] {
        let mut sim = Sim::new(Genesis::development());
        let a = sim.add(identity(1), NodeConfig::default());
        let b = sim.add(identity(2), NodeConfig::default());
        let follower = sim.add(
            identity(3),
            NodeConfig {
                request_timeout_ms: 100,
                discovery_interval_ms: None,
                ..NodeConfig::default()
            },
        );
        let first = sim.info(a, PeerRole::Node);
        let second = sim.info(b, PeerRole::Node);
        let mut status = sim.nodes[a].engine.status();
        let engine = &mut sim.nodes[follower].engine;
        let request = |actions: Vec<NodeAction>| {
            actions.into_iter().find_map(|a| match a {
                NodeAction::Network(NetworkCommand::Request { peer, id, request }) => {
                    Some((peer, id, request))
                }
                _ => None,
            })
        };
        let mut advertise = |info: PeerInfo, height| {
            let (peer, id, _) =
                request(engine.step(0, NodeInput::Network(NetworkEvent::PeerConnected { info })))
                    .unwrap();
            status.head_height = height;
            request(engine.step(
                0,
                NodeInput::Network(NetworkEvent::Response {
                    peer,
                    id,
                    response: Response::Status(status.clone()),
                }),
            ))
        };
        let (peer, id, _) = advertise(first, 100).unwrap();
        let backup = second.peer;
        assert!(advertise(second, 10).is_none());
        let now = if timeout { 100 } else { 1 };
        let event = if timeout {
            NodeInput::Tick
        } else {
            NodeInput::Network(NetworkEvent::RequestFailed { peer, id })
        };
        let (next, id, page) = request(engine.step(now, event)).unwrap();
        assert_eq!(next, backup);
        assert!(matches!(page, Request::Blocks { from_height: 1, .. }));
        assert_eq!(engine.peer_score(&peer), Some(-2));
        assert!(
            request(engine.step(
                now + 1,
                NodeInput::Network(NetworkEvent::RequestFailed { peer: backup, id })
            ))
            .is_none()
        );
        assert_eq!(engine.next_wake_ms(now + 1), Some(now + 100));
        assert_eq!(
            request(engine.step(now + 100, NodeInput::Tick)).unwrap().0,
            peer
        );
    }
}

#[test]
fn request_windows_reset_and_temporary_bans_expire() {
    let mut sim = Sim::new(Genesis::development());
    let a = sim.add(identity(1), NodeConfig::default());
    let b = sim.add(identity(2), NodeConfig::default());
    let follower = sim.add(
        identity(3),
        NodeConfig {
            max_connections: 1,
            requests_per_second: 1,
            ban_duration_ms: 5000,
            ..NodeConfig::default()
        },
    );
    let first = sim.info(a, PeerRole::Client);
    let second = sim.info(b, PeerRole::Client);
    let peer = first.peer;
    let engine = &mut sim.nodes[follower].engine;
    let connect = |info| NodeInput::Network(NetworkEvent::PeerConnected { info });
    let ask = || {
        NodeInput::Network(NetworkEvent::Request {
            peer,
            id: 1,
            request: Request::Status,
        })
    };
    engine.step(0, connect(first.clone()));
    assert!(matches!(
        engine.step(0, connect(second)).as_slice(),
        [NodeAction::Network(NetworkCommand::Disconnect { .. })]
    ));
    engine.step(0, ask());
    engine.step(1000, ask());
    engine.step(
        1000,
        NodeInput::Network(NetworkEvent::PeerDisconnected { peer }),
    );
    engine.step(1000, connect(first.clone()));
    assert_eq!(engine.peer_count(), 1);
    engine.step(1001, ask());
    assert_eq!(engine.peer_count(), 0);
    engine.step(6000, connect(first.clone()));
    assert_eq!(engine.peer_count(), 0);
    engine.step(6001, connect(first));
    assert_eq!(engine.peer_count(), 1);
}

#[test]
fn restored_peer_is_dialled_without_a_bootstrap_connection() {
    let mut sim = Sim::new(Genesis::development());
    let source = sim.add(identity(1), NodeConfig::default());
    let follower = sim.add(identity(2), NodeConfig::default());
    sim.listen(source);
    sim.connect(source, follower);
    sim.disconnect(source, follower);
    let store = sim.nodes.remove(follower).engine.into_store();
    let restarted = sim.add_with_store(identity(2), NodeConfig::default(), store);
    sim.input(restarted, NodeInput::Tick);
    assert!(sim.linked(source, restarted));
}

#[test]
fn nodes_find_each_other_through_a_common_peer() {
    let mut sim = Sim::new(Genesis::development());
    let hub = sim.add(identity(1), NodeConfig::default());
    let left = sim.add(identity(2), NodeConfig::default());
    let right = sim.add(identity(3), NodeConfig::default());
    for node in [hub, left, right] {
        sim.listen(node);
    }

    sim.connect(left, hub);
    assert!(!sim.linked(left, right));
    // On connecting, `right` asks the hub who it knows, learns of `left`
    // and dials it.
    sim.connect(right, hub);
    assert!(sim.linked(left, right));

    // `left` asks the hub again on its next round and so learns nothing
    // new, but it already has `right` first-hand.
    sim.advance(60_000);
    for node in [hub, left, right] {
        assert_eq!(sim.nodes[node].engine.known_peer_count(), 2);
        assert_eq!(sim.nodes[node].engine.peer_count(), 2);
    }
}

#[test]
fn a_node_without_an_address_is_not_advertised() {
    let mut sim = Sim::new(Genesis::development());
    let hub = sim.add(identity(1), NodeConfig::default());
    let hidden = sim.add(identity(2), NodeConfig::default());
    let other = sim.add(identity(3), NodeConfig::default());
    sim.listen(hub);
    sim.listen(other);

    sim.connect(hidden, hub);
    sim.connect(other, hub);
    sim.advance(60_000);

    // `hidden` can dial `other`, but nobody can dial `hidden`.
    assert!(sim.linked(hidden, other));
    assert!(sim.dials.iter().all(|(from, _)| *from == hidden));
    assert_eq!(sim.nodes[hub].engine.known_peer_count(), 1);
}

#[test]
fn a_node_that_went_away_is_dialled_a_few_times_and_forgotten() {
    let mut sim = Sim::new(Genesis::development());
    let hub = sim.add(identity(1), NodeConfig::default());
    let gone = sim.add(identity(2), NodeConfig::default());
    let late = sim.add(identity(3), NodeConfig::default());
    sim.listen(hub);
    sim.listen(gone);

    sim.connect(gone, hub);
    assert_eq!(sim.nodes[hub].engine.known_peer_count(), 1);
    sim.disconnect(gone, hub);
    sim.stopped.insert(gone);

    // The hub retries with growing gaps, then gives up.
    for _ in 0..40 {
        sim.advance(30_000);
    }
    let attempts = sim.dials.iter().filter(|(from, _)| *from == hub).count();
    assert_eq!(attempts, 4);
    assert_eq!(sim.nodes[hub].engine.known_peer_count(), 0);

    // A node that joins afterwards never hears of it.
    sim.connect(late, hub);
    sim.advance(30_000);
    assert_eq!(sim.nodes[late].engine.known_peer_count(), 1);
    assert!(sim.dials.iter().all(|(from, _)| *from == hub));
}

#[test]
fn discovery_stops_at_the_target_number_of_peers() {
    let mut sim = Sim::new(Genesis::development());
    let config = NodeConfig {
        target_peers: 1,
        ..NodeConfig::default()
    };
    let hub = sim.add(identity(1), NodeConfig::default());
    let left = sim.add(identity(2), NodeConfig::default());
    let content = sim.add(identity(3), config);
    for node in [hub, left, content] {
        sim.listen(node);
    }

    sim.connect(left, hub);
    sim.connect(content, hub);
    sim.advance(60_000);

    // It knows of `left` but already has the one peer it wants.
    assert_eq!(sim.nodes[content].engine.known_peer_count(), 2);
    assert!(sim.dials.iter().all(|(from, _)| *from != content));
}

#[test]
fn discovery_can_be_turned_off() {
    let mut sim = Sim::new(Genesis::development());
    let quiet = NodeConfig {
        discovery_interval_ms: None,
        ..NodeConfig::default()
    };
    let hub = sim.add(identity(1), quiet.clone());
    let left = sim.add(identity(2), quiet.clone());
    let right = sim.add(identity(3), quiet);
    for node in [hub, left, right] {
        sim.listen(node);
    }

    sim.connect(left, hub);
    sim.connect(right, hub);
    sim.advance(60_000);

    assert!(sim.dials.is_empty());
    assert!(!sim.linked(left, right));
    let response = sim.ask(hub, &identity(9), Request::Peers);
    assert_eq!(response, Response::Peers(Vec::new()));
}
