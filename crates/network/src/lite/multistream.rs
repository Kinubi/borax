//! multistream-select 1.0: how libp2p peers agree on the protocol for a
//! connection or stream.
//!
//! Each message is a line of text ending in a newline, prefixed with its
//! length as a varint. Both sides first send the multistream header. The
//! dialler then proposes a protocol; the listener echoes it to accept, or
//! answers `na`.

use std::io::{self, Error, ErrorKind};

use futures::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const HEADER: &str = "/multistream/1.0.0";
const NOT_AVAILABLE: &str = "na";
const MAX_LINE_LEN: usize = 1024;

async fn write_line<S>(stream: &mut S, line: &str) -> io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    let mut prefix = unsigned_varint::encode::usize_buffer();
    let prefix = unsigned_varint::encode::usize(line.len() + 1, &mut prefix);
    let mut frame = Vec::with_capacity(prefix.len() + line.len() + 1);
    frame.extend_from_slice(prefix);
    frame.extend_from_slice(line.as_bytes());
    frame.push(b'\n');
    stream.write_all(&frame).await?;
    stream.flush().await
}

async fn read_line<S>(stream: &mut S) -> io::Result<String>
where
    S: AsyncRead + Unpin,
{
    let invalid = |message: &'static str| Error::new(ErrorKind::InvalidData, message);

    let mut len = 0usize;
    for shift in 0.. {
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte).await?;
        len |= usize::from(byte[0] & 0x7f) << (7 * shift);
        if byte[0] & 0x80 == 0 {
            break;
        }
        if shift == 2 {
            return Err(invalid("multistream line is too long"));
        }
    }
    if len == 0 || len > MAX_LINE_LEN {
        return Err(invalid("multistream line has a bad length"));
    }

    let mut line = vec![0u8; len];
    stream.read_exact(&mut line).await?;
    if line.pop() != Some(b'\n') {
        return Err(invalid("multistream line does not end in a newline"));
    }
    String::from_utf8(line).map_err(|_| invalid("multistream line is not UTF-8"))
}

/// Proposes `protocol` as the side that opened the stream.
pub async fn dialer_select<S>(stream: &mut S, protocol: &str) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    write_line(stream, HEADER).await?;
    write_line(stream, protocol).await?;
    if read_line(stream).await? != HEADER {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "peer does not speak multistream-select",
        ));
    }
    let answer = read_line(stream).await?;
    if answer == protocol {
        Ok(())
    } else {
        Err(Error::new(
            ErrorKind::Unsupported,
            format!("peer does not support {protocol}"),
        ))
    }
}

/// Answers the other side's proposals until it names one of `supported`,
/// and returns which.
pub async fn listener_select<S>(
    stream: &mut S,
    supported: &[&'static str],
) -> io::Result<&'static str>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if read_line(stream).await? != HEADER {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "peer does not speak multistream-select",
        ));
    }
    write_line(stream, HEADER).await?;

    // A handful of attempts is plenty for a peer that is negotiating in
    // good faith.
    for _ in 0..8 {
        let proposal = read_line(stream).await?;
        if let Some(protocol) = supported.iter().find(|name| **name == proposal) {
            write_line(stream, protocol).await?;
            return Ok(protocol);
        }
        write_line(stream, NOT_AVAILABLE).await?;
    }
    Err(Error::new(
        ErrorKind::Unsupported,
        "peer proposed no supported protocol",
    ))
}
