//! Errors reported by the transport drivers.

use std::fmt;
use std::io;

use crate::framing::FrameError;
use crate::hello::HelloReject;
use crate::wire::ErrorCode;

/// Why a network operation failed.
#[derive(Debug)]
pub enum NetworkError {
    /// The underlying connection or stream failed.
    Io(io::Error),
    /// A frame was too large or could not be decoded.
    Frame(FrameError),
    /// The peer refused the hello handshake, or its hello was not valid.
    Hello(HelloReject),
    /// The peer did not answer in time.
    Timeout,
    /// The driver, or the channel to it, has shut down.
    Closed,
    /// The peer is not connected.
    UnknownPeer,
    /// The peer answered with an error code.
    Refused(ErrorCode),
    /// The peer answered with a response that does not match the request.
    UnexpectedResponse,
    /// The driver could not be set up as configured.
    Config(String),
}

impl fmt::Display for NetworkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "i/o error: {error}"),
            Self::Frame(error) => write!(f, "bad frame: {error:?}"),
            Self::Hello(reason) => write!(f, "handshake refused: {reason:?}"),
            Self::Timeout => f.write_str("timed out"),
            Self::Closed => f.write_str("network driver has shut down"),
            Self::UnknownPeer => f.write_str("peer is not connected"),
            Self::Refused(code) => write!(f, "peer refused the request: {code:?}"),
            Self::UnexpectedResponse => f.write_str("peer sent an unexpected response"),
            Self::Config(message) => write!(f, "configuration error: {message}"),
        }
    }
}

impl std::error::Error for NetworkError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for NetworkError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<FrameError> for NetworkError {
    fn from(error: FrameError) -> Self {
        Self::Frame(error)
    }
}

impl From<HelloReject> for NetworkError {
    fn from(reason: HelloReject) -> Self {
        Self::Hello(reason)
    }
}
