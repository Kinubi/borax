use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use clap::{Parser, Subcommand};
use rp_wallet::{Wallet, format_address, keyfile, parse_address};
use rust_proof_core::crypto::{Identity, SoftwareIdentity};
use rust_proof_core::genesis::Genesis;
use rust_proof_core::hex;
use rust_proof_network::libp2p::Multiaddr;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// A wallet for rust-proof chains.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// The file holding this wallet's key.
    #[arg(long, global = true, default_value = "wallet.key")]
    key: PathBuf,
    /// The genesis file of the chain.
    #[arg(long, global = true, conflicts_with = "dev")]
    genesis: Option<PathBuf>,
    /// Use the built-in development chain instead of a genesis file.
    #[arg(long, global = true)]
    dev: bool,
    /// Sign with the development chain's validator key, which holds all of
    /// that chain's coins, instead of the key file. Only with --dev.
    #[arg(long, global = true, requires = "dev")]
    dev_validator: bool,
    /// libp2p address of the node to talk to.
    #[arg(long, global = true, default_value = "/ip4/127.0.0.1/tcp/4001")]
    node: Multiaddr,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a key file and print its address.
    New,
    /// Print this wallet's address.
    Address,
    /// Show where the node's chain is.
    Status,
    /// Show an account. Without an address, this wallet's own.
    Balance { address: Option<String> },
    /// Send coins to an address.
    Transfer {
        to: String,
        amount: u64,
        /// Paid to the validator that includes the transaction.
        #[arg(long, default_value_t = 1)]
        fee: u64,
    },
    /// Lock coins as validator stake.
    Stake {
        amount: u64,
        #[arg(long, default_value_t = 1)]
        fee: u64,
    },
    /// Begin withdrawing stake.
    Unstake {
        amount: u64,
        #[arg(long, default_value_t = 1)]
        fee: u64,
    },
}

fn load_genesis(cli: &Cli) -> Result<Genesis> {
    if cli.dev {
        return Ok(Genesis::development());
    }
    let path = cli
        .genesis
        .as_ref()
        .context("give either --genesis <file> or --dev")?;
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read {}", path.display()))?;
    let genesis: Genesis = serde_json::from_str(&text)
        .with_context(|| format!("{} is not a genesis file", path.display()))?;
    genesis
        .validate()
        .map_err(|error| anyhow!("{} is not usable: {error:?}", path.display()))?;
    Ok(genesis)
}

fn load_identity(cli: &Cli) -> Result<SoftwareIdentity> {
    if cli.dev_validator {
        Ok(SoftwareIdentity::new(Genesis::development_signing_key()))
    } else {
        keyfile::read(&cli.key)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let cli = Cli::parse();

    // The first two commands need neither a chain nor a node.
    match &cli.command {
        Command::New => {
            let identity = keyfile::create(&cli.key)?;
            println!("created {}", cli.key.display());
            println!("address {}", format_address(&identity.verifying_key()));
            return Ok(());
        }
        Command::Address => {
            let identity = load_identity(&cli)?;
            println!("{}", format_address(&identity.verifying_key()));
            return Ok(());
        }
        _ => {}
    }

    let genesis = load_genesis(&cli)?;
    let identity = load_identity(&cli)?;
    let mut wallet = Wallet::connect(identity, &genesis, cli.node.clone(), CONNECT_TIMEOUT).await?;

    match cli.command {
        Command::New | Command::Address => unreachable!("handled above"),
        Command::Status => {
            let status = wallet.status().await?;
            println!(
                "head       {} ({})",
                status.head_height,
                hex::encode(&status.head_hash)
            );
            println!("slot       {}", status.head_slot);
            println!("finalized  {}", status.finalized_height);
        }
        Command::Balance { address } => {
            let key = match address {
                Some(address) => parse_address(&address)?,
                None => wallet.key(),
            };
            let account = wallet.account(key).await?;
            println!("address    {}", format_address(&key));
            println!("balance    {}", account.balance);
            println!("stake      {}", account.stake);
            println!("unstaking  {}", account.unstaking);
            println!("nonce      {}", account.nonce);
            println!("as of block {}", account.height);
        }
        Command::Transfer { to, amount, fee } => {
            let id = wallet.transfer(parse_address(&to)?, amount, fee).await?;
            submitted(&id);
        }
        Command::Stake { amount, fee } => {
            let id = wallet.stake(amount, fee).await?;
            submitted(&id);
        }
        Command::Unstake { amount, fee } => {
            let id = wallet.unstake(amount, fee).await?;
            submitted(&id);
        }
    }
    Ok(())
}

fn submitted(id: &[u8; 32]) {
    println!("submitted {}", hex::encode(id));
    println!("It takes effect when a validator includes it in a block.");
}
