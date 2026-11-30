//! The session-key handshake (commands 3, 4, 5; tinytuya
//! `XenonDevice._negotiate_session_key*`). Both sides prove they hold the
//! local key, then every later frame is sealed under a key derived from the
//! two nonces, so a captured session cannot be replayed.

use std::fmt;

use crate::crypto::{self, IV_LEN, Key, MAC_LEN};

/// Length of each side's nonce.
pub(crate) const NONCE_LEN: usize = 16;

/// The client side of one handshake.
pub(crate) struct Handshake {
    local_key: Key,
    local_nonce: [u8; NONCE_LEN],
}

/// The handshake went through.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Established {
    /// Payload of the closing command 5.
    pub(crate) finish: [u8; MAC_LEN],
    /// The key every later frame is sealed with.
    pub(crate) session_key: Key,
}

/// Why the bulb's command-4 response was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HandshakeError {
    /// Shorter than nonce + proof.
    Short,
    /// The bulb's proof does not match our local key.
    WrongKey,
    /// The crypto library refused an operation.
    Crypto,
}

impl fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Short => "handshake response too short",
            Self::WrongKey => "handshake proof did not verify (wrong local key?)",
            Self::Crypto => "handshake crypto failed",
        })
    }
}

impl From<crypto::CryptoError> for HandshakeError {
    fn from(_: crypto::CryptoError) -> Self {
        Self::Crypto
    }
}

/// Shows nothing secret.
impl fmt::Debug for Handshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handshake").finish_non_exhaustive()
    }
}

impl Handshake {
    /// A handshake proving `local_key`, opened with a fresh random nonce.
    pub(crate) const fn new(local_key: Key, local_nonce: [u8; NONCE_LEN]) -> Self {
        Self {
            local_key,
            local_nonce,
        }
    }

    /// Payload of the opening command 3.
    pub(crate) const fn start(&self) -> &[u8; NONCE_LEN] {
        &self.local_nonce
    }

    /// Checks the bulb's command-4 body (`remote_nonce ‖ HMAC(local_key,
    /// local_nonce)`, return code already removed) and derives the session.
    pub(crate) fn finish(&self, response: &[u8]) -> Result<Established, HandshakeError> {
        let (remote_nonce, rest) = response
            .split_first_chunk::<NONCE_LEN>()
            .ok_or(HandshakeError::Short)?;
        let proof = rest.get(..MAC_LEN).ok_or(HandshakeError::Short)?;
        crypto::verify_mac(&self.local_key, &self.local_nonce, proof)
            .map_err(|_| HandshakeError::WrongKey)?;
        Ok(Established {
            finish: crypto::mac(&self.local_key, remote_nonce)?,
            session_key: self.derive(remote_nonce)?,
        })
    }

    /// AES-GCM-encrypt `local ⊕ remote` under the local key with IV =
    /// `local_nonce[..12]`, keeping the ciphertext and dropping the tag.
    fn derive(&self, remote_nonce: &[u8; NONCE_LEN]) -> Result<Key, HandshakeError> {
        let mut mixed = self.local_nonce;
        for (byte, remote) in mixed.iter_mut().zip(remote_nonce) {
            *byte ^= remote;
        }
        let iv = self
            .local_nonce
            .first_chunk::<IV_LEN>()
            .ok_or(HandshakeError::Crypto)?;
        crypto::seal(&self.local_key, iv, &[], &mut mixed)?;
        Ok(Key::new(mixed))
    }
}

#[cfg(test)]
mod tests {
    //! The byte-exact handshake against tinytuya is in `crate::vectors`.
    use super::*;
    use crate::frame;
    use crate::message::Reply;
    use crate::vectors::{self, array, hex, key};

    fn response_body() -> Vec<u8> {
        let all = vectors::get();
        let frame = frame::open(&key(&all["key"]), &hex(&all["handshake"]["response"])).unwrap();
        Reply::parse(&frame.payload).body.to_vec()
    }

    fn handshake(local_key: Key) -> Handshake {
        Handshake::new(
            local_key,
            array(&vectors::get()["handshake"]["local_nonce"]),
        )
    }

    #[test]
    fn derives_tinytuyas_session_key() {
        let all = vectors::get();
        let established = handshake(key(&all["key"]))
            .finish(&response_body())
            .unwrap();
        assert_eq!(
            established.session_key,
            key(&all["handshake"]["session_key"])
        );
    }

    #[test]
    fn refuses_a_bulb_with_another_key() {
        let result = handshake(Key::new(*b"some-other-key!!")).finish(&response_body());
        assert_eq!(result, Err(HandshakeError::WrongKey));
    }

    #[test]
    fn refuses_short_responses() {
        let all = vectors::get();
        let body = response_body();
        let hs = handshake(key(&all["key"]));
        assert_eq!(hs.finish(&body[..47]), Err(HandshakeError::Short));
        assert_eq!(hs.finish(&body[..10]), Err(HandshakeError::Short));
    }

    #[test]
    fn debug_shows_no_secret() {
        assert_eq!(
            format!("{:?}", handshake(Key::new([1; 16]))),
            "Handshake { .. }"
        );
    }
}
