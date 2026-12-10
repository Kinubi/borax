//! TCP sockets as async streams.
//!
//! ESP-IDF's sockets are the BSD kind. This module puts them in
//! non-blocking mode and retries on a short timer when an operation would
//! block, which is enough for a node with a handful of connections and
//! needs no reactor.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

use embassy_time::{Duration, Timer};
use futures::io::{AsyncRead, AsyncWrite};
use futures::stream::{self, Stream};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

const RETRY_DELAY: Duration = Duration::from_millis(10);
const CONNECT_POLL: Duration = Duration::from_millis(50);
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// `EINPROGRESS` as lwIP numbers it.
const EINPROGRESS: i32 = 119;

fn would_block(error: &io::Error) -> bool {
    error.kind() == ErrorKind::WouldBlock || error.raw_os_error() == Some(EINPROGRESS)
}

/// A connected, non-blocking TCP socket.
pub struct TcpStream {
    socket: Socket,
    read_retry: Option<Timer>,
    write_retry: Option<Timer>,
}

impl TcpStream {
    fn new(socket: Socket) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        socket.set_nodelay(true)?;
        Ok(Self {
            socket,
            read_retry: None,
            write_retry: None,
        })
    }

    /// Opens a connection to `address`.
    pub async fn connect(address: SocketAddr) -> io::Result<Self> {
        let socket = Socket::new(
            Domain::for_address(address),
            Type::STREAM,
            Some(Protocol::TCP),
        )?;
        socket.set_nonblocking(true)?;

        match socket.connect(&SockAddr::from(address)) {
            Ok(()) => {}
            Err(error) if would_block(&error) => {
                let deadline = Instant::now() + CONNECT_TIMEOUT;
                loop {
                    Timer::after(CONNECT_POLL).await;
                    if let Some(error) = socket.take_error()? {
                        return Err(error);
                    }
                    if socket.peer_addr().is_ok() {
                        break;
                    }
                    if Instant::now() > deadline {
                        return Err(ErrorKind::TimedOut.into());
                    }
                }
            }
            Err(error) => return Err(error),
        }
        Self::new(socket)
    }
}

/// Waits out one retry delay. Ready once the delay has passed.
fn poll_retry(timer: &mut Option<Timer>, cx: &mut Context<'_>) -> Poll<()> {
    let pending = timer.get_or_insert_with(|| Timer::after(RETRY_DELAY));
    match Pin::new(pending).poll(cx) {
        Poll::Ready(()) => {
            *timer = None;
            Poll::Ready(())
        }
        Poll::Pending => Poll::Pending,
    }
}

impl AsyncRead for TcpStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        loop {
            match (&self.socket).read(buf) {
                Err(error) if would_block(&error) => {
                    if poll_retry(&mut self.read_retry, cx).is_pending() {
                        return Poll::Pending;
                    }
                }
                result => {
                    self.read_retry = None;
                    return Poll::Ready(result);
                }
            }
        }
    }
}

impl AsyncWrite for TcpStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        loop {
            match (&self.socket).write(buf) {
                Err(error) if would_block(&error) => {
                    if poll_retry(&mut self.write_retry, cx).is_pending() {
                        return Poll::Pending;
                    }
                }
                result => {
                    self.write_retry = None;
                    return Poll::Ready(result);
                }
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // Writes go straight to the socket; there is nothing buffered here.
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(self.socket.shutdown(Shutdown::Write))
    }
}

/// Listens on `port` and yields each accepted connection.
pub fn listen(port: u16) -> io::Result<impl Stream<Item = io::Result<TcpStream>> + Send> {
    let address = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    listener.set_reuse_address(true)?;
    listener.bind(&SockAddr::from(address))?;
    listener.listen(4)?;
    listener.set_nonblocking(true)?;

    Ok(stream::unfold(listener, |listener| async move {
        let accepted = loop {
            match listener.accept() {
                Ok((socket, _)) => break TcpStream::new(socket),
                Err(error) if would_block(&error) => Timer::after(CONNECT_POLL).await,
                Err(error) => break Err(error),
            }
        };
        Some((accepted, listener))
    }))
}
