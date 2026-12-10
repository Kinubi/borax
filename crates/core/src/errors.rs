//! Error types returned by the consensus rules.

use core::fmt;

/// A key or signature could not be decoded, or a signature did not verify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    InvalidPublicKey,
    InvalidSecretKey,
    InvalidSignature,
    /// The signing backend (for example a hardware key) refused to sign.
    SigningFailed,
}

/// Canonical bytes could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    UnexpectedEof,
    TrailingBytes,
    InvalidValue,
}

/// Why a transaction cannot be applied to a given state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxError {
    InvalidSignature,
    /// The transaction's sequence number is not the sender's next nonce.
    BadSequence {
        expected: u64,
        found: u64,
    },
    /// The sender cannot cover the amount plus the fee.
    InsufficientBalance,
    InsufficientStake,
    /// Zero-value transfers, stakes and unstakes are rejected.
    ZeroAmount,
    /// A stake would leave the account below the chain's minimum stake.
    BelowMinimumStake,
    /// An amount would overflow `u64`.
    Overflow,
    Slash(SlashError),
}

/// Why slashing evidence is not acceptable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashError {
    /// The two headers are for different slots.
    DifferentSlots,
    /// The two headers are the same header.
    IdenticalHeaders,
    /// The two headers name different validators.
    DifferentValidators,
    InvalidSignature,
    /// The accused validator has nothing staked or unbonding.
    NothingAtStake,
}

/// Why a block is not a valid child of its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockError {
    WrongParent,
    InvalidHeight,
    /// The slot is not later than the parent's slot.
    InvalidSlot,
    MissingSignature,
    InvalidSignature,
    /// The chain has no active validators, so nobody may propose.
    NoValidators,
    /// The block was not produced by the validator selected for its slot.
    WrongProposer,
    TooManyTransactions,
    BodyRootMismatch,
    StateRootMismatch,
    /// The transaction at `index` failed to apply.
    Transaction {
        index: usize,
        error: TxError,
    },
    Crypto(CryptoError),
}

/// Why a genesis configuration is unusable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenesisError {
    ZeroSlotDuration,
    ZeroEpochLength,
    ZeroFinalityDepth,
    DuplicateAccount,
    /// No account is staked at or above the minimum stake.
    NoValidators,
    SupplyOverflow,
}

impl From<SlashError> for TxError {
    fn from(error: SlashError) -> Self {
        Self::Slash(error)
    }
}

impl From<CryptoError> for BlockError {
    fn from(error: CryptoError) -> Self {
        Self::Crypto(error)
    }
}

macro_rules! debug_display {
    ($($name:ident),*) => {$(
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Debug::fmt(self, f)
            }
        }
        impl core::error::Error for $name {}
    )*};
}

debug_display!(
    CryptoError,
    DecodeError,
    TxError,
    SlashError,
    BlockError,
    GenesisError
);
