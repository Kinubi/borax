//! Key files.
//!
//! Every key is stored as one line of hex in its own file, readable only by
//! the owner. Nothing is encrypted: anyone who can read the file has the
//! key. That is acceptable for a node's working directory on a machine you
//! control, and not for anything else.

use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use rand::Rng;
use rust_proof_core::crypto::SoftwareIdentity;
use rust_proof_core::hex;
use rust_proof_network::libp2p::Keypair;

/// Writes `secret` to a new file at `path`. Refuses to overwrite.
pub fn write_secret(path: &Path, secret: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("could not create {}", path.display()))?;
    writeln!(file, "{}", hex::encode(secret))?;
    Ok(())
}

/// Reads a secret written by [`write_secret`].
pub fn read_secret(path: &Path) -> Result<Vec<u8>> {
    let text =
        fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?;
    hex::decode(text.trim()).ok_or_else(|| anyhow!("{} is not a hex key file", path.display()))
}

fn read_or_create(path: &Path, create: impl FnOnce() -> Vec<u8>) -> Result<Vec<u8>> {
    if !path.exists() {
        write_secret(path, &create())?;
        log::info!("created {}", path.display());
    }
    read_secret(path)
}

/// Generates a new chain identity.
pub fn generate_identity() -> SoftwareIdentity {
    loop {
        let mut secret = [0u8; 32];
        rand::rng().fill_bytes(&mut secret);
        // All but a negligible fraction of 32-byte strings are valid keys.
        if let Ok(identity) = SoftwareIdentity::from_bytes(&secret) {
            return identity;
        }
    }
}

/// Reads a chain identity from `path`.
pub fn read_identity(path: &Path) -> Result<SoftwareIdentity> {
    let secret: [u8; 32] = read_secret(path)?
        .try_into()
        .map_err(|_| anyhow!("{} does not hold a 32-byte key", path.display()))?;
    SoftwareIdentity::from_bytes(&secret)
        .map_err(|_| anyhow!("{} does not hold a valid P-256 key", path.display()))
}

/// Reads the chain identity at `path`, creating one first if the file does
/// not exist.
pub fn load_or_create_identity(path: &Path) -> Result<SoftwareIdentity> {
    if !path.exists() {
        write_secret(path, &generate_identity().secret_bytes())?;
        log::info!("created a new identity in {}", path.display());
    }
    read_identity(path)
}

/// Reads the libp2p transport key at `path`, creating one first if needed.
pub fn load_or_create_libp2p_key(path: &Path) -> Result<Keypair> {
    let bytes = read_or_create(path, || {
        Keypair::generate_ed25519()
            .to_protobuf_encoding()
            .expect("ed25519 keys can be encoded")
    })?;
    match Keypair::from_protobuf_encoding(&bytes) {
        Ok(keypair) => Ok(keypair),
        Err(error) => bail!("{} is not a libp2p key: {error}", path.display()),
    }
}

/// Reads the iroh endpoint key at `path`, creating one first if needed.
#[cfg(feature = "iroh")]
pub fn load_or_create_iroh_key(path: &Path) -> Result<rust_proof_network::iroh::SecretKey> {
    use rust_proof_network::iroh::SecretKey;

    let bytes: [u8; 32] = read_or_create(path, || SecretKey::generate().to_bytes().to_vec())?
        .try_into()
        .map_err(|_| anyhow!("{} does not hold a 32-byte key", path.display()))?;
    Ok(SecretKey::from_bytes(&bytes))
}
