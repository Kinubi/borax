#![cfg(feature = "libp2p")]

mod common;

use std::time::Duration;

use borax_network::driver::NetworkEvent;
use borax_network::hello::{LocalNode, PeerRole};
use borax_network::libp2p::{Keypair, Libp2pConfig, Libp2pNetwork};
use common::{exercise, identity, local_node, node};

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

#[tokio::test]
async fn a_node_dials_an_address_another_node_advertises() {
    let (alice, bob) = (identity(1), identity(2));

    let network_a = Libp2pNetwork::new(&alice, local_node(), listening()).unwrap();
    let peer_id = network_a.peer_id();
    let (node_a, commands, events) = node(&alice);
    tokio::spawn(network_a.run(commands, events));

    // The listener's address is reported in the form others dial.
    let address = node_a.local_address().await;
    assert_eq!(
        address.transport,
        borax_network::discovery::TRANSPORT_LIBP2P
    );
    assert!(address.address.starts_with("/ip4/127.0.0.1/tcp/"));
    assert!(address.address.ends_with(&format!("/p2p/{peer_id}")));

    // Bob is configured with nobody to dial and is told at run time.
    let config = Libp2pConfig::new(Keypair::generate_ed25519());
    let network_b = Libp2pNetwork::new(&bob, local_node(), config).unwrap();
    let (node_b, commands, events) = node(&bob);
    tokio::spawn(network_b.run(commands, events));

    node_b.dial(address, &node_a).await;
    common::round_trip(&node_a, &node_b, 40).await;
    common::round_trip(&node_b, &node_a, 41).await;
}

#[tokio::test]
async fn configured_addresses_are_advertised_instead_of_listeners() {
    let alice = identity(1);

    let mut config = listening();
    config.advertise = vec!["/ip4/203.0.113.7/tcp/4001".parse().unwrap()];
    let network = Libp2pNetwork::new(&alice, local_node(), config).unwrap();
    let peer_id = network.peer_id();
    let (node_a, commands, events) = node(&alice);
    tokio::spawn(network.run(commands, events));

    assert_eq!(
        node_a.local_address().await.address,
        format!("/ip4/203.0.113.7/tcp/4001/p2p/{peer_id}")
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(node_a.events.try_recv().is_err());
}
