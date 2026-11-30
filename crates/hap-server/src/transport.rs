//! One connection's byte stream: plaintext HTTP until pair-verify
//! succeeds, then HTTP inside the session's frames.

use std::mem;

use crate::http::{self, ParseError, Request};
use crate::pairing::Framing;

/// Most undecoded wire bytes held; a frame is at most 1042 bytes, so more
/// than this means the framing has stopped consuming.
const MAX_PENDING_WIRE: usize = 64 * 1024;

/// The connection cannot continue: close it without answering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Broken {
    /// A frame failed authentication.
    BadFrame,
    /// Undecodable bytes piled up.
    Overflow,
}

/// Buffers and framing for one connection.
#[derive(Default)]
pub(crate) struct Transport {
    framing: Option<Box<dyn Framing>>,
    /// Received, not yet decoded.
    wire: Vec<u8>,
    /// Decoded, not yet parsed into requests.
    plain: Vec<u8>,
}

impl Transport {
    /// Take in received bytes.
    pub(crate) fn receive(&mut self, bytes: &[u8]) -> Result<(), Broken> {
        self.wire.extend_from_slice(bytes);
        self.decode()
    }

    fn decode(&mut self) -> Result<(), Broken> {
        match self.framing.as_mut() {
            None => self.plain.append(&mut self.wire),
            Some(framing) => {
                while let Some(plain) =
                    framing.open(&mut self.wire).map_err(|_| Broken::BadFrame)?
                {
                    self.plain.extend(plain);
                }
            }
        }
        if self.wire.len() > MAX_PENDING_WIRE {
            return Err(Broken::Overflow);
        }
        Ok(())
    }

    /// The next complete request, if one has arrived.
    pub(crate) fn next_request(&mut self) -> Result<Option<Request>, ParseError> {
        http::parse(&mut self.plain)
    }

    /// Bytes to put on the wire for `message`.
    pub(crate) fn encode(&mut self, message: &[u8]) -> Vec<u8> {
        match self.framing.as_mut() {
            Some(framing) => framing.seal(message),
            None => message.to_vec(),
        }
    }

    /// Frame everything from now on. Call after encoding the M4 response:
    /// anything already received past the verifying request was sent
    /// under the new keys, so it is decoded again as frames.
    pub(crate) fn upgrade(&mut self, framing: Box<dyn Framing>) -> Result<(), Broken> {
        let mut early = mem::take(&mut self.plain);
        early.append(&mut self.wire);
        self.wire = early;
        self.framing = Some(framing);
        self.decode()
    }

    /// Whether the session framing is installed.
    pub(crate) fn is_framed(&self) -> bool {
        self.framing.is_some()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::http::Method;
    use lights_hap_pairing::BadFrame;

    /// HAP's frame layout without encryption: 2-byte little-endian length,
    /// payload, and a 16-byte tag that is all `0xAA`.
    #[derive(Default)]
    pub(crate) struct ClearFrames;

    pub(crate) const TAG: [u8; 16] = [0xAA; 16];

    pub(crate) fn frame(plaintext: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for chunk in plaintext.chunks(1024) {
            out.extend(u16::try_from(chunk.len()).unwrap().to_le_bytes());
            out.extend(chunk);
            out.extend(TAG);
        }
        out
    }

    /// Splits complete frames off the front of `buffer`.
    pub(crate) fn unframe(buffer: &mut Vec<u8>) -> Result<Option<Vec<u8>>, BadFrame> {
        let mut out = None::<Vec<u8>>;
        while buffer.len() >= 2 {
            let length = usize::from(u16::from_le_bytes([buffer[0], buffer[1]]));
            if buffer.len() < 2 + length + TAG.len() {
                break;
            }
            if buffer[2 + length..2 + length + TAG.len()] != TAG {
                return Err(BadFrame);
            }
            out.get_or_insert_default().extend(&buffer[2..2 + length]);
            buffer.drain(..2 + length + TAG.len());
        }
        Ok(out)
    }

    impl Framing for ClearFrames {
        fn seal(&mut self, plaintext: &[u8]) -> Vec<u8> {
            frame(plaintext)
        }
        fn open(&mut self, buffer: &mut Vec<u8>) -> Result<Option<Vec<u8>>, BadFrame> {
            unframe(buffer)
        }
    }

    const GET: &[u8] = b"GET /accessories HTTP/1.1\r\n\r\n";

    #[test]
    fn plaintext_until_upgraded_then_framed() {
        let mut transport = Transport::default();
        let verify = b"POST /pair-verify HTTP/1.1\r\nContent-Length: 2\r\n\r\nM3";
        // The controller pipelines a framed request right behind M3.
        let mut bytes = verify.to_vec();
        bytes.extend(frame(GET));
        transport.receive(&bytes).unwrap();
        let request = transport.next_request().unwrap().unwrap();
        assert_eq!(
            (request.method, request.body),
            (Method::Post, b"M3".to_vec())
        );
        assert_eq!(transport.encode(b"M4"), b"M4", "M4 goes out in plaintext");

        transport.upgrade(Box::new(ClearFrames)).unwrap();
        assert!(transport.is_framed());
        let request = transport.next_request().unwrap().unwrap();
        assert_eq!(request.path, "/accessories");
        assert_eq!(transport.encode(b"x"), frame(b"x"));
    }

    #[test]
    fn frames_split_across_reads_reassemble() {
        let mut transport = Transport::default();
        transport.upgrade(Box::new(ClearFrames)).unwrap();
        let wire = frame(GET);
        let (a, b) = wire.split_at(5);
        transport.receive(a).unwrap();
        assert_eq!(transport.next_request(), Ok(None));
        transport.receive(b).unwrap();
        assert!(transport.next_request().unwrap().is_some());
    }

    #[test]
    fn bad_frames_break_the_connection() {
        let mut transport = Transport::default();
        transport.upgrade(Box::new(ClearFrames)).unwrap();
        let mut wire = frame(GET);
        let last = wire.len() - 1;
        wire[last] ^= 1;
        assert_eq!(transport.receive(&wire), Err(Broken::BadFrame));
    }
}
