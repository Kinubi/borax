#![cfg(feature = "iroh")]

mod common;

use std::time::Duration;

use common::{exercise, identity, local_node, node};
use rust_proof_network::iroh::{self, IrohConfig, IrohNetwork, Reach, SecretKey};

fn direct() -> IrohConfig {
    let mut config = IrohConfig::new(SecretKey::generate());
    config.reach = Reach::Direct;
    config.redial_interval = Duration::from_millis(300);
    config
}

#[tokio::test]
async fn two_endpoints_connect_and_talk() {
    let (alice, bob) = (identity(1), identity(2));

    let config = direct();
    let endpoint = iroh::bind(&config).await.unwrap();
    let address = endpoint.addr();
    let network_a = IrohNetwork::new(endpoint, &alice, local_node(), config).unwrap();
    let (node_a, commands, events) = node(&alice);
    tokio::spawn(network_a.run(commands, events));

    let mut config = direct();
    config.dial = vec![address];
    let endpoint = iroh::bind(&config).await.unwrap();
    let network_b = IrohNetwork::new(endpoint, &bob, local_node(), config).unwrap();
    let (node_b, commands, events) = node(&bob);
    tokio::spawn(network_b.run(commands, events));

    // `exercise` ends with alice dropping bob, who then dials again.
    exercise(&node_a, &node_b).await;
    assert_eq!(node_a.connected().await.peer, node_b.peer);
    assert_eq!(node_b.connected().await.peer, node_a.peer);
    common::round_trip(&node_b, &node_a, 30).await;
}
