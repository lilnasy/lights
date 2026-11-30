//! One TCP session with a bulb: connect, run the handshake, then exchange
//! frames sealed under the session key. Pure layers do the work; this file
//! only moves bytes.

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::crypto::{self, CryptoError, Key};
use crate::frame::{self, Command, Frame, FrameError};
use crate::message::{Reply, Request};
use crate::session::{Handshake, HandshakeError};

/// TCP port of the local protocol.
pub(crate) const PORT: u16 = 6668;
/// tuya_local's connect timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a session could not start or ended. Displayed as the observation's
/// note, so every message says what to check.
#[derive(Debug)]
pub(crate) enum LinkError {
    /// The socket failed.
    Io(io::Error),
    /// No TCP connection within the timeout.
    ConnectTimeout,
    /// The bulb accepted but never finished the handshake.
    HandshakeTimeout,
    /// The bulb closed the connection.
    Closed,
    /// No frame for longer than two heartbeats.
    Silent,
    /// A frame could not be read.
    Frame(FrameError),
    /// The bulb failed the handshake.
    Handshake(HandshakeError),
    /// A request could not be built.
    Encode,
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "connection failed: {error}"),
            Self::ConnectTimeout => f.write_str("no TCP answer within 5 s"),
            Self::HandshakeTimeout => f.write_str(
                "bulb did not complete the handshake (is another local client connected?)",
            ),
            Self::Closed => f.write_str("bulb closed the connection"),
            Self::Silent => f.write_str("no reply from the bulb for 25 s"),
            Self::Frame(error) => error.fmt(f),
            Self::Handshake(error) => error.fmt(f),
            Self::Encode => f.write_str("could not build a request"),
        }
    }
}

impl From<io::Error> for LinkError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<FrameError> for LinkError {
    fn from(error: FrameError) -> Self {
        Self::Frame(error)
    }
}

impl From<HandshakeError> for LinkError {
    fn from(error: HandshakeError) -> Self {
        Self::Handshake(error)
    }
}

impl From<CryptoError> for LinkError {
    fn from(_: CryptoError) -> Self {
        Self::Handshake(HandshakeError::Crypto)
    }
}

/// An established session.
pub(crate) struct Connection {
    stream: TcpStream,
    key: Key,
    seqno: u32,
    inbox: Vec<u8>,
}

/// Shows nothing secret.
impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("peer", &self.stream.peer_addr().ok())
            .field("seqno", &self.seqno)
            .finish_non_exhaustive()
    }
}

impl Connection {
    /// Connects to a bulb and proves `local_key` to it.
    pub(crate) async fn open(address: SocketAddr, local_key: &Key) -> Result<Self, LinkError> {
        let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(address))
            .await
            .map_err(|_| LinkError::ConnectTimeout)??;
        stream.set_nodelay(true)?;
        let connection = Self {
            stream,
            key: local_key.clone(),
            seqno: 1,
            inbox: Vec::new(),
        };
        timeout(HANDSHAKE_TIMEOUT, connection.handshake())
            .await
            .map_err(|_| LinkError::HandshakeTimeout)?
    }

    /// Commands 3, 4, 5 under the local key; afterwards, the session key.
    async fn handshake(mut self) -> Result<Self, LinkError> {
        let handshake = Handshake::new(self.key.clone(), crypto::random()?);
        self.send(&Request::SessionStart(handshake.start())).await?;
        let response = loop {
            let frame = self.receive().await?;
            if frame.command == Command::SESSION_RESPONSE {
                break frame;
            }
        };
        let established = handshake.finish(Reply::parse(&response.payload).body)?;
        self.send(&Request::SessionFinish(&established.finish))
            .await?;
        self.key = established.session_key;
        Ok(self)
    }

    /// Seals and sends one request.
    pub(crate) async fn send(&mut self, request: &Request<'_>) -> Result<(), LinkError> {
        let frame = Frame {
            seqno: self.seqno,
            command: request.command(),
            payload: request.payload().map_err(|_| LinkError::Encode)?,
        };
        let bytes = frame::seal(&self.key, &frame, crypto::random()?)?;
        self.seqno = self.seqno.wrapping_add(1);
        self.stream.write_all(&bytes).await?;
        Ok(())
    }

    /// The next frame from the bulb. Cancel-safe: bytes are only ever
    /// appended to the inbox, so a dropped call loses nothing.
    pub(crate) async fn receive(&mut self) -> Result<Frame, LinkError> {
        loop {
            if let Some(bytes) = frame::split_next(&mut self.inbox)? {
                return Ok(frame::open(&self.key, &bytes)?);
            }
            if self.stream.read_buf(&mut self.inbox).await? == 0 {
                return Err(LinkError::Closed);
            }
        }
    }
}
