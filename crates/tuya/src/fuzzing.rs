//! Entry points for the fuzz targets in `fuzz/`, compiled only with
//! `--cfg fuzzing` (cargo-fuzz sets it). Not part of the public contract:
//! each one drives existing pure layers the way the connection and the
//! discovery listener do, with no sockets.

use lights_domain::KelvinRange;

use crate::crypto::IV_LEN;
pub use crate::crypto::Key;
use crate::discovery;
use crate::dps::Dps;
use crate::frame;
pub use crate::frame::{Command, Frame};
use crate::message::Reply;
use crate::session::{Handshake, NONCE_LEN};

/// `frame` sealed under `key` with `iv`, so a target can build frames that
/// pass authentication. `None` when the payload is too long.
pub fn seal(key: &Key, frame: &Frame, iv: [u8; IV_LEN]) -> Option<Vec<u8>> {
    frame::seal(key, frame, iv).ok()
}

/// Receive `chunks` from a bulb whose frames are sealed under `key`, as
/// `Connection::receive` does, and read every frame as the handshake and
/// `BulbTask::received` do, for a bulb with white range `range`. Stops where
/// the connection would end.
pub fn stream(key: &Key, chunks: &[&[u8]], range: KelvinRange) {
    let mut reader = Reader {
        handshake: Handshake::new(key.clone(), [0; NONCE_LEN]),
        dps: Dps::default(),
        range,
    };
    let mut inbox = Vec::new();
    for chunk in chunks {
        inbox.extend_from_slice(chunk);
        loop {
            match frame::split_next(&mut inbox) {
                Ok(Some(bytes)) => match frame::open(key, &bytes) {
                    Ok(frame) => reader.read(&frame),
                    Err(_) => return,
                },
                Ok(None) => break,
                Err(_) => return,
            }
        }
    }
}

/// Decode one discovery datagram as the listener does; true when it
/// announces a bulb.
pub fn discovery(datagram: &[u8]) -> bool {
    discovery::decode(datagram).is_some()
}

/// What one session has read so far.
struct Reader {
    handshake: Handshake,
    dps: Dps,
    range: KelvinRange,
}

impl Reader {
    fn read(&mut self, frame: &Frame) {
        let reply = Reply::parse(&frame.payload);
        let _ = self.handshake.finish(reply.body);
        if let Some(report) = reply.dps() {
            self.dps.merge(&report);
            if let Some(state) = self.dps.state(self.range) {
                let _ = self.dps.matches(&state, self.range);
            }
        }
    }
}
