//! The wallet's key file: one line of hex, readable only by its owner.
//!
//! The file is not encrypted. Anyone who can read it can spend from the
//! account.

use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use rand::Rng;
use rust_proof_core::crypto::SoftwareIdentity;
use rust_proof_core::hex;

/// Generates a key and writes it to a new file at `path`. Refuses to
/// overwrite an existing file.
pub fn create(path: &Path) -> Result<SoftwareIdentity> {
    if path.exists() {
        bail!("{} already exists", path.display());
    }
    let identity = loop {
        let mut secret = [0u8; 32];
        rand::rng().fill_bytes(&mut secret);
        // All but a negligible fraction of 32-byte strings are valid keys.
        if let Ok(identity) = SoftwareIdentity::from_bytes(&secret) {
            break identity;
        }
    };

    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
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
    writeln!(file, "{}", hex::encode(&identity.secret_bytes()))?;
    Ok(identity)
}

/// Reads a key file.
pub fn read(path: &Path) -> Result<SoftwareIdentity> {
    let text = fs::read_to_string(path).with_context(|| {
        format!(
            "could not read {}. Create a key with `rp-wallet new`.",
            path.display()
        )
    })?;
    let secret: [u8; 32] = hex::decode_array(text.trim())
        .ok_or_else(|| anyhow!("{} is not a key file", path.display()))?;
    SoftwareIdentity::from_bytes(&secret)
        .map_err(|_| anyhow!("{} does not hold a valid key", path.display()))
}
