//! A wallet for rust-proof chains.
//!
//! A wallet is a key and a connection to a node. It asks the node for
//! account state, signs transactions locally and hands them to the node to
//! be included in a block. The key never leaves this process.
//!
//! [`Wallet`] is the whole of that, as a library. The `rp-wallet` binary is
//! a thin command-line front end to it; another front end, such as a
//! terminal UI, can be built on the same type.

pub mod keyfile;

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rust_proof_core::crypto::{Hash, Identity, SoftwareIdentity, VerifyingKey};
use rust_proof_core::genesis::Genesis;
use rust_proof_core::hex;
use rust_proof_core::models::transaction::{Transaction, TransactionData};
use rust_proof_network::client::Client;
use rust_proof_network::hello::{LocalNode, PeerInfo, PeerRole};
use rust_proof_network::libp2p::{Keypair, Libp2pConfig, Libp2pNetwork, Multiaddr};
use rust_proof_network::wire::{AccountInfo, Status};

/// An address is an account's public key: 33 bytes, written as hex.
pub fn format_address(key: &VerifyingKey) -> String {
    hex::encode(&rust_proof_core::crypto::verifying_key_to_bytes(key))
}

/// Parses an address written by [`format_address`].
pub fn parse_address(text: &str) -> Result<VerifyingKey> {
    let bytes = hex::decode_array(text.trim())
        .ok_or_else(|| anyhow!("an address is 66 hex characters, got `{text}`"))?;
    rust_proof_core::crypto::verifying_key_from_bytes(&bytes)
        .map_err(|_| anyhow!("`{text}` is not a valid address"))
}

/// A key and a connection to one node.
pub struct Wallet {
    identity: SoftwareIdentity,
    chain_id: u64,
    client: Client,
    node: PeerInfo,
}

impl Wallet {
    /// Connects to the node at `node`, which must be on the chain defined
    /// by `genesis`. Gives up after `timeout`.
    ///
    /// The wallet joins the network as a client: it can ask questions and
    /// submit transactions, and nodes will not ask it for anything.
    pub async fn connect(
        identity: SoftwareIdentity,
        genesis: &Genesis,
        node: Multiaddr,
        timeout: Duration,
    ) -> Result<Self> {
        let local = LocalNode::new(genesis.block().hash(), PeerRole::Client);
        // A throwaway transport key: nothing depends on a wallet's peer id.
        let mut config = Libp2pConfig::new(Keypair::generate_ed25519());
        config.dial = vec![node.clone()];
        let network = Libp2pNetwork::new(&identity, local, config)?;

        let (commands, driver_commands) = async_channel::bounded(16);
        let (driver_events, events) = async_channel::bounded(16);
        tokio::spawn(async move {
            if let Err(error) = network.run(driver_commands, driver_events).await {
                log::debug!("network stopped: {error}");
            }
        });

        let mut client = Client::new(commands, events);
        let node = tokio::time::timeout(timeout, client.node())
            .await
            .map_err(|_| {
                anyhow!("no answer from {node}. Is the node running, and is it on the same chain?")
            })??;

        Ok(Self {
            identity,
            chain_id: genesis.params.chain_id,
            client,
            node,
        })
    }

    /// This wallet's public key.
    pub fn key(&self) -> VerifyingKey {
        self.identity.verifying_key()
    }

    /// This wallet's address.
    pub fn address(&self) -> String {
        format_address(&self.key())
    }

    /// Where the node's chain is.
    pub async fn status(&mut self) -> Result<Status> {
        Ok(self.client.status(self.node.peer).await?)
    }

    /// The state of any account, as of the node's current head.
    pub async fn account(&mut self, key: VerifyingKey) -> Result<AccountInfo> {
        Ok(self.client.account(self.node.peer, key).await?)
    }

    /// Signs a transaction with the next free sequence number and submits
    /// it. Returns the transaction id once the node has accepted it into
    /// its pool. It is included in a block some time after that.
    pub async fn send(&mut self, data: TransactionData, fee: u64) -> Result<Hash> {
        // The pending nonce counts transactions still waiting in the node's
        // pool, so several can be sent without waiting for blocks.
        let account = self.account(self.key()).await?;
        let transaction = Transaction::sign(
            &self.identity,
            self.chain_id,
            data,
            account.pending_nonce,
            fee,
        )
        .map_err(|error| anyhow!("could not sign: {error:?}"))?;

        match self.client.submit(self.node.peer, transaction).await? {
            Ok(id) => Ok(id),
            Err(reason) => bail!("the node rejected the transaction: {reason:?}"),
        }
    }

    /// Sends `amount` to `receiver`.
    pub async fn transfer(
        &mut self,
        receiver: VerifyingKey,
        amount: u64,
        fee: u64,
    ) -> Result<Hash> {
        self.send(TransactionData::Transfer { receiver, amount }, fee)
            .await
    }

    /// Locks `amount` as validator stake.
    pub async fn stake(&mut self, amount: u64, fee: u64) -> Result<Hash> {
        self.send(TransactionData::Stake { amount }, fee).await
    }

    /// Starts withdrawing `amount` of stake. The funds return to the
    /// balance after the chain's unbonding period.
    pub async fn unstake(&mut self, amount: u64, fee: u64) -> Result<Hash> {
        self.send(TransactionData::Unstake { amount }, fee).await
    }

    /// Waits until the account's on-chain nonce reaches `nonce`, which
    /// means every transaction with a lower sequence number is in a block.
    pub async fn wait_for_nonce(&mut self, nonce: u64, timeout: Duration) -> Result<AccountInfo> {
        let poll = async {
            loop {
                let account = self.account(self.key()).await?;
                if account.nonce >= nonce {
                    return Ok::<_, anyhow::Error>(account);
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        };
        tokio::time::timeout(timeout, poll)
            .await
            .context("the transaction was not included in time")?
    }
}
