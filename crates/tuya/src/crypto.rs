//! The three primitives protocol 3.5 is built from: AES-128-GCM, HMAC-SHA256
//! and fresh randomness. Keys are wrapped so they never reach a log.

use std::fmt;

use aes_gcm::Aes128Gcm;
use aes_gcm::aead::{AeadInOut, KeyInit, Nonce, Tag as GcmTag};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Length of an AES-GCM nonce ("IV" in tinytuya).
pub(crate) const IV_LEN: usize = 12;
/// Length of an AES-GCM authentication tag.
pub(crate) const TAG_LEN: usize = 16;
/// Length of an HMAC-SHA256 output.
pub(crate) const MAC_LEN: usize = 32;

// `pub` only so `fuzzing` can re-export it.
/// An AES-128 key: a bulb's local key, a session key or the discovery key.
#[derive(Clone, PartialEq, Eq)]
pub struct Key([u8; 16]);

impl Key {
    /// Wraps raw key bytes.
    pub const fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// The raw bytes, for key derivation only.
    pub(crate) const fn bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

/// Keys are secrets: never printed.
impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(..)")
    }
}

/// A cryptographic operation failed: a forged or corrupted message, or no
/// randomness available from the OS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CryptoError;

/// Encrypts `data` in place and returns the tag.
pub(crate) fn seal(
    key: &Key,
    iv: &[u8; IV_LEN],
    aad: &[u8],
    data: &mut [u8],
) -> Result<[u8; TAG_LEN], CryptoError> {
    let tag = cipher(key)
        .encrypt_inout_detached(&Nonce::<Aes128Gcm>::from(*iv), aad, data.into())
        .map_err(|_| CryptoError)?;
    Ok(tag.into())
}

/// Decrypts `data` in place if `tag` authenticates it and `aad`.
pub(crate) fn open(
    key: &Key,
    iv: &[u8; IV_LEN],
    aad: &[u8],
    data: &mut [u8],
    tag: &[u8; TAG_LEN],
) -> Result<(), CryptoError> {
    cipher(key)
        .decrypt_inout_detached(
            &Nonce::<Aes128Gcm>::from(*iv),
            aad,
            data.into(),
            &GcmTag::<Aes128Gcm>::from(*tag),
        )
        .map_err(|_| CryptoError)
}

/// HMAC-SHA256 of `data` under `key`.
pub(crate) fn mac(key: &Key, data: &[u8]) -> Result<[u8; MAC_LEN], CryptoError> {
    Ok(hmac(key)?.chain_update(data).finalize().into_bytes().into())
}

/// Whether `proof` is the HMAC-SHA256 of `data` under `key` (constant time).
pub(crate) fn verify_mac(key: &Key, data: &[u8], proof: &[u8]) -> Result<(), CryptoError> {
    hmac(key)?
        .chain_update(data)
        .verify_slice(proof)
        .map_err(|_| CryptoError)
}

/// `N` bytes from the OS random source, for nonces and IVs.
pub(crate) fn random<const N: usize>() -> Result<[u8; N], CryptoError> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|_| CryptoError)?;
    Ok(bytes)
}

fn cipher(key: &Key) -> Aes128Gcm {
    Aes128Gcm::new(&(*key.bytes()).into())
}

fn hmac(key: &Key) -> Result<Hmac<Sha256>, CryptoError> {
    <Hmac<Sha256> as KeyInit>::new_from_slice(key.bytes()).map_err(|_| CryptoError)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: Key = Key::new(*b"dummy-key-16byte");

    #[test]
    fn debug_hides_the_key() {
        assert_eq!(format!("{KEY:?}"), "Key(..)");
    }

    #[test]
    fn tampering_is_detected() {
        let iv = [7u8; IV_LEN];
        let mut data = *b"hello bulb";
        let tag = seal(&KEY, &iv, b"aad", &mut data).unwrap();
        let mut forged = data;
        forged[0] ^= 1;
        assert_eq!(open(&KEY, &iv, b"aad", &mut forged, &tag), Err(CryptoError));
        assert_eq!(
            open(&KEY, &iv, b"other", &mut data.clone(), &tag),
            Err(CryptoError)
        );
        open(&KEY, &iv, b"aad", &mut data, &tag).unwrap();
        assert_eq!(&data, b"hello bulb");
    }

    #[test]
    fn macs_verify_only_their_own_data() {
        let proof = mac(&KEY, b"nonce").unwrap();
        assert_eq!(verify_mac(&KEY, b"nonce", &proof), Ok(()));
        assert_eq!(verify_mac(&KEY, b"other", &proof), Err(CryptoError));
    }

    #[test]
    fn randomness_differs() {
        assert_ne!(random::<16>().unwrap(), random::<16>().unwrap());
    }
}
