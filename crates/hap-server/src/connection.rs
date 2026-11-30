//! One controller connection: read requests, answer them in order, push
//! events between responses, and close when told to.
//!
//! [`Connection`] turns buffered bytes into one response at a time plus
//! deferred effects, without touching the socket; [`run`] is the I/O loop
//! around it. A single task owns the socket, so an `EVENT` can never land
//! inside a response. The loop answers one request per turn and yields in
//! between, so pipelined key exchanges cannot starve the rest of a
//! single-threaded runtime.
//!
//! Defences against hostile peers: an unverified connection must finish
//! pair-verify within [`Limits::verify_deadline`], every socket write must
//! finish within [`Limits::write_timeout`], and a connection making more
//! pairing requests than its [`crate::subscriptions::HandshakeBudget`]
//! allows is closed.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::time::{Instant, timeout};

use crate::http;
use crate::json;
use crate::pairing::{Pairer, Upgrade};
use crate::registry::Slot;
use crate::router::{self, After, Session};
use crate::server::Shared;
use crate::transport::Transport;
use crate::{ConnectionId, Notification};

/// Bytes read from the socket at a time.
const READ_CHUNK: usize = 8 * 1024;
/// Most notifications folded into one `EVENT`.
const MAX_EVENT_BATCH: usize = 64;

/// Connection timing (shortened in tests).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// From accept until pair-verify must have succeeded.
    pub verify_deadline: Duration,
    /// Longest one socket write may block (a peer that stopped reading).
    pub write_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            verify_deadline: Duration::from_secs(30),
            write_timeout: Duration::from_secs(10),
        }
    }
}

/// What answering one request produced.
#[derive(Debug, Default)]
pub(crate) struct Reaction {
    /// The response, already framed.
    pub output: Vec<u8>,
    /// A saved pairing change to publish after `output` is sent: removed ids.
    pub change: Option<Vec<String>>,
    /// Close after sending `output`.
    pub close: bool,
}

/// One connection's protocol state.
pub(crate) struct Connection {
    session: Session,
    transport: Transport,
}

impl Connection {
    /// A new, unverified connection.
    pub(crate) fn new(id: ConnectionId, pairer: Box<dyn Pairer>) -> Self {
        Self {
            session: Session::new(id, pairer),
            transport: Transport::default(),
        }
    }

    /// Whether a controller has pair-verified on this connection.
    pub(crate) fn is_verified(&self) -> bool {
        self.session.controller.is_some()
    }

    /// Buffer received bytes; false when the stream is broken.
    pub(crate) fn receive(&mut self, bytes: &[u8]) -> bool {
        self.transport.receive(bytes).is_ok()
    }

    /// Answer the next buffered request; `None` until one is complete.
    pub(crate) fn next(&mut self, shared: &Shared) -> Option<Reaction> {
        let mut reaction = Reaction::default();
        match self.transport.next_request() {
            Ok(Some(request)) if self.over_budget(&request) => reaction.close = true,
            Ok(Some(request)) => self.answer(shared, &request, &mut reaction),
            Ok(None) => return None,
            Err(error) => {
                reaction.output = self.transport.encode(&error.response().encode());
                reaction.close = true;
            }
        }
        Some(reaction)
    }

    fn over_budget(&mut self, request: &http::Request) -> bool {
        router::is_handshake(request) && !self.session.handshakes.spend(Instant::now())
    }

    fn answer(&mut self, shared: &Shared, request: &http::Request, reaction: &mut Reaction) {
        shared.touch();
        let outcome = router::route(shared, &mut self.session, request);
        reaction.output = self.transport.encode(&outcome.response.encode());
        match outcome.after {
            After::Nothing => {}
            After::Upgrade(upgrade) => self.upgrade(shared, upgrade, reaction),
            After::PairingsChanged(removed) => {
                reaction.close = self.session.is_removed(&removed);
                reaction.change = Some(removed);
            }
        }
    }

    fn upgrade(&mut self, shared: &Shared, upgrade: Upgrade, reaction: &mut Reaction) {
        shared
            .registry
            .verified(self.session.id, &upgrade.controller.id);
        self.session.controller = Some(upgrade.controller);
        reaction.close = self.transport.upgrade(upgrade.framing).is_err();
        shared.refresh_stats();
    }

    /// The `EVENT` message for `notifications`, if this connection wants any.
    pub(crate) fn on_events(&mut self, notifications: &[Notification]) -> Option<Vec<u8>> {
        let changes = self.session.events(notifications);
        if changes.is_empty() || !self.transport.is_framed() {
            return None;
        }
        let message = http::event(&json::event(&changes));
        Some(self.transport.encode(&message))
    }
}

/// What the I/O loop does next.
enum Flow {
    Continue,
    Close,
    /// The notification source is gone; keep serving requests.
    Deaf,
    /// Whether requests may be waiting in the buffer.
    Backlog(bool),
}

/// Unregisters the connection however its task ends.
struct Release {
    shared: Arc<Shared>,
    id: ConnectionId,
}

impl Drop for Release {
    fn drop(&mut self) {
        self.shared.registry.release(self.id);
        self.shared.release_setup(self.id);
        self.shared.refresh_stats();
    }
}

/// Serve one controller until it disconnects or must be closed.
pub(crate) async fn run(mut stream: TcpStream, shared: Arc<Shared>, slot: Slot) {
    let Slot {
        id,
        close,
        mut events,
    } = slot;
    let _release = Release {
        shared: Arc::clone(&shared),
        id,
    };
    let limits = shared.limits;
    let mut connection = Connection::new(id, shared.new_pairer());
    let mut buffer = vec![0; READ_CHUNK];
    let (mut listening, mut backlog) = (true, false);
    let deadline = tokio::time::sleep(limits.verify_deadline);
    tokio::pin!(deadline);
    loop {
        let flow = tokio::select! {
            biased;
            () = close.notified() => Flow::Close,
            () = &mut deadline, if !connection.is_verified() => Flow::Close,
            () = std::future::ready(()), if backlog => {
                serve_next(&mut connection, &shared, &mut stream).await
            }
            read = stream.read(&mut buffer), if !backlog => {
                received(&mut connection, read_bytes(read, &buffer))
            }
            event = events.recv(), if listening => {
                on_event(&mut connection, &mut stream, event, &mut events, limits).await
            }
        };
        match flow {
            Flow::Continue => {}
            Flow::Close => break,
            Flow::Deaf => listening = false,
            Flow::Backlog(more) => backlog = more,
        }
    }
}

/// The bytes a read produced; `None` at end of stream or on error.
fn read_bytes(read: io::Result<usize>, buffer: &[u8]) -> Option<&[u8]> {
    read.ok()
        .filter(|&count| count > 0)
        .and_then(|count| buffer.get(..count))
}

fn received(connection: &mut Connection, bytes: Option<&[u8]>) -> Flow {
    match bytes {
        Some(bytes) if connection.receive(bytes) => Flow::Backlog(true),
        _ => Flow::Close,
    }
}

/// Answer one buffered request, then let other tasks run before the next.
async fn serve_next(connection: &mut Connection, shared: &Shared, stream: &mut TcpStream) -> Flow {
    let Some(reaction) = connection.next(shared) else {
        return Flow::Backlog(false);
    };
    let written = send(stream, &reaction.output, shared.limits.write_timeout).await;
    // The store already changed, so publish even if the peer is gone; and
    // only now, so Home never sees `sf=0` before its final pairing response.
    if let Some(removed) = &reaction.change {
        shared.pairings_changed(removed);
    }
    if !written || reaction.close {
        return Flow::Close;
    }
    tokio::task::yield_now().await;
    Flow::Continue
}

async fn on_event(
    connection: &mut Connection,
    stream: &mut TcpStream,
    first: Result<Notification, RecvError>,
    events: &mut broadcast::Receiver<Notification>,
    limits: Limits,
) -> Flow {
    let first = match first {
        Ok(notification) => notification,
        // Missed events are like a dropped subscription; carry on.
        Err(RecvError::Lagged(_)) => return Flow::Continue,
        Err(RecvError::Closed) => return Flow::Deaf,
    };
    let mut batch = vec![first];
    while batch.len() < MAX_EVENT_BATCH {
        let Ok(next) = events.try_recv() else { break };
        batch.push(next);
    }
    let Some(message) = connection.on_events(&batch) else {
        return Flow::Continue;
    };
    if send(stream, &message, limits.write_timeout).await {
        Flow::Continue
    } else {
        Flow::Close
    }
}

/// Write all of `bytes`; false on error or when the peer stops reading
/// for longer than `limit`.
async fn send<W: AsyncWrite + Unpin>(stream: &mut W, bytes: &[u8], limit: Duration) -> bool {
    matches!(timeout(limit, stream.write_all(bytes)).await, Ok(Ok(())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn writes_to_a_peer_that_stopped_reading_time_out() {
        let (mut ours, mut theirs) = tokio::io::duplex(64);
        let limit = Duration::from_secs(10);
        assert!(send(&mut ours, &[1; 64], limit).await, "fits the buffer");
        let started = Instant::now();
        assert!(!send(&mut ours, &[2; 1024], limit).await);
        assert_eq!(started.elapsed(), limit);
        let mut buffer = [0; 64];
        assert_eq!(theirs.read(&mut buffer).await.unwrap(), 64);
    }
}
