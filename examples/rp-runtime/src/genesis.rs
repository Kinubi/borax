//! Genesis files.
//!
//! A genesis file is the JSON form of
//! [`rust_proof_core::genesis::Genesis`]: the chain parameters and the
//! accounts that exist before block 1. Every node of a network must start
//! from an identical file.

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use rust_proof_core::crypto::VerifyingKey;
use rust_proof_core::genesis::{Genesis, GenesisAccount};

/// Reads and checks a genesis file.
pub fn read(path: &Path) -> Result<Genesis> {
    let text =
        fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?;
    let genesis: Genesis = serde_json::from_str(&text)
        .with_context(|| format!("{} is not a genesis file", path.display()))?;
    genesis
        .validate()
        .map_err(|error| anyhow!("{} is not usable: {error:?}", path.display()))?;
    Ok(genesis)
}

/// Writes a genesis file. Refuses to overwrite.
pub fn write(path: &Path, genesis: &Genesis) -> Result<()> {
    if path.exists() {
        return Err(anyhow!("{} already exists", path.display()));
    }
    let text = serde_json::to_string_pretty(genesis)?;
    fs::write(path, text + "\n").with_context(|| format!("could not write {}", path.display()))
}

/// A new chain that starts now, with `validator` as its only account and
/// only validator. Other parameters are those of
/// [`Genesis::development`]; edit the file to change them or to add
/// accounts.
pub fn single_validator(
    chain_id: u64,
    validator: VerifyingKey,
    balance: u64,
    stake: u64,
) -> Genesis {
    let mut genesis = Genesis::development();
    genesis.params.chain_id = chain_id;
    genesis.params.genesis_time_ms = unix_time_ms();
    genesis.accounts = vec![GenesisAccount {
        key: validator,
        balance,
        stake,
    }];
    genesis
}

/// Milliseconds since the unix epoch.
pub fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}
