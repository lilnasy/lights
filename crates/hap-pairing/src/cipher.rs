//! The encrypted session after pair-verify (`hap_crypto.py` `HAPCrypto`).
//!
//! Each frame is a 2-byte little-endian plaintext length (at most 1024,
//! also the AAD), the ciphertext and a 16-byte tag. Each direction has its
//! own key and its own frame counter, which is the nonce.

use std::fmt;

use chacha20poly1305::ChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, Payload};

use crate::crypto::{self, counter_nonce, hkdf};
use crate::{BadFrame, Cipher};

/// Largest plaintext in one frame.
const MAX_FRAME: usize = 1024;
const LENGTH_BYTES: usize = 2;
const TAG_BYTES: usize = 16;

const SALT: &[u8] = b"Control-Salt";
/// Key for accessory → controller frames.
const READ_INFO: &[u8] = b"Control-Read-Encryption-Key";
/// Key for controller → accessory frames.
const WRITE_INFO: &[u8] = b"Control-Write-Encryption-Key";

/// One direction of the session: its key and how many frames it carried.
pub(crate) struct Direction {
    aead: ChaCha20Poly1305,
    frames: u64,
}

/// Prints the frame count only; never the key.
impl fmt::Debug for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Direction")
            .field("frames", &self.frames)
            .finish_non_exhaustive()
    }
}

impl Direction {
    fn new(key: &crypto::Key) -> Self {
        Self {
            aead: crypto::aead(key),
            frames: 0,
        }
    }

    fn next_nonce(&mut self) -> crypto::Nonce {
        let nonce = counter_nonce(self.frames);
        self.frames = self.frames.wrapping_add(1);
        nonce
    }
}

impl Cipher {
    /// The accessory's end of a session whose pair-verify shared secret is `shared`.
    pub(crate) fn accessory(shared: &[u8; 32]) -> Option<Self> {
        Some(Self {
            outbound: Direction::new(&hkdf(shared, SALT, READ_INFO)?),
            inbound: Direction::new(&hkdf(shared, SALT, WRITE_INFO)?),
        })
    }

    /// The controller's end, for tests.
    #[cfg(test)]
    pub(crate) fn controller(shared: &[u8; 32]) -> Option<Self> {
        Some(Self {
            outbound: Direction::new(&hkdf(shared, SALT, WRITE_INFO)?),
            inbound: Direction::new(&hkdf(shared, SALT, READ_INFO)?),
        })
    }
}

/// Encrypt `plaintext` as consecutive frames.
pub(crate) fn seal(direction: &mut Direction, plaintext: &[u8]) -> Vec<u8> {
    let frames = plaintext.len().div_ceil(MAX_FRAME);
    let mut out = Vec::with_capacity(plaintext.len() + frames * (LENGTH_BYTES + TAG_BYTES));
    for chunk in plaintext.chunks(MAX_FRAME) {
        let length = u16::try_from(chunk.len()).unwrap_or(u16::MAX).to_le_bytes();
        let nonce = direction.next_nonce();
        let payload = Payload {
            msg: chunk,
            aad: &length,
        };
        // ChaCha20-Poly1305 only refuses messages over 256 GiB.
        let Ok(sealed) = direction.aead.encrypt(&nonce.into(), payload) else {
            break;
        };
        out.extend_from_slice(&length);
        out.extend_from_slice(&sealed);
    }
    out
}

/// Decrypt every complete frame at the front of `buffer`, removing them.
pub(crate) fn open(
    direction: &mut Direction,
    buffer: &mut Vec<u8>,
) -> Result<Option<Vec<u8>>, BadFrame> {
    let mut plaintext: Option<Vec<u8>> = None;
    while let Some(frame) = take_frame(buffer)? {
        let nonce = direction.next_nonce();
        let payload = Payload {
            msg: &frame.sealed,
            aad: &frame.length,
        };
        let opened = direction
            .aead
            .decrypt(&nonce.into(), payload)
            .map_err(|_| BadFrame)?;
        plaintext
            .get_or_insert_with(Vec::new)
            .extend_from_slice(&opened);
    }
    Ok(plaintext)
}

/// One received frame, still sealed.
struct Frame {
    /// The little-endian plaintext length, which is also the AAD.
    length: [u8; LENGTH_BYTES],
    /// Ciphertext and tag.
    sealed: Vec<u8>,
}

/// Remove the first frame from `buffer` once all of it has arrived.
fn take_frame(buffer: &mut Vec<u8>) -> Result<Option<Frame>, BadFrame> {
    let Some(&length) = buffer.first_chunk::<LENGTH_BYTES>() else {
        return Ok(None);
    };
    let plain_bytes = usize::from(u16::from_le_bytes(length));
    if plain_bytes > MAX_FRAME {
        return Err(BadFrame);
    }
    let frame_bytes = LENGTH_BYTES + plain_bytes + TAG_BYTES;
    if buffer.len() < frame_bytes {
        return Ok(None);
    }
    let sealed = buffer.drain(..frame_bytes).skip(LENGTH_BYTES).collect();
    Ok(Some(Frame { length, sealed }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{array, hex, vectors};

    #[test]
    fn keys_and_frames_match_pyhap() {
        for case in vectors()["cipher"].as_array().unwrap() {
            let shared = array(&case["shared"]);
            assert_eq!(
                hkdf(&shared, SALT, READ_INFO).unwrap().to_vec(),
                hex(&case["read_key"])
            );
            assert_eq!(
                hkdf(&shared, SALT, WRITE_INFO).unwrap().to_vec(),
                hex(&case["write_key"])
            );
            let mut cipher = Cipher::accessory(&shared).unwrap();
            for message in case["outbound"].as_array().unwrap() {
                assert_eq!(cipher.seal(&hex(&message[0])), hex(&message[1]));
            }
            for message in case["inbound"].as_array().unwrap() {
                let mut buffer = hex(&message[1]);
                assert_eq!(cipher.open(&mut buffer), Ok(Some(hex(&message[0]))));
                assert!(buffer.is_empty());
            }
        }
    }

    #[test]
    fn waits_for_whole_frames_and_keeps_the_rest() {
        let case = &vectors()["cipher"][0];
        let mut cipher = Cipher::accessory(&array(&case["shared"])).unwrap();
        let first = hex(&case["inbound"][0][1]);
        let second = hex(&case["inbound"][1][1]);
        let mut buffer = Vec::new();
        for byte in &first[..first.len() - 1] {
            buffer.push(*byte);
            assert_eq!(cipher.open(&mut buffer), Ok(None));
        }
        buffer.push(*first.last().unwrap());
        buffer.extend_from_slice(&second[..5]);
        assert_eq!(
            cipher.open(&mut buffer),
            Ok(Some(hex(&case["inbound"][0][0])))
        );
        assert_eq!(buffer, second[..5]);
        buffer.extend_from_slice(&second[5..]);
        assert_eq!(
            cipher.open(&mut buffer),
            Ok(Some(hex(&case["inbound"][1][0])))
        );
    }

    #[test]
    fn rejects_tampering_reordering_and_oversized_frames() {
        let case = &vectors()["cipher"][0];
        let shared = array(&case["shared"]);
        let mut tampered = hex(&case["inbound"][0][1]);
        tampered[5] ^= 1;
        assert_eq!(
            Cipher::accessory(&shared).unwrap().open(&mut tampered),
            Err(BadFrame)
        );
        // The second frame first: wrong counter.
        let mut reordered = hex(&case["inbound"][1][1]);
        assert_eq!(
            Cipher::accessory(&shared).unwrap().open(&mut reordered),
            Err(BadFrame)
        );
        let mut oversized = vec![0x01, 0x04];
        assert_eq!(
            Cipher::accessory(&shared).unwrap().open(&mut oversized),
            Err(BadFrame)
        );
    }

    #[test]
    fn controller_and_accessory_ends_talk() {
        let mut accessory = Cipher::accessory(&[3; 32]).unwrap();
        let mut controller = Cipher::controller(&[3; 32]).unwrap();
        let request = vec![b'x'; 3000];
        let mut wire = controller.seal(&request);
        assert_eq!(wire.len(), 3000 + 3 * 18);
        assert_eq!(accessory.open(&mut wire), Ok(Some(request)));
        let mut wire = accessory.seal(b"");
        assert!(wire.is_empty());
        wire = accessory.seal(b"ok");
        assert_eq!(controller.open(&mut wire), Ok(Some(b"ok".to_vec())));
    }
}
