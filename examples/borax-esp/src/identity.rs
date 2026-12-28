//! The device's chain identity.
//!
//! If an ECDSA key has been burned into eFuse, the node signs with it
//! through the chip's ECDSA peripheral and the private key never exists in
//! memory. Otherwise a key is generated on first boot and kept in NVS,
//! which is fine for development and not secure against someone with
//! physical access to the flash.

use borax_core::crypto::{
    Identity, Signature, Signer, SigningKey, VerifyingKey, sha256, signing_key_from_bytes,
};
use borax_core::errors::CryptoError;
use borax_network::iroh::SecretKey;
use esp_idf_hal::sys;
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs};
use rand::Rng;

use crate::Error;

const NAMESPACE: &str = "borax_identity";
const SOFTWARE_KEY: &str = "key";

const UNCOMPRESSED_P256_PUBLIC_KEY_SIZE: usize = 65;
const P256_KEY_BITS: sys::psa_key_bits_t = 256;
const ESP32P4_ECDSA_MIN_SUPPORTED_CHIP_REVISION: u16 = 300;
const ECDSA_KEY_PURPOSE: sys::esp_efuse_purpose_t =
    sys::esp_efuse_purpose_t_ESP_EFUSE_KEY_PURPOSE_ECDSA_KEY;
const PSA_SUCCESS: sys::psa_status_t = 0;
const PSA_ECC_FAMILY_SECP_R1: sys::psa_ecc_family_t = 0x12;
const PSA_KEY_TYPE_ECC_KEY_PAIR_BASE: sys::psa_key_type_t = 0x7100;
const PSA_KEY_USAGE_SIGN_HASH: sys::psa_key_usage_t = 0x0000_1000;
const PSA_ALG_SHA_256: sys::psa_algorithm_t = 0x0200_0009;
const PSA_ALG_ECDSA_BASE: sys::psa_algorithm_t = 0x0600_0600;
const PSA_KEY_LOCATION_ESP_ECDSA: sys::psa_key_location_t = 0x800001;
const PSA_KEY_PERSISTENCE_VOLATILE: sys::psa_key_persistence_t = 0x00;

/// `esp_chip_info_t`, which the generated bindings do not include.
#[repr(C)]
struct ChipInfo {
    model: core::ffi::c_int,
    features: u32,
    revision: u16,
    cores: u8,
}

unsafe extern "C" {
    fn esp_chip_info(out_info: *mut ChipInfo);
}

enum Backend {
    Software(SigningKey),
    Efuse { key_block: sys::esp_efuse_block_t },
}

/// The key this device signs blocks, transactions and handshakes with.
pub struct DeviceIdentity {
    verifying_key: VerifyingKey,
    backend: Backend,
}

impl DeviceIdentity {
    /// Uses the eFuse key if the chip has one it can sign with, and a key
    /// stored in NVS otherwise.
    pub fn load(partition: EspDefaultNvsPartition) -> Result<Self, Error> {
        if let Some(key_block) = find_ecdsa_key_block() {
            match unsupported_chip_revision() {
                Some((major, minor)) => log::warn!(
                    "eFuse ECDSA key found, but hardware ECDSA needs chip revision 3.0 or \
                     later and this chip is {major}.{minor}; using a software key"
                ),
                None => {
                    log::info!("using the eFuse identity in key block {key_block}");
                    return Ok(Self {
                        verifying_key: efuse_verifying_key(key_block).map_err(Error::Identity)?,
                        backend: Backend::Efuse { key_block },
                    });
                }
            }
        }

        log::warn!("no hardware identity; using a software key stored in flash");
        let signing_key = load_or_create_software_key(partition)?;
        Ok(Self {
            verifying_key: *signing_key.verifying_key(),
            backend: Backend::Software(signing_key),
        })
    }
}

impl Identity for DeviceIdentity {
    fn verifying_key(&self) -> VerifyingKey {
        self.verifying_key
    }

    fn sign(&self, message: &[u8]) -> Result<Signature, CryptoError> {
        match &self.backend {
            Backend::Software(signing_key) => Ok(signing_key.sign(message)),
            Backend::Efuse { key_block } => efuse_sign(message, *key_block).map_err(|reason| {
                log::error!("hardware signing failed: {reason}");
                CryptoError::SigningFailed
            }),
        }
    }
}

fn load_or_create_software_key(partition: EspDefaultNvsPartition) -> Result<SigningKey, Error> {
    let nvs = EspNvs::new(partition, NAMESPACE, true).map_err(Error::Esp)?;

    let mut stored = [0u8; 32];
    if let Some(bytes) = nvs
        .get_blob(SOFTWARE_KEY, &mut stored)
        .map_err(Error::Esp)?
        && let Ok(bytes) = <[u8; 32]>::try_from(bytes)
        && let Ok(key) = signing_key_from_bytes(&bytes)
    {
        return Ok(key);
    }

    loop {
        let mut secret = [0u8; 32];
        rand::rng().fill_bytes(&mut secret);
        // All but a negligible fraction of 32-byte strings are valid keys.
        if let Ok(key) = signing_key_from_bytes(&secret) {
            nvs.set_blob(SOFTWARE_KEY, &secret).map_err(Error::Esp)?;
            log::info!("generated a new software identity");
            return Ok(key);
        }
    }
}

fn find_ecdsa_key_block() -> Option<sys::esp_efuse_block_t> {
    let mut block = sys::esp_efuse_block_t_EFUSE_BLK_KEY_MAX;
    // SAFETY: `block` is a valid place for the function to write its result.
    let found = unsafe { sys::esp_efuse_find_purpose(ECDSA_KEY_PURPOSE, &mut block) };
    found.then_some(block)
}

/// The chip's revision as (major, minor) if it is too old for hardware
/// ECDSA.
fn unsupported_chip_revision() -> Option<(u16, u16)> {
    let mut info = core::mem::MaybeUninit::<ChipInfo>::zeroed();
    // SAFETY: `info` is writable and laid out as esp_chip_info_t, which the
    // call fills in completely.
    let revision = unsafe {
        esp_chip_info(info.as_mut_ptr());
        info.assume_init().revision
    };
    (revision < ESP32P4_ECDSA_MIN_SUPPORTED_CHIP_REVISION)
        .then_some((revision / 100, revision % 100))
}

fn ecdsa_algorithm() -> sys::psa_algorithm_t {
    PSA_ALG_ECDSA_BASE | (PSA_ALG_SHA_256 & 0xff)
}

/// A handle to the eFuse key inside the PSA crypto service.
struct PsaKey {
    id: sys::mbedtls_svc_key_id_t,
}

impl PsaKey {
    fn open(efuse_block: sys::esp_efuse_block_t) -> Result<Self, &'static str> {
        // SAFETY: plain FFI calls with pointers to live local values; the
        // key material stays in eFuse and is only referred to by block.
        unsafe {
            if sys::psa_crypto_init() != PSA_SUCCESS {
                return Err("psa_crypto_init failed");
            }

            let mut attributes = sys::psa_key_attributes_t {
                type_: PSA_KEY_TYPE_ECC_KEY_PAIR_BASE
                    | (PSA_ECC_FAMILY_SECP_R1 as sys::psa_key_type_t),
                bits: P256_KEY_BITS,
                lifetime: (PSA_KEY_LOCATION_ESP_ECDSA << 8)
                    | (PSA_KEY_PERSISTENCE_VOLATILE as sys::psa_key_lifetime_t),
                ..Default::default()
            };
            attributes.policy.usage = PSA_KEY_USAGE_SIGN_HASH;
            attributes.policy.alg = ecdsa_algorithm();
            attributes.policy.alg2 = 0;
            attributes.id = 0;

            let opaque_key = sys::esp_ecdsa_opaque_key_t {
                curve: sys::esp_ecdsa_curve_t_ESP_ECDSA_CURVE_SECP256R1,
                use_km_key: false,
                efuse_block: efuse_block as u8,
            };

            let mut id = 0;
            let status = sys::psa_import_key(
                &attributes,
                (&opaque_key as *const sys::esp_ecdsa_opaque_key_t).cast(),
                core::mem::size_of::<sys::esp_ecdsa_opaque_key_t>(),
                &mut id,
            );
            if status != PSA_SUCCESS || id == 0 {
                return Err("could not open the eFuse ECDSA key");
            }
            Ok(Self { id })
        }
    }
}

impl Drop for PsaKey {
    fn drop(&mut self) {
        // SAFETY: `id` came from a successful psa_import_key.
        unsafe {
            let _ = sys::psa_destroy_key(self.id);
        }
    }
}

fn efuse_verifying_key(efuse_block: sys::esp_efuse_block_t) -> Result<VerifyingKey, &'static str> {
    let key = PsaKey::open(efuse_block)?;
    let mut public_key = [0u8; UNCOMPRESSED_P256_PUBLIC_KEY_SIZE];
    let mut len = 0usize;
    // SAFETY: the buffer and length pointers are valid for the call.
    let status = unsafe {
        sys::psa_export_public_key(key.id, public_key.as_mut_ptr(), public_key.len(), &mut len)
    };
    if status != PSA_SUCCESS {
        return Err("could not export the eFuse public key");
    }
    VerifyingKey::from_sec1_bytes(&public_key[..len]).map_err(|_| "eFuse public key is not P-256")
}

fn efuse_sign(
    message: &[u8],
    efuse_block: sys::esp_efuse_block_t,
) -> Result<Signature, &'static str> {
    let key = PsaKey::open(efuse_block)?;
    let digest = sha256(message);
    let mut signature = [0u8; 64];
    let mut len = 0usize;
    // SAFETY: all pointers refer to live local buffers of the given sizes.
    let status = unsafe {
        sys::psa_sign_hash(
            key.id,
            ecdsa_algorithm(),
            digest.as_ptr(),
            digest.len(),
            signature.as_mut_ptr(),
            signature.len(),
            &mut len,
        )
    };
    if status != PSA_SUCCESS || len != signature.len() {
        return Err("psa_sign_hash failed");
    }
    Signature::from_slice(&signature).map_err(|_| "hardware returned an invalid signature")
}

const IROH_NAMESPACE: &str = "borax_iroh";

/// The key behind the device's iroh endpoint id, created on first boot and
/// kept in NVS so that the id, and with it the device's address, survives
/// restarts. It is separate from the chain identity: iroh needs an Ed25519
/// key, and the chain key is P-256.
pub fn load_or_create_iroh_key(partition: EspDefaultNvsPartition) -> Result<SecretKey, Error> {
    let nvs = EspNvs::new(partition, IROH_NAMESPACE, true).map_err(Error::Esp)?;

    let mut stored = [0u8; 32];
    if let Some(bytes) = nvs
        .get_blob(SOFTWARE_KEY, &mut stored)
        .map_err(Error::Esp)?
        && let Ok(bytes) = <[u8; 32]>::try_from(bytes)
    {
        return Ok(SecretKey::from_bytes(&bytes));
    }

    let mut secret = [0u8; 32];
    rand::rng().fill_bytes(&mut secret);
    nvs.set_blob(SOFTWARE_KEY, &secret).map_err(Error::Esp)?;
    log::info!("generated a new iroh key");
    Ok(SecretKey::from_bytes(&secret))
}
