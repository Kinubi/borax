#![cfg(feature = "iroh-core")]

mod common;

use std::sync::Arc;
use std::time::Duration;

use borax_network::iroh::{self, IrohConfig, IrohNetwork, Reach, SecretKey};
use common::{exercise, identity, local_node, node};

// The replacement rustls suggests is the aws-lc-rs backend, which is not
// what this test is about.
#[allow(deprecated)]
fn supplied_provider() -> Arc<iroh::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// With the `iroh` feature the driver brings its own crypto backend and
/// these tests use it. With `iroh-core` alone there is none, so they
/// supply one, as an embedded target would.
fn direct() -> IrohConfig {
    let mut config = IrohConfig::new(SecretKey::generate());
    config.reach = Reach::Direct;
    config.redial_interval = Duration::from_millis(300);
    if cfg!(not(feature = "iroh")) {
        config.crypto_provider = Some(supplied_provider());
    }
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

#[tokio::test]
async fn an_endpoint_dials_an_address_another_advertises() {
    let (alice, bob) = (identity(1), identity(2));

    let config = direct();
    let endpoint = iroh::bind(&config).await.unwrap();
    let endpoint_id = endpoint.id();
    let network_a = IrohNetwork::new(endpoint, &alice, local_node(), config).unwrap();
    let (node_a, commands, events) = node(&alice);
    tokio::spawn(network_a.run(commands, events));

    // Without address lookup the advertised address carries a socket
    // address as well as the endpoint id.
    let address = node_a.local_address().await;
    assert_eq!(address.transport, borax_network::discovery::TRANSPORT_IROH);
    assert!(address.address.starts_with(&format!("{endpoint_id}@")));
    assert_eq!(
        iroh::parse_address(&address.address).map(|parsed| parsed.id),
        Some(endpoint_id)
    );

    let config = direct();
    let endpoint = iroh::bind(&config).await.unwrap();
    let network_b = IrohNetwork::new(endpoint, &bob, local_node(), config).unwrap();
    let (node_b, commands, events) = node(&bob);
    tokio::spawn(network_b.run(commands, events));

    node_b.dial(address, &node_a).await;
    common::round_trip(&node_a, &node_b, 50).await;
    common::round_trip(&node_b, &node_a, 51).await;
}

#[tokio::test]
async fn a_supplied_crypto_provider_is_used() {
    let (alice, bob) = (identity(1), identity(2));

    let mut config = direct();
    config.crypto_provider = Some(supplied_provider());
    let endpoint = iroh::bind(&config).await.unwrap();
    let address = endpoint.addr();
    let network_a = IrohNetwork::new(endpoint, &alice, local_node(), config).unwrap();
    let (node_a, commands, events) = node(&alice);
    tokio::spawn(network_a.run(commands, events));

    let mut config = direct();
    config.crypto_provider = Some(supplied_provider());
    config.dial = vec![address];
    let endpoint = iroh::bind(&config).await.unwrap();
    let network_b = IrohNetwork::new(endpoint, &bob, local_node(), config).unwrap();
    let (node_b, commands, events) = node(&bob);
    tokio::spawn(network_b.run(commands, events));

    assert_eq!(node_a.connected().await.peer, node_b.peer);
    assert_eq!(node_b.connected().await.peer, node_a.peer);
    common::round_trip(&node_b, &node_a, 60).await;
}

#[cfg(not(feature = "iroh"))]
#[tokio::test]
async fn binding_without_a_crypto_backend_is_refused() {
    let mut config = direct();
    config.crypto_provider = None;
    let error = iroh::bind(&config).await.unwrap_err();
    assert!(matches!(
        error,
        borax_network::error::NetworkError::Config(_)
    ));
}
