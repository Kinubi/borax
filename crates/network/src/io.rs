//! Reading and writing frames on async byte streams.

use futures::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::NetworkError;
use crate::framing::{self, FrameError, MAX_PREFIX_LEN};

/// Writes `value` as one frame and flushes the stream.
///
/// Fails with [`FrameError::TooLarge`] without writing anything if the
/// encoded value is longer than `max_len`, which should be the limit the
/// receiving side announced.
pub async fn write_frame<W, T>(stream: &mut W, value: &T, max_len: u32) -> Result<(), NetworkError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let frame = framing::encode(value, max_len)?;
    stream.write_all(&frame).await?;
    stream.flush().await?;
    Ok(())
}

/// Reads one frame and decodes it.
///
/// The length prefix is checked against `max_len` before any payload is
/// read, so a peer cannot make the reader allocate more than that.
pub async fn read_frame<R, T>(stream: &mut R, max_len: u32) -> Result<T, NetworkError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let payload = read_frame_bytes(stream, max_len).await?;
    Ok(framing::decode_payload(&payload)?)
}

/// Reads one frame and returns its payload undecoded.
pub async fn read_frame_bytes<R>(stream: &mut R, max_len: u32) -> Result<Vec<u8>, NetworkError>
where
    R: AsyncRead + Unpin,
{
    let mut len: u32 = 0;
    let mut read = 0;
    loop {
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte).await?;
        if read == MAX_PREFIX_LEN - 1 && byte[0] > 0x0f {
            return Err(FrameError::BadPrefix.into());
        }
        len |= u32::from(byte[0] & 0x7f) << (7 * read);
        read += 1;
        if byte[0] & 0x80 == 0 {
            break;
        }
        if read == MAX_PREFIX_LEN {
            return Err(FrameError::BadPrefix.into());
        }
    }
    if len > max_len {
        return Err(FrameError::TooLarge.into());
    }

    let mut payload = vec![0u8; len as usize];
    stream.read_exact(&mut payload).await?;
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use futures::io::Cursor;

    #[test]
    fn frames_round_trip_back_to_back() {
        block_on(async {
            let mut buffer = Cursor::new(Vec::new());
            write_frame(&mut buffer, &(7u32, "seven"), 64)
                .await
                .unwrap();
            write_frame(&mut buffer, &vec![1u8; 300], 1024)
                .await
                .unwrap();

            let mut reader = Cursor::new(buffer.into_inner());
            let first: (u32, String) = read_frame(&mut reader, 64).await.unwrap();
            let second: Vec<u8> = read_frame(&mut reader, 1024).await.unwrap();
            assert_eq!(first, (7, "seven".to_string()));
            assert_eq!(second, vec![1u8; 300]);
        });
    }

    #[test]
    fn oversized_frames_are_refused_before_the_payload_is_read() {
        block_on(async {
            let mut buffer = Cursor::new(Vec::new());
            write_frame(&mut buffer, &vec![0u8; 200], 1024)
                .await
                .unwrap();
            // Only the prefix is available; a reader that tried to read the
            // payload would fail with an i/o error instead.
            let mut bytes = buffer.into_inner();
            bytes.truncate(2);
            let result: Result<Vec<u8>, _> = read_frame(&mut Cursor::new(bytes), 100).await;
            assert!(matches!(
                result,
                Err(NetworkError::Frame(FrameError::TooLarge))
            ));
        });
    }

    #[test]
    fn overlong_prefix_is_refused() {
        block_on(async {
            let bytes = vec![0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
            let result: Result<Vec<u8>, _> = read_frame(&mut Cursor::new(bytes), u32::MAX).await;
            assert!(matches!(
                result,
                Err(NetworkError::Frame(FrameError::BadPrefix))
            ));
        });
    }
}
