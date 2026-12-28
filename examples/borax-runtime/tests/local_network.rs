//! Real nodes, real sockets, one process.

use std::time::Duration;

use borax_core::crypto::{Identity, SoftwareIdentity};
use borax_core::genesis::Genesis;
use borax_core::models::transaction::{Transaction, TransactionData};
use borax_node::engine::Notification;
use borax_node::runner::LocalCommand;
use borax_runtime::genesis::single_validator;
use borax_runtime::keys::generate_identity;
use borax_runtime::node::{self, NodeOptions, RunningNode};

/// A chain with half-second slots, so the test does not take long.
fn fast_chain(validator: &SoftwareIdentity) -> Genesis {
    let mut genesis = single_validator(77, validator.verifying_key(), 1_000_000, 100_000);
    genesis.params.slot_duration_ms = 500;
    genesis
}

fn options(dir: &tempfile::TempDir, genesis: &Genesis, identity: SoftwareIdentity) -> NodeOptions {
    let mut options = NodeOptions::new(dir.path().to_path_buf(), genesis.clone(), identity);
    options.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    options
}

/// Waits for a notification that `matches` and returns it.
async fn wait_for(
    node: &RunningNode,
    what: &str,
    matches: impl Fn(&Notification) -> bool,
) -> Notification {
    let search = async {
        loop {
            let notification = node.notifications.recv().await.expect("node stopped");
            if matches(&notification) {
                return notification;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(30), search)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

#[tokio::test]
async fn fresh_database_bootstraps_over_libp2p_without_full_history() {
    use borax_node::config::NodeConfig;
    use borax_node::engine::{NodeEngine, NodeInput};
    use borax_runtime::store::SledStore;

    let key = generate_identity();
    let mut genesis = fast_chain(&key);
    genesis.params.genesis_time_ms -= 10_000;
    genesis.params.finality_depth = 2;
    let source_dir = tempfile::tempdir().unwrap();
    // Seed a stationary pruned source so the anchor cannot rotate mid-test.
    let mut seed = NodeEngine::new(
        &genesis,
        Box::new(SledStore::open(&source_dir.path().join("db")).unwrap()),
        Box::new(key),
        NodeConfig {
            produce_blocks: true,
            block_retention: Some(2),
            ..NodeConfig::default()
        },
    )
    .unwrap();
    for slot in 1..=8 {
        seed.step(genesis.params.slot_start_ms(slot), NodeInput::Tick);
    }
    assert_eq!(seed.status().earliest_height, 6);
    let pin = seed.chain().checkpoint_pin().unwrap();
    let expected = seed.status().head_hash;
    drop(seed);
    let source = node::start(options(&source_dir, &genesis, generate_identity()))
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut follower = options(&dir, &genesis, generate_identity());
    follower.node.trusted_checkpoint = Some(pin);
    follower.node.max_frame_len = 384;
    follower.peers = source.listen_addrs.clone();
    let follower = node::start(follower).await.unwrap();
    wait_for(
        &follower,
        "checkpoint and subsequent blocks",
        |n| matches!(n, Notification::HeadChanged { hash, .. } if *hash == expected),
    )
    .await;
    follower.shutdown().await.unwrap();
    source.shutdown().await.unwrap();
}

#[tokio::test]
async fn followers_sync_and_a_transaction_is_included() {
    let validator_key = generate_identity();
    let genesis = fast_chain(&validator_key);
    let spender = SoftwareIdentity::from_bytes(&validator_key.secret_bytes()).unwrap();

    let validator_dir = tempfile::tempdir().unwrap();
    let mut validator_options = options(&validator_dir, &genesis, validator_key);
    validator_options.node.produce_blocks = true;
    #[cfg(feature = "iroh")]
    {
        validator_options.iroh = Some(node::IrohOptions {
            peers: Vec::new(),
            direct_only: true,
            port: None,
            advertise: Vec::new(),
        });
    }
    let validator = node::start(validator_options).await.unwrap();

    // Let the chain grow before anyone joins, so there is something to sync.
    wait_for(
        &validator,
        "the validator to produce blocks",
        |n| matches!(n, Notification::BlockProduced { height, .. } if *height >= 3),
    )
    .await;

    // A follower over libp2p.
    let follower_dir = tempfile::tempdir().unwrap();
    let mut follower_options = options(&follower_dir, &genesis, generate_identity());
    follower_options.peers = validator.listen_addrs.clone();
    let follower = node::start(follower_options).await.unwrap();

    // A follower that only speaks iroh.
    #[cfg(feature = "iroh")]
    let roaming_dir = tempfile::tempdir().unwrap();
    #[cfg(feature = "iroh")]
    let roaming = {
        let mut roaming_options = options(&roaming_dir, &genesis, generate_identity());
        roaming_options.listen = Vec::new();
        roaming_options.iroh = Some(node::IrohOptions {
            peers: vec![validator.iroh_addr.clone().unwrap().into()],
            direct_only: true,
            port: None,
            advertise: Vec::new(),
        });
        node::start(roaming_options).await.unwrap()
    };

    // A transfer submitted at the libp2p follower reaches the validator and
    // comes back in a block to everyone.
    let receiver = generate_identity();
    let transfer = Transaction::sign(
        &spender,
        genesis.params.chain_id,
        TransactionData::Transfer {
            receiver: receiver.verifying_key(),
            amount: 1234,
        },
        0,
        5,
    )
    .unwrap();
    wait_for(
        &follower,
        "the follower to catch up",
        |n| matches!(n, Notification::HeadChanged { height, .. } if *height >= 3),
    )
    .await;
    follower
        .commands
        .send(LocalCommand::SubmitTransaction(transfer))
        .await
        .unwrap();

    let included = |n: &Notification| matches!(n, Notification::HeadChanged { transactions, .. } if *transactions == 1);
    wait_for(
        &follower,
        "the transfer in a block at the follower",
        included,
    )
    .await;
    #[cfg(feature = "iroh")]
    wait_for(
        &roaming,
        "the transfer in a block at the iroh follower",
        included,
    )
    .await;

    let stats = tokio::time::timeout(Duration::from_secs(5), follower.stats())
        .await
        .expect("timed out waiting for follower stats")
        .unwrap();
    assert!(stats.head_height >= 3);
    assert_eq!(stats.pending_transactions, 0);
    assert_eq!(stats.node_counters.transactions_included, 1);
    assert_eq!(stats.node_counters.blocks_produced, 0);

    // A node that is stopped and started again picks up where it was.
    follower.shutdown().await.unwrap();
    let target = validator.stats().await.unwrap().head_height + 2;
    wait_for(
        &validator,
        "blocks produced during the outage",
        |n| matches!(n, Notification::BlockProduced { height, .. } if *height >= target),
    )
    .await;
    let mut restart_options = options(&follower_dir, &genesis, generate_identity());
    restart_options.peers = validator.listen_addrs.clone();
    let restarted = node::start(restart_options).await.unwrap();
    wait_for(
        &restarted,
        "the restarted follower to follow again",
        |n| matches!(n, Notification::HeadChanged { height, .. } if *height >= target),
    )
    .await;

    restarted.shutdown().await.unwrap();
    #[cfg(feature = "iroh")]
    roaming.shutdown().await.unwrap();
    validator.shutdown().await.unwrap();
}

#[tokio::test]
async fn followers_find_each_other_through_the_validator() {
    let validator_key = generate_identity();
    let genesis = fast_chain(&validator_key);

    let validator_dir = tempfile::tempdir().unwrap();
    let mut validator_options = options(&validator_dir, &genesis, validator_key);
    validator_options.node.produce_blocks = true;
    let validator = node::start(validator_options).await.unwrap();

    // Both followers are told about the validator and nobody else.
    let first_key = generate_identity();
    let first_peer = first_key.peer_id();
    let first_dir = tempfile::tempdir().unwrap();
    let mut first_options = options(&first_dir, &genesis, first_key);
    first_options.peers = validator.listen_addrs.clone();
    first_options.node.discovery_interval_ms = Some(500);
    let first = node::start(first_options).await.unwrap();

    let second_key = generate_identity();
    let second_peer = second_key.peer_id();
    let second_dir = tempfile::tempdir().unwrap();
    let mut second_options = options(&second_dir, &genesis, second_key);
    second_options.peers = validator.listen_addrs.clone();
    second_options.node.discovery_interval_ms = Some(500);
    let second = node::start(second_options).await.unwrap();

    wait_for(
        &first,
        "the first follower to meet the second",
        |n| matches!(n, Notification::PeerConnected { peer, .. } if *peer == second_peer),
    )
    .await;
    wait_for(
        &second,
        "the second follower to meet the first",
        |n| matches!(n, Notification::PeerConnected { peer, .. } if *peer == first_peer),
    )
    .await;

    second.shutdown().await.unwrap();
    first.shutdown().await.unwrap();
    validator.shutdown().await.unwrap();
}
