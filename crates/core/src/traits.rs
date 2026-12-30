//! Canonical byte encoding.
//!
//! Anything that is hashed or signed is first turned into bytes with
//! [`ToBytes`]. The encoding is fixed-width and big-endian, with `u64` length
//! prefixes on sequences, so two honest nodes always produce identical bytes
//! for identical values. Wire and storage formats are free to use something
//! else (the other crates use `postcard`); only these bytes feed consensus.

use alloc::vec::Vec;

use crate::consensus::validator_set::ValidatorIndex;
use crate::crypto::{VerifyingKey, verifying_key_to_bytes};
use crate::errors::DecodeError;
use crate::state::Validator;

/// Converts a value into its canonical bytes.
pub trait ToBytes {
    fn write_bytes(&self, out: &mut Vec<u8>);

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write_bytes(&mut out);
        out
    }
}

/// Parses a value from the bytes produced by [`ToBytes`].
pub trait FromBytes: Sized {
    fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError>;
}

impl ToBytes for u64 {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_be_bytes());
    }
}

impl ToBytes for u32 {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_be_bytes());
    }
}

impl ToBytes for [u8; 32] {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self);
    }
}

impl ToBytes for VerifyingKey {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&verifying_key_to_bytes(self));
    }
}

impl ToBytes for Validator {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.key);
        self.stake.write_bytes(out);
    }
}

impl ToBytes for ValidatorIndex {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.0.write_bytes(out);
    }
}

impl<T: ToBytes> ToBytes for [T] {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        (self.len() as u64).write_bytes(out);
        for item in self {
            item.write_bytes(out);
        }
    }
}

/// Cursor over canonical bytes, used by [`FromBytes`] implementations.
pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        if self.bytes.len() < len {
            return Err(DecodeError::UnexpectedEof);
        }
        let (head, tail) = self.bytes.split_at(len);
        self.bytes = tail;
        Ok(head)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    pub fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    /// Reads a sequence length and checks it is plausible for the remaining
    /// input, so a corrupt length cannot trigger a huge allocation.
    pub fn len(&mut self, min_item_size: usize) -> Result<usize, DecodeError> {
        let len = usize::try_from(self.u64()?).map_err(|_| DecodeError::InvalidValue)?;
        if len.saturating_mul(min_item_size.max(1)) > self.bytes.len() {
            return Err(DecodeError::UnexpectedEof);
        }
        Ok(len)
    }

    pub fn finish(self) -> Result<(), DecodeError> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn integers_are_big_endian() {
        assert_eq!(42u64.to_bytes(), vec![0, 0, 0, 0, 0, 0, 0, 42]);
    }

    #[test]
    fn slices_are_length_prefixed() {
        let bytes = [1u64, 2u64].as_slice().to_bytes();
        assert_eq!(bytes.len(), 24);
        assert_eq!(bytes[7], 2);
    }

    #[test]
    fn reader_rejects_implausible_lengths() {
        let bytes = u64::MAX.to_bytes();
        assert_eq!(Reader::new(&bytes).len(1), Err(DecodeError::UnexpectedEof));
    }
}
