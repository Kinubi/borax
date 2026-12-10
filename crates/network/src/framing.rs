//! Frame encoding: an unsigned varint length followed by a `postcard` body.
//!
//! This is the same length prefix libp2p protocols use, so frames can be
//! read by generic libp2p tooling.

use alloc::vec::Vec;
use core::fmt;
use serde::{Serialize, de::DeserializeOwned};

/// Longest varint prefix this crate will read (enough for a `u32`).
pub const MAX_PREFIX_LEN: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    /// The frame is longer than the negotiated maximum.
    TooLarge,
    /// The input ended before the frame was complete.
    Truncated,
    /// The length prefix is not a valid varint.
    BadPrefix,
    /// The body is not a valid encoding of the expected type.
    BadPayload,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl core::error::Error for FrameError {}

/// Prefixes `payload` with its length.
pub fn encode_bytes(payload: &[u8], max_len: u32) -> Result<Vec<u8>, FrameError> {
    if payload.len() > max_len as usize {
        return Err(FrameError::TooLarge);
    }
    let mut prefix = unsigned_varint::encode::u32_buffer();
    let prefix = unsigned_varint::encode::u32(payload.len() as u32, &mut prefix);
    let mut frame = Vec::with_capacity(prefix.len() + payload.len());
    frame.extend_from_slice(prefix);
    frame.extend_from_slice(payload);
    Ok(frame)
}

/// Splits one frame off the front of `input`, returning its payload and the
/// remaining bytes.
pub fn decode_bytes(input: &[u8], max_len: u32) -> Result<(&[u8], &[u8]), FrameError> {
    let (len, rest) = unsigned_varint::decode::u32(input).map_err(|error| match error {
        unsigned_varint::decode::Error::Insufficient => FrameError::Truncated,
        _ => FrameError::BadPrefix,
    })?;
    if len > max_len {
        return Err(FrameError::TooLarge);
    }
    if rest.len() < len as usize {
        return Err(FrameError::Truncated);
    }
    Ok(rest.split_at(len as usize))
}

/// Serialises `value` and frames it.
pub fn encode<T: Serialize>(value: &T, max_len: u32) -> Result<Vec<u8>, FrameError> {
    let payload = postcard::to_allocvec(value).map_err(|_| FrameError::BadPayload)?;
    encode_bytes(&payload, max_len)
}

/// Decodes a frame's payload.
pub fn decode_payload<T: DeserializeOwned>(payload: &[u8]) -> Result<T, FrameError> {
    postcard::from_bytes(payload).map_err(|_| FrameError::BadPayload)
}

/// Decodes one whole frame that must span all of `input`.
pub fn decode<T: DeserializeOwned>(input: &[u8], max_len: u32) -> Result<T, FrameError> {
    let (payload, rest) = decode_bytes(input, max_len)?;
    if !rest.is_empty() {
        return Err(FrameError::BadPayload);
    }
    decode_payload(payload)
}

/// Size of `value` once serialised, without the length prefix.
pub fn encoded_len<T: Serialize>(value: &T) -> usize {
    postcard::experimental::serialized_size(value).unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Request;

    #[test]
    fn round_trip() {
        let request = Request::Blocks {
            from_height: 5,
            to_height: 9,
        };
        let frame = encode(&request, 1024).unwrap();
        assert_eq!(decode::<Request>(&frame, 1024), Ok(request));
    }

    #[test]
    fn enforces_the_size_limit_in_both_directions() {
        assert_eq!(encode_bytes(&[0u8; 9], 8), Err(FrameError::TooLarge));
        let frame = encode_bytes(&[0u8; 9], 16).unwrap();
        assert_eq!(decode_bytes(&frame, 8), Err(FrameError::TooLarge));
    }

    #[test]
    fn reports_truncation() {
        let frame = encode_bytes(&[1, 2, 3], 16).unwrap();
        assert_eq!(decode_bytes(&frame[..2], 16), Err(FrameError::Truncated));
        assert_eq!(decode_bytes(&[], 16), Err(FrameError::Truncated));
    }

    #[test]
    fn encoded_len_matches_serialisation() {
        let request = Request::Status;
        assert_eq!(
            encoded_len(&request),
            postcard::to_allocvec(&request).unwrap().len()
        );
    }
}
