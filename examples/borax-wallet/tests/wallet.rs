//! The wallet against a real node.

use std::time::Duration;

use borax_core::crypto::{Identity, SoftwareIdentity};
use borax_runtime::genesis::single_validator;
use borax_runtime::keys::generate_identity;
use borax_runtime::node::{self, NodeOptions};
use borax_wallet::Wallet;

const WAIT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn transfer_stake_and_unstake() {
    let validator = generate_identity();
    let validator_wallet_key = SoftwareIdentity::from_bytes(&validator.secret_bytes()).unwrap();
    let mut genesis = single_validator(5, validator.verifying_key(), 1_000_000, 100_000);
    genesis.params.slot_duration_ms = 400;

    let dir = tempfile::tempdir().unwrap();
    let mut options = NodeOptions::new(dir.path().to_path_buf(), genesis.clone(), validator);
    options.node.produce_blocks = true;
    options.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    let running = node::start(options).await.unwrap();
    let address = running.listen_addrs[0].clone();

    // The validator's own key funds a new account.
    let mut rich = Wallet::connect(validator_wallet_key, &genesis, address.clone(), WAIT)
        .await
        .unwrap();
    let newcomer = generate_identity();
    let newcomer_key = newcomer.verifying_key();

    // Two transfers in a row, without waiting for a block in between.
    rich.transfer(newcomer_key, 4_000, 2).await.unwrap();
    rich.transfer(newcomer_key, 1_000, 2).await.unwrap();
    rich.wait_for_nonce(2, WAIT).await.unwrap();
    assert_eq!(rich.account(newcomer_key).await.unwrap().balance, 5_000);

    // The new account stakes most of it, then starts to withdraw some.
    let mut wallet = Wallet::connect(newcomer, &genesis, address, WAIT)
        .await
        .unwrap();
    assert!(wallet.status().await.unwrap().head_height >= 1);
    wallet.stake(3_000, 1).await.unwrap();
    wallet.unstake(500, 1).await.unwrap();
    let account = wallet.wait_for_nonce(2, WAIT).await.unwrap();
    assert_eq!(account.stake, 2_500);
    assert_eq!(account.unstaking, 500);
    assert_eq!(account.balance, 5_000 - 3_000 - 2);

    // Spending more than the account holds is refused by the node.
    let error = wallet.transfer(rich.key(), 1_000_000, 1).await.unwrap_err();
    assert!(error.to_string().contains("InsufficientBalance"), "{error}");

    running.shutdown().await.unwrap();
}
