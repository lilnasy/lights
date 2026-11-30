//! The 6699 frame of protocol 3.5: a clear header, then the payload sealed
//! with AES-128-GCM, the header's bytes 4..18 authenticated alongside it.
//!
//! ```text
//! 00 00 66 99 | 00 00 | seqno u32 | command u32 | length u32 | IV[12] | ciphertext | tag[16] | 00 00 99 66
//! ```
//! `length` covers IV, ciphertext and tag. Spec: `docs/research/tuya.md` § Frame
//! (tinytuya `core/message_helper.py`).

use std::fmt;

use crate::crypto::{self, CryptoError, IV_LEN, Key, TAG_LEN};

const PREFIX: [u8; 4] = [0x00, 0x00, 0x66, 0x99];
const SUFFIX: [u8; 4] = [0x00, 0x00, 0x99, 0x66];
/// Prefix, two reserved bytes, seqno, command, length.
const HEADER_LEN: usize = 18;
/// Longest sealed body accepted. Real frames stay under 300 bytes; a larger
/// length field means the stream is corrupt.
const MAX_BODY: usize = 4096;

// `Command` and `Frame` are `pub` only so `fuzzing` can re-export them.

/// A Tuya command number (tinytuya `core/command_types.py`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command(pub u32);

impl Command {
    /// Client opens the session handshake with its nonce.
    pub(crate) const SESSION_START: Self = Self(0x03);
    /// Bulb answers with its nonce and proof of the local key.
    pub(crate) const SESSION_RESPONSE: Self = Self(0x04);
    /// Client proves the local key; the session key is in use afterwards.
    pub(crate) const SESSION_FINISH: Self = Self(0x05);
    /// Unprompted status push from the bulb.
    /// The driver reads every bulb frame for data points, whatever its command.
    #[cfg(test)]
    pub(crate) const STATUS: Self = Self(0x08);
    /// Keep-alive, both directions.
    pub(crate) const HEARTBEAT: Self = Self(0x09);
    /// Set data points (`CONTROL_NEW`).
    pub(crate) const CONTROL: Self = Self(0x0d);
    /// Ask for every data point (`DP_QUERY_NEW`).
    pub(crate) const QUERY: Self = Self(0x10);
}

/// One frame with its payload in the clear.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Sender's message counter. The bulb keeps its own, so replies are
    /// never matched to requests by it.
    pub seqno: u32,
    /// What the frame is.
    pub command: Command,
    /// Decrypted payload.
    pub payload: Vec<u8>,
}

/// Why bytes are not a valid frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameError {
    /// Fewer bytes than the header announces.
    Truncated,
    /// Not a 6699 frame (e.g. an older 55AA device).
    BadPrefix,
    /// The trailer is not `00 00 99 66`.
    BadSuffix,
    /// The length field is out of range.
    BadLength,
    /// The tag did not verify: wrong key, or corrupted data.
    Forged,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Truncated => "truncated frame",
            Self::BadPrefix => "not a protocol 3.5 frame",
            Self::BadSuffix => "frame trailer is corrupt",
            Self::BadLength => "frame length is out of range",
            Self::Forged => "frame failed authentication (wrong key?)",
        })
    }
}

/// The parsed clear header.
struct Header {
    seqno: u32,
    command: Command,
    body_len: usize,
}

/// A frame cut at its seams.
struct Parts<'a> {
    /// Header bytes 4..18, authenticated with the body.
    aad: &'a [u8],
    /// IV, ciphertext and tag.
    body: &'a [u8],
}

/// `frame` sealed under `key` with the given IV (random in production).
pub(crate) fn seal(key: &Key, frame: &Frame, iv: [u8; IV_LEN]) -> Result<Vec<u8>, FrameError> {
    let body_len = IV_LEN + frame.payload.len() + TAG_LEN;
    let length = u32::try_from(body_len)
        .ok()
        .filter(|_| body_len <= MAX_BODY)
        .ok_or(FrameError::BadLength)?;
    let aad = associated_data(frame.seqno, frame.command, length);
    let mut sealed = frame.payload.clone();
    let tag = crypto::seal(key, &iv, &aad, &mut sealed).map_err(|_| FrameError::BadLength)?;
    let mut out = Vec::with_capacity(HEADER_LEN + body_len + SUFFIX.len());
    for part in [&PREFIX[..], &aad, &iv, &sealed, &tag, &SUFFIX] {
        out.extend_from_slice(part);
    }
    Ok(out)
}

/// Exactly one whole frame, decrypted with `key`.
pub(crate) fn open(key: &Key, bytes: &[u8]) -> Result<Frame, FrameError> {
    let header = parse_header(bytes)?;
    let Parts { aad, body } = split_frame(bytes, header.body_len)?;
    let (iv, sealed) = body
        .split_first_chunk::<IV_LEN>()
        .ok_or(FrameError::BadLength)?;
    let (ciphertext, tag) = sealed
        .split_last_chunk::<TAG_LEN>()
        .ok_or(FrameError::BadLength)?;
    let mut payload = ciphertext.to_vec();
    crypto::open(key, iv, aad, &mut payload, tag).map_err(|CryptoError| FrameError::Forged)?;
    Ok(Frame {
        seqno: header.seqno,
        command: header.command,
        payload,
    })
}

/// The authenticated header bytes (4..18) and the sealed body of exactly one
/// frame, once its trailer checks out.
fn split_frame(bytes: &[u8], body_len: usize) -> Result<Parts<'_>, FrameError> {
    let (header, rest) = bytes
        .split_at_checked(HEADER_LEN)
        .ok_or(FrameError::Truncated)?;
    let (body, suffix) = rest
        .split_at_checked(body_len)
        .ok_or(FrameError::Truncated)?;
    if suffix.len() < SUFFIX.len() {
        return Err(FrameError::Truncated);
    }
    if suffix != SUFFIX {
        return Err(FrameError::BadSuffix);
    }
    let aad = header.get(PREFIX.len()..).ok_or(FrameError::Truncated)?;
    Ok(Parts { aad, body })
}

/// Takes the next whole frame off the front of a TCP receive buffer.
/// Bytes before a frame prefix are discarded. `Ok(None)` means more bytes
/// are needed.
pub(crate) fn split_next(buffer: &mut Vec<u8>) -> Result<Option<Vec<u8>>, FrameError> {
    skip_to_prefix(buffer);
    if buffer.len() < HEADER_LEN {
        return Ok(None);
    }
    let total = HEADER_LEN + parse_header(buffer)?.body_len + SUFFIX.len();
    if buffer.len() < total {
        return Ok(None);
    }
    let rest = buffer.split_off(total);
    Ok(Some(std::mem::replace(buffer, rest)))
}

fn skip_to_prefix(buffer: &mut Vec<u8>) {
    let start = buffer
        .windows(PREFIX.len())
        .position(|window| window == PREFIX)
        // Keep a tail that may be the start of a prefix still arriving.
        .unwrap_or_else(|| buffer.len().saturating_sub(PREFIX.len() - 1));
    buffer.drain(..start);
}

fn parse_header(bytes: &[u8]) -> Result<Header, FrameError> {
    if !bytes.starts_with(&PREFIX) {
        return Err(FrameError::BadPrefix);
    }
    let field = |at: usize| {
        bytes
            .get(at..at + 4)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_be_bytes)
            .ok_or(FrameError::Truncated)
    };
    let body_len = usize::try_from(field(14)?).map_err(|_| FrameError::BadLength)?;
    if !(IV_LEN + TAG_LEN..=MAX_BODY).contains(&body_len) {
        return Err(FrameError::BadLength);
    }
    Ok(Header {
        seqno: field(6)?,
        command: Command(field(10)?),
        body_len,
    })
}

/// Header bytes 4..18: reserved, seqno, command, length.
fn associated_data(seqno: u32, command: Command, length: u32) -> Vec<u8> {
    let mut aad = Vec::with_capacity(HEADER_LEN - PREFIX.len());
    aad.extend_from_slice(&[0, 0]);
    aad.extend_from_slice(&seqno.to_be_bytes());
    aad.extend_from_slice(&command.0.to_be_bytes());
    aad.extend_from_slice(&length.to_be_bytes());
    aad
}

#[cfg(test)]
mod tests {
    //! Vectors: `tinytuya_vectors.json` (see `crate::vectors`).
    use super::*;
    use crate::vectors::{self, hex};

    fn session_key() -> Key {
        vectors::key(&vectors::get()["handshake"]["session_key"])
    }

    #[test]
    fn seals_control_exactly_like_tinytuya() {
        let all = vectors::get();
        let control = &all["control"];
        let frame = Frame {
            seqno: 3,
            command: Command::CONTROL,
            payload: [
                &b"3.5"[..],
                &[0; 12],
                control["payload"].as_str().unwrap().as_bytes(),
            ]
            .concat(),
        };
        let iv = vectors::iv(&all["handshake"]["client_iv"]);
        assert_eq!(
            seal(&session_key(), &frame, iv).unwrap(),
            hex(&control["frame"])
        );
    }

    #[test]
    fn opens_bulb_frames_from_tinytuya() {
        let all = vectors::get();
        let push = &all["inbound"][0];
        let frame = open(&session_key(), &hex(&push["frame"])).unwrap();
        assert_eq!(frame.seqno, 0x65);
        assert_eq!(frame.command, Command::STATUS);
        assert!(frame.payload.starts_with(&[0, 0, 0, 0, b'3', b'.', b'5']));
    }

    #[test]
    fn rejects_damage() {
        let bytes = hex(&vectors::get()["inbound"][0]["frame"]);
        let key = session_key();
        let mut forged = bytes.clone();
        forged[40] ^= 1;
        assert_eq!(open(&key, &forged), Err(FrameError::Forged));
        let mut reheadered = bytes.clone();
        reheadered[9] ^= 1; // seqno is authenticated
        assert_eq!(open(&key, &reheadered), Err(FrameError::Forged));
        assert_eq!(open(&Key::new([0; 16]), &bytes), Err(FrameError::Forged));
        assert_eq!(
            open(&key, &bytes[..bytes.len() - 1]),
            Err(FrameError::Truncated)
        );
        assert_eq!(open(&key, &bytes[1..]), Err(FrameError::BadPrefix));
        let mut tail = bytes.clone();
        tail.push(0);
        assert_eq!(open(&key, &tail), Err(FrameError::BadSuffix));
    }

    #[test]
    fn splits_a_stream_into_frames() {
        let all = vectors::get();
        let first = hex(&all["inbound"][0]["frame"]);
        let second = hex(&all["inbound"][1]["frame"]);
        let mut buffer = [&b"junk"[..], &first, &second[..10]].concat();
        assert_eq!(split_next(&mut buffer), Ok(Some(first)));
        assert_eq!(split_next(&mut buffer), Ok(None));
        buffer.extend_from_slice(&second[10..]);
        assert_eq!(split_next(&mut buffer), Ok(Some(second)));
        assert!(buffer.is_empty());
    }

    #[test]
    fn keeps_a_partial_prefix_while_resyncing() {
        let mut buffer = b"garbage\x00\x00\x66".to_vec();
        assert_eq!(split_next(&mut buffer), Ok(None));
        assert_eq!(buffer, b"\x00\x00\x66");
    }

    #[test]
    fn refuses_absurd_lengths() {
        let mut buffer = [&PREFIX[..], &[0; 10], &[0xff, 0xff, 0xff, 0xff]].concat();
        assert_eq!(split_next(&mut buffer), Err(FrameError::BadLength));
    }
}
