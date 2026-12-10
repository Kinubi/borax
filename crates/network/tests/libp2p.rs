#![cfg(feature = "libp2p")]

mod common;

use std::time::Duration;

use common::{exercise, identity, local_node, node};
use rust_proof_network::driver::NetworkEvent;
use rust_proof_network::hello::{LocalNode, PeerRole};
use rust_proof_network::libp2p::{Keypair, Libp2pConfig, Libp2pNetwork};

fn listening() -> Libp2pConfig {
    let mut config = Libp2pConfig::new(Keypair::generate_ed25519());
    config.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    config
}

#[tokio::test]
async fn two_nodes_connect_and_talk() {
    let (alice, bob) = (identity(1), identity(2));

    let mut network_a = Libp2pNetwork::new(&alice, local_node(), listening()).unwrap();
    let addresses = network_a.listen_addrs().await.unwrap();
    let (node_a, commands, events) = node(&alice);
    tokio::spawn(network_a.run(commands, events));

    let mut config = Libp2pConfig::new(Keypair::generate_ed25519());
    config.dial = addresses;
    let network_b = Libp2pNetwork::new(&bob, local_node(), config).unwrap();
    let (node_b, commands, events) = node(&bob);
    tokio::spawn(network_b.run(commands, events));

    exercise(&node_a, &node_b).await;
}

#[tokio::test]
async fn nodes_on_different_chains_do_not_become_peers() {
    let (alice, bob) = (identity(1), identity(2));

    let mut network_a = Libp2pNetwork::new(&alice, local_node(), listening()).unwrap();
    let addresses = network_a.listen_addrs().await.unwrap();
    let (node_a, commands, events) = node(&alice);
    tokio::spawn(network_a.run(commands, events));

    let mut config = Libp2pConfig::new(Keypair::generate_ed25519());
    config.dial = addresses;
    let other_chain = LocalNode::new([1u8; 32], PeerRole::Node);
    let network_b = Libp2pNetwork::new(&bob, other_chain, config).unwrap();
    let (node_b, commands, events) = node(&bob);
    tokio::spawn(network_b.run(commands, events));

    tokio::time::sleep(Duration::from_secs(2)).await;
    for node in [&node_a, &node_b] {
        assert!(
            !matches!(
                node.events.try_recv(),
                Ok(NetworkEvent::PeerConnected { .. })
            ),
            "peers on different chains connected"
        );
    }
}

#[tokio::test]
async fn a_dropped_peer_is_redialled() {
    let (alice, bob) = (identity(1), identity(2));

    let mut network_a = Libp2pNetwork::new(&alice, local_node(), listening()).unwrap();
    let addresses = network_a.listen_addrs().await.unwrap();
    let (node_a, commands, events) = node(&alice);
    tokio::spawn(network_a.run(commands, events));

    let mut config = Libp2pConfig::new(Keypair::generate_ed25519());
    config.dial = addresses;
    config.redial_interval = Duration::from_millis(300);
    let network_b = Libp2pNetwork::new(&bob, local_node(), config).unwrap();
    let (node_b, commands, events) = node(&bob);
    tokio::spawn(network_b.run(commands, events));

    // `exercise` ends with alice disconnecting bob; bob dials again.
    exercise(&node_a, &node_b).await;
    assert_eq!(node_a.connected().await.peer, node_b.peer);
    assert_eq!(node_b.connected().await.peer, node_a.peer);
}
