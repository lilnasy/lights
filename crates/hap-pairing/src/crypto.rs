//! The primitives pairing is built from, with HAP's conventions baked in:
//! HKDF-SHA-512 to 32-byte keys, ChaCha20-Poly1305 with HAP's nonces, and
//! strict Ed25519 verification.

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit};
use ed25519_dalek::{Signature, VerifyingKey};
use hkdf::Hkdf;
use sha2::Sha512;

/// A 32-byte symmetric key.
pub(crate) type Key = [u8; 32];

/// A 12-byte ChaCha20-Poly1305 nonce.
pub(crate) type Nonce = [u8; 12];

/// HKDF-SHA-512 of `secret` to one 32-byte key (`hap_crypto.hap_hkdf`).
pub(crate) fn hkdf(secret: &[u8], salt: &[u8], info: &[u8]) -> Option<Key> {
    let mut key = [0u8; 32];
    Hkdf::<Sha512>::new(Some(salt), secret)
        .expand(info, &mut key)
        .ok()?;
    Some(key)
}

/// A pairing message nonce: the 8-byte ASCII label (`PS-Msg05`...) left-padded with zeros.
pub(crate) fn label_nonce(label: &[u8; 8]) -> Nonce {
    let [a, b, c, d, e, f, g, h] = *label;
    [0, 0, 0, 0, a, b, c, d, e, f, g, h]
}

/// A session frame nonce: 4 zero bytes and the little-endian frame counter.
pub(crate) fn counter_nonce(counter: u64) -> Nonce {
    let [a, b, c, d, e, f, g, h] = counter.to_le_bytes();
    [0, 0, 0, 0, a, b, c, d, e, f, g, h]
}

/// A ChaCha20-Poly1305 instance for `key`.
pub(crate) fn aead(key: &Key) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(&(*key).into())
}

/// Encrypt and authenticate `plaintext` (ciphertext ‖ 16-byte tag).
pub(crate) fn seal(key: &Key, nonce: Nonce, aad: &[u8], plaintext: &[u8]) -> Option<Vec<u8>> {
    aead(key)
        .encrypt(
            &nonce.into(),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .ok()
}

/// Authenticate and decrypt `sealed`; `None` when it was tampered with.
pub(crate) fn open(key: &Key, nonce: Nonce, aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    aead(key)
        .decrypt(&nonce.into(), Payload { msg: sealed, aad })
        .ok()
}

/// Whether `signature` is `public_key`'s Ed25519 signature of `message`.
pub(crate) fn verify(public_key: &[u8; 32], message: &[u8], signature: &[u8]) -> bool {
    let Ok(key) = VerifyingKey::from_bytes(public_key) else {
        return false;
    };
    let Ok(signature) = Signature::from_slice(signature) else {
        return false;
    };
    key.verify_strict(message, &signature).is_ok()
}

/// `N` bytes from the operating system's CSPRNG.
pub(crate) fn random<const N: usize>() -> Option<[u8; N]> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes)
}

/// Compare secrets without an early exit that would leak where they differ.
pub(crate) fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonces_follow_hap_crypto() {
        assert_eq!(&label_nonce(b"PS-Msg05"), b"\0\0\0\0PS-Msg05");
        assert_eq!(counter_nonce(0x0102), [0, 0, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn sealed_messages_open_only_unchanged() {
        let key = [7u8; 32];
        let nonce = label_nonce(b"PV-Msg02");
        let mut sealed = seal(&key, nonce, b"", b"hello").unwrap();
        assert_eq!(open(&key, nonce, b"", &sealed).unwrap(), b"hello");
        sealed[0] ^= 1;
        assert_eq!(open(&key, nonce, b"", &sealed), None);
    }

    #[test]
    fn compares_secrets() {
        assert!(same_secret(b"abc", b"abc"));
        assert!(!same_secret(b"abc", b"abd"));
        assert!(!same_secret(b"abc", b"ab"));
    }
}
