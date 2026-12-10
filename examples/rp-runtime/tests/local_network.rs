//! Real nodes, real sockets, one process.

use std::time::Duration;

use rp_runtime::genesis::single_validator;
use rp_runtime::keys::generate_identity;
use rp_runtime::node::{self, NodeOptions, RunningNode};
use rust_proof_core::crypto::{Identity, SoftwareIdentity};
use rust_proof_core::genesis::Genesis;
use rust_proof_core::models::transaction::{Transaction, TransactionData};
use rust_proof_node::config::NodeConfig;
use rust_proof_node::engine::Notification;
use rust_proof_node::runner::LocalCommand;

/// A chain with half-second slots, so the test does not take long.
fn fast_chain(validator: &SoftwareIdentity) -> Genesis {
    let mut genesis = single_validator(77, validator.verifying_key(), 1_000_000, 100_000);
    genesis.params.slot_duration_ms = 500;
    genesis
}

fn options(dir: &tempfile::TempDir, genesis: &Genesis, identity: SoftwareIdentity) -> NodeOptions {
    NodeOptions {
        data_dir: dir.path().to_path_buf(),
        genesis: genesis.clone(),
        identity,
        node: NodeConfig::default(),
        listen: vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()],
        peers: Vec::new(),
        #[cfg(feature = "iroh")]
        iroh: None,
    }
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
            peers: vec![validator.iroh_addr.clone().unwrap()],
            direct_only: true,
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

    // A node that is stopped and started again picks up where it was.
    follower.shutdown().await.unwrap();
    let mut restart_options = options(&follower_dir, &genesis, generate_identity());
    restart_options.peers = validator.listen_addrs.clone();
    let restarted = node::start(restart_options).await.unwrap();
    wait_for(
        &restarted,
        "the restarted follower to follow again",
        |n| matches!(n, Notification::HeadChanged { height, .. } if *height >= 5),
    )
    .await;

    restarted.shutdown().await.unwrap();
    #[cfg(feature = "iroh")]
    roaming.shutdown().await.unwrap();
    validator.shutdown().await.unwrap();
}
