//! The libp2p Noise handshake (`Noise_XX_25519_ChaChaPoly_SHA256`) and the
//! encrypted stream it produces.
//!
//! libp2p uses the Noise XX pattern with one addition: each side sends its
//! libp2p public key and a signature, made with that key, over its Noise
//! static key. That is what ties the encrypted channel to a peer id.

use std::io::{self, Error, ErrorKind};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use libp2p_identity::PublicKey;
use quick_protobuf::sizeofs::sizeof_len;
use quick_protobuf::{BytesReader, MessageRead, MessageWrite, Writer, WriterBackend};
use snow::{HandshakeState, TransportState};

use super::identity::LiteIdentity;

pub const NOISE_PROTOCOL: &str = "/noise";
const NOISE_PROTOCOL_NAME: &str = "Noise_XX_25519_ChaChaPoly_SHA256";
pub(super) const STATIC_KEY_DOMAIN: &str = "noise-libp2p-static-key:";
const NOISE_TAG_LEN: usize = 16;
const MAX_NOISE_FRAME_LEN: usize = u16::MAX as usize;
const MAX_NOISE_PLAINTEXT_LEN: usize = MAX_NOISE_FRAME_LEN - NOISE_TAG_LEN;

/// An established Noise session.
pub struct Upgraded<S> {
    pub stream: NoiseStream<S>,
    /// The libp2p peer id the remote side proved, as bytes.
    pub remote: Vec<u8>,
}

/// A Noise static key pair.
pub(super) struct StaticKeypair {
    pub private: Vec<u8>,
    pub public: Vec<u8>,
}

pub(super) fn generate_static_keypair() -> io::Result<StaticKeypair> {
    let keypair = snow::Builder::new(params()?)
        .generate_keypair()
        .map_err(noise_error)?;
    Ok(StaticKeypair {
        private: keypair.private,
        public: keypair.public,
    })
}

/// Runs the handshake as the side that opened the connection.
pub async fn upgrade_outbound<S>(mut stream: S, identity: &LiteIdentity) -> io::Result<Upgraded<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut handshake = snow::Builder::new(params()?)
        .local_private_key(&identity.noise_private)
        .build_initiator()
        .map_err(noise_error)?;

    send_payload(
        &mut stream,
        &mut handshake,
        &NoiseHandshakePayload::default(),
    )
    .await?;
    let remote_payload = recv_payload(&mut stream, &mut handshake).await?;
    let remote = verify_remote(&handshake, &remote_payload)?;
    send_payload(&mut stream, &mut handshake, &identity.payload()).await?;

    let session = handshake.into_transport_mode().map_err(noise_error)?;
    Ok(Upgraded {
        stream: NoiseStream::new(stream, session),
        remote: remote.to_peer_id().to_bytes(),
    })
}

/// Runs the handshake as the side that accepted the connection.
pub async fn upgrade_inbound<S>(mut stream: S, identity: &LiteIdentity) -> io::Result<Upgraded<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut handshake = snow::Builder::new(params()?)
        .local_private_key(&identity.noise_private)
        .build_responder()
        .map_err(noise_error)?;

    let first = recv_payload(&mut stream, &mut handshake).await?;
    if !first.is_empty() {
        return Err(invalid(
            "noise initiator sent a payload in its first message",
        ));
    }
    send_payload(&mut stream, &mut handshake, &identity.payload()).await?;
    let remote_payload = recv_payload(&mut stream, &mut handshake).await?;
    let remote = verify_remote(&handshake, &remote_payload)?;

    let session = handshake.into_transport_mode().map_err(noise_error)?;
    Ok(Upgraded {
        stream: NoiseStream::new(stream, session),
        remote: remote.to_peer_id().to_bytes(),
    })
}

fn params() -> io::Result<snow::params::NoiseParams> {
    NOISE_PROTOCOL_NAME
        .parse()
        .map_err(|_| invalid("invalid noise parameters"))
}

fn verify_remote(
    handshake: &HandshakeState,
    payload: &NoiseHandshakePayload,
) -> io::Result<PublicKey> {
    let remote_static = handshake
        .get_remote_static()
        .ok_or_else(|| invalid("noise handshake has no remote static key"))?;
    let public_key = PublicKey::try_decode_protobuf(&payload.identity_key)
        .map_err(|_| invalid("noise payload has an invalid public key"))?;

    let signed = [STATIC_KEY_DOMAIN.as_bytes(), remote_static].concat();
    if !public_key.verify(&signed, &payload.identity_sig) {
        return Err(invalid("noise payload signature does not verify"));
    }
    Ok(public_key)
}

async fn send_payload<S>(
    stream: &mut S,
    handshake: &mut HandshakeState,
    payload: &NoiseHandshakePayload,
) -> io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    let mut plaintext = Vec::with_capacity(payload.get_size());
    payload
        .write_message(&mut Writer::new(&mut plaintext))
        .map_err(|_| invalid("could not encode the noise payload"))?;

    let mut frame = vec![0u8; 2 + MAX_NOISE_FRAME_LEN];
    let len = handshake
        .write_message(&plaintext, &mut frame[2..])
        .map_err(noise_error)?;
    frame[..2].copy_from_slice(&(len as u16).to_be_bytes());
    stream.write_all(&frame[..2 + len]).await?;
    stream.flush().await
}

async fn recv_payload<S>(
    stream: &mut S,
    handshake: &mut HandshakeState,
) -> io::Result<NoiseHandshakePayload>
where
    S: AsyncRead + Unpin,
{
    let mut len = [0u8; 2];
    stream.read_exact(&mut len).await?;
    let mut ciphertext = vec![0u8; u16::from_be_bytes(len) as usize];
    stream.read_exact(&mut ciphertext).await?;

    let mut plaintext = vec![0u8; ciphertext.len()];
    let len = handshake
        .read_message(&ciphertext, &mut plaintext)
        .map_err(noise_error)?;
    plaintext.truncate(len);

    let mut reader = BytesReader::from_bytes(&plaintext);
    NoiseHandshakePayload::from_reader(&mut reader, &plaintext)
        .map_err(|_| invalid("could not decode the noise payload"))
}

fn invalid(message: &'static str) -> io::Error {
    Error::new(ErrorKind::InvalidData, message)
}

fn noise_error(error: snow::Error) -> io::Error {
    Error::new(ErrorKind::InvalidData, format!("noise error: {error}"))
}

fn noise_to_io_error(error: snow::Error) -> io::Error {
    noise_error(error)
}

/// A byte stream encrypted with a completed Noise session. Data is sent in
/// frames of at most 65535 bytes, each prefixed with its length.
pub struct NoiseStream<S> {
    inner: S,
    session: TransportState,
    read_len_buf: [u8; 2],
    read_len_pos: usize,
    read_frame_len: Option<usize>,
    read_encrypted: Vec<u8>,
    read_encrypted_pos: usize,
    read_plaintext: Vec<u8>,
    read_plaintext_pos: usize,
    write_frame: Vec<u8>,
    write_frame_pos: usize,
    /// Number of plaintext bytes consumed but not yet flushed
    write_pending_consumed: usize,
}

impl<S> NoiseStream<S> {
    fn new(inner: S, session: TransportState) -> Self {
        Self {
            inner,
            session,
            read_len_buf: [0u8; 2],
            read_len_pos: 0,
            read_frame_len: None,
            read_encrypted: Vec::new(),
            read_encrypted_pos: 0,
            read_plaintext: Vec::new(),
            read_plaintext_pos: 0,
            write_frame: Vec::new(),
            write_frame_pos: 0,
            write_pending_consumed: 0,
        }
    }

    fn poll_fill_plaintext(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<bool>>
    where
        S: AsyncRead + Unpin,
    {
        loop {
            if self.read_plaintext_pos < self.read_plaintext.len() {
                return Poll::Ready(Ok(true));
            }

            self.read_plaintext.clear();
            self.read_plaintext_pos = 0;

            if self.read_frame_len.is_none() {
                while self.read_len_pos < self.read_len_buf.len() {
                    match ready!(
                        Pin::new(&mut self.inner)
                            .poll_read(cx, &mut self.read_len_buf[self.read_len_pos..])
                    ) {
                        Ok(0) if self.read_len_pos == 0 => {
                            return Poll::Ready(Ok(false));
                        }
                        Ok(0) => {
                            return Poll::Ready(Err(Error::new(
                                ErrorKind::UnexpectedEof,
                                "noise frame ended while reading length prefix",
                            )));
                        }
                        Ok(read) => {
                            self.read_len_pos += read;
                        }
                        Err(error) => {
                            return Poll::Ready(Err(error));
                        }
                    }
                }

                let frame_len = u16::from_be_bytes(self.read_len_buf) as usize;
                self.read_frame_len = Some(frame_len);
                self.read_encrypted.clear();
                self.read_encrypted.resize(frame_len, 0);
                self.read_encrypted_pos = 0;
            }

            let frame_len = self
                .read_frame_len
                .expect("frame length is always set before body reads begin");
            while self.read_encrypted_pos < frame_len {
                match ready!(Pin::new(&mut self.inner).poll_read(
                    cx,
                    &mut self.read_encrypted[self.read_encrypted_pos..frame_len]
                )) {
                    Ok(0) => {
                        return Poll::Ready(Err(Error::new(
                            ErrorKind::UnexpectedEof,
                            "noise frame ended while reading ciphertext",
                        )));
                    }
                    Ok(read) => {
                        self.read_encrypted_pos += read;
                    }
                    Err(error) => {
                        return Poll::Ready(Err(error));
                    }
                }
            }

            let mut plaintext = vec![0u8; frame_len];
            let plaintext_len = self
                .session
                .read_message(&self.read_encrypted, &mut plaintext)
                .map_err(noise_to_io_error)?;
            plaintext.truncate(plaintext_len);

            self.read_plaintext = plaintext;
            self.read_plaintext_pos = 0;
            self.read_frame_len = None;
            self.read_len_pos = 0;
            self.read_encrypted.clear();
            self.read_encrypted_pos = 0;

            if !self.read_plaintext.is_empty() {
                return Poll::Ready(Ok(true));
            }
        }
    }

    fn queue_encrypted_frame(&mut self, plaintext: &[u8]) -> io::Result<usize> {
        let plaintext_len = plaintext.len().min(MAX_NOISE_PLAINTEXT_LEN);
        let mut ciphertext = vec![0u8; plaintext_len + NOISE_TAG_LEN];
        let ciphertext_len = self
            .session
            .write_message(&plaintext[..plaintext_len], &mut ciphertext)
            .map_err(noise_to_io_error)?;

        self.write_frame.clear();
        self.write_frame
            .extend_from_slice(&(ciphertext_len as u16).to_be_bytes());
        self.write_frame
            .extend_from_slice(&ciphertext[..ciphertext_len]);
        self.write_frame_pos = 0;

        Ok(plaintext_len)
    }

    fn poll_flush_pending_frame(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>>
    where
        S: AsyncWrite + Unpin,
    {
        while self.write_frame_pos < self.write_frame.len() {
            match Pin::new(&mut self.inner)
                .poll_write(cx, &self.write_frame[self.write_frame_pos..])
            {
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(Error::new(
                        ErrorKind::WriteZero,
                        "failed to flush buffered noise frame",
                    )));
                }
                Poll::Ready(Ok(written)) => {
                    self.write_frame_pos += written;
                }
                Poll::Ready(Err(e)) => {
                    return Poll::Ready(Err(e));
                }
                Poll::Pending => {
                    // Socket not ready - will be woken when it is
                    return Poll::Pending;
                }
            }
        }

        // Frame fully written, now flush the underlying stream
        match Pin::new(&mut self.inner).poll_flush(cx) {
            Poll::Ready(Ok(())) => {
                self.write_frame.clear();
                self.write_frame_pos = 0;
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<S> AsyncRead for NoiseStream<S>
where
    S: AsyncRead + Unpin,
{
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }

        match ready!(self.poll_fill_plaintext(cx)) {
            Ok(false) => Poll::Ready(Ok(0)),
            Ok(true) => {
                let available = &self.read_plaintext[self.read_plaintext_pos..];
                let len = available.len().min(buf.len());
                buf[..len].copy_from_slice(&available[..len]);
                self.read_plaintext_pos += len;
                if self.read_plaintext_pos == self.read_plaintext.len() {
                    self.read_plaintext.clear();
                    self.read_plaintext_pos = 0;
                }
                Poll::Ready(Ok(len))
            }
            Err(error) => Poll::Ready(Err(error)),
        }
    }
}

impl<S> AsyncWrite for NoiseStream<S>
where
    S: AsyncWrite + Unpin,
{
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        // If we have pending data from a previous incomplete write, flush it first
        if self.write_pending_consumed > 0 {
            match self.poll_flush_pending_frame(cx) {
                Poll::Ready(Ok(())) => {
                    // Successfully flushed - return the consumed bytes from before
                    let consumed = self.write_pending_consumed;
                    self.write_pending_consumed = 0;
                    return Poll::Ready(Ok(consumed));
                }
                Poll::Ready(Err(error)) => {
                    self.write_pending_consumed = 0;
                    return Poll::Ready(Err(error));
                }
                Poll::Pending => {
                    return Poll::Pending;
                }
            }
        }

        // Flush any existing frame (shouldn't happen if write_pending_consumed tracking is correct)
        if !self.write_frame.is_empty() {
            match self.poll_flush_pending_frame(cx) {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(error)) => {
                    return Poll::Ready(Err(error));
                }
                Poll::Pending => {
                    return Poll::Pending;
                }
            }
        }

        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }

        // Queue the new encrypted frame
        let consumed = self.queue_encrypted_frame(buf)?;

        // Try to flush the frame
        match self.poll_flush_pending_frame(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(consumed)),
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => {
                // Couldn't flush yet - track consumed bytes for when we're called again
                self.write_pending_consumed = consumed;
                Poll::Pending
            }
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.poll_flush_pending_frame(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.inner).poll_flush(cx),
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.poll_flush_pending_frame(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.inner).poll_close(cx),
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[derive(Debug, Default, PartialEq, Clone)]
pub(super) struct NoiseExtensions {
    webtransport_certhashes: Vec<Vec<u8>>,
    stream_muxers: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Clone)]
pub(super) struct NoiseHandshakePayload {
    pub identity_key: Vec<u8>,
    pub identity_sig: Vec<u8>,
    pub extensions: Option<NoiseExtensions>,
}

impl NoiseHandshakePayload {
    fn is_empty(&self) -> bool {
        self.identity_key.is_empty() && self.identity_sig.is_empty() && self.extensions.is_none()
    }
}

impl<'a> MessageRead<'a> for NoiseExtensions {
    fn from_reader(reader: &mut BytesReader, bytes: &'a [u8]) -> quick_protobuf::Result<Self> {
        let mut message = Self::default();
        while !reader.is_eof() {
            match reader.next_tag(bytes) {
                Ok(10) => message
                    .webtransport_certhashes
                    .push(reader.read_bytes(bytes)?.to_owned()),
                Ok(18) => message
                    .stream_muxers
                    .push(reader.read_string(bytes)?.to_owned()),
                Ok(tag) => reader.read_unknown(bytes, tag)?,
                Err(error) => {
                    return Err(error);
                }
            }
        }
        Ok(message)
    }
}

impl MessageWrite for NoiseExtensions {
    fn get_size(&self) -> usize {
        self.webtransport_certhashes
            .iter()
            .map(|value| 1 + sizeof_len(value.len()))
            .sum::<usize>()
            + self
                .stream_muxers
                .iter()
                .map(|value| 1 + sizeof_len(value.len()))
                .sum::<usize>()
    }

    fn write_message<W: WriterBackend>(
        &self,
        writer: &mut Writer<W>,
    ) -> quick_protobuf::Result<()> {
        for value in &self.webtransport_certhashes {
            writer.write_with_tag(10, |writer| writer.write_bytes(value))?;
        }
        for value in &self.stream_muxers {
            writer.write_with_tag(18, |writer| writer.write_string(value))?;
        }
        Ok(())
    }
}

impl<'a> MessageRead<'a> for NoiseHandshakePayload {
    fn from_reader(reader: &mut BytesReader, bytes: &'a [u8]) -> quick_protobuf::Result<Self> {
        let mut message = Self::default();
        while !reader.is_eof() {
            match reader.next_tag(bytes) {
                Ok(10) => {
                    message.identity_key = reader.read_bytes(bytes)?.to_owned();
                }
                Ok(18) => {
                    message.identity_sig = reader.read_bytes(bytes)?.to_owned();
                }
                Ok(34) => {
                    message.extensions = Some(reader.read_message::<NoiseExtensions>(bytes)?);
                }
                Ok(tag) => reader.read_unknown(bytes, tag)?,
                Err(error) => {
                    return Err(error);
                }
            }
        }
        Ok(message)
    }
}

impl MessageWrite for NoiseHandshakePayload {
    fn get_size(&self) -> usize {
        let identity_key_size = if self.identity_key.is_empty() {
            0
        } else {
            1 + sizeof_len(self.identity_key.len())
        };
        let identity_sig_size = if self.identity_sig.is_empty() {
            0
        } else {
            1 + sizeof_len(self.identity_sig.len())
        };
        let extensions_size = self
            .extensions
            .as_ref()
            .map_or(0, |extensions| 1 + sizeof_len(extensions.get_size()));

        identity_key_size + identity_sig_size + extensions_size
    }

    fn write_message<W: WriterBackend>(
        &self,
        writer: &mut Writer<W>,
    ) -> quick_protobuf::Result<()> {
        if !self.identity_key.is_empty() {
            writer.write_with_tag(10, |writer| writer.write_bytes(&self.identity_key))?;
        }
        if !self.identity_sig.is_empty() {
            writer.write_with_tag(18, |writer| writer.write_bytes(&self.identity_sig))?;
        }
        if let Some(extensions) = &self.extensions {
            writer.write_with_tag(34, |writer| writer.write_message(extensions))?;
        }
        Ok(())
    }
}
