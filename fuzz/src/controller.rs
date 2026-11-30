//! A HomeKit controller's side of pair-verify and of the encrypted session
//! after it (HAP §5.7, pyhap `hap_handler.py` / `hap_crypto.py`), so targets
//! can reach the accessory code behind each step with bytes of their own.

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit};
use ed25519_dalek::{Signer, SigningKey};
use hkdf::Hkdf;
use lights_hap_pairing::{Handshake, Store, Verified};
use sha2::Sha512;
use x25519_dalek::{X25519_BASEPOINT_BYTES, x25519};

use crate::{hex_array, pyhap, tlv8, tlv8_get};

/// TLV8 tags (HAP table 5-6).
pub mod tag {
    pub const METHOD: u8 = 0x00;
    pub const IDENTIFIER: u8 = 0x01;
    pub const SALT: u8 = 0x02;
    pub const PUBLIC_KEY: u8 = 0x03;
    pub const PROOF: u8 = 0x04;
    pub const ENCRYPTED_DATA: u8 = 0x05;
    pub const STATE: u8 = 0x06;
    pub const ERROR: u8 = 0x07;
    pub const SIGNATURE: u8 = 0x0A;
}

/// HKDF-SHA-512 to a 32-byte key.
pub fn hkdf(secret: &[u8], salt: &[u8], info: &[u8]) -> [u8; 32] {
    let mut key = [0; 32];
    Hkdf::<Sha512>::new(Some(salt), secret)
        .expand(info, &mut key)
        .expect("32 bytes is a valid HKDF-SHA-512 length");
    key
}

/// A pairing message nonce: 4 zero bytes and the 8-byte label.
pub fn label_nonce(label: &[u8; 8]) -> [u8; 12] {
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(label);
    nonce
}

fn counter_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    nonce
}

/// ChaCha20-Poly1305 ciphertext ‖ tag.
pub fn seal(key: &[u8; 32], nonce: [u8; 12], aad: &[u8], plain: &[u8]) -> Vec<u8> {
    ChaCha20Poly1305::new(&(*key).into())
        .encrypt(&nonce.into(), Payload { msg: plain, aad })
        .expect("ChaCha20-Poly1305 seals anything this small")
}

fn open(aead: &ChaCha20Poly1305, nonce: [u8; 12], aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    aead.decrypt(&nonce.into(), Payload { msg: sealed, aad })
        .ok()
}

/// A controller with a long-term Ed25519 key.
pub struct Controller {
    pub id: String,
    key: SigningKey,
}

/// A pair-verify after M2, as the controller sees it.
pub struct Exchange {
    pub controller_public: [u8; 32],
    pub accessory_public: [u8; 32],
    pub shared: [u8; 32],
    pub key: [u8; 32],
}

impl Controller {
    /// The controller pyhap's vectors paired ([`crate::paired_store`]).
    pub fn paired() -> Self {
        let v = &pyhap()["pair_setup"];
        Self {
            id: v["controller_id"]
                .as_str()
                .expect("controller id")
                .to_owned(),
            key: SigningKey::from_bytes(&hex_array(&v["controller_seed"])),
        }
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.key.verifying_key().to_bytes()
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.key.sign(message).to_bytes()
    }

    /// Send a genuine pair-verify M1 and read M2. `None` if the accessory
    /// refused it.
    pub fn start(handshake: &mut Handshake, store: &Store) -> Option<Exchange> {
        let secret = [0x42; 32];
        let controller_public = x25519(secret, X25519_BASEPOINT_BYTES);
        let m1 = tlv8(&[(tag::STATE, &[1]), (tag::PUBLIC_KEY, &controller_public)]);
        let m2 = handshake.pair_verify(store, &m1).response;
        let accessory_public: [u8; 32] = tlv8_get(&m2, tag::PUBLIC_KEY)?.try_into().ok()?;
        let shared = x25519(secret, accessory_public);
        Some(Exchange {
            controller_public,
            accessory_public,
            shared,
            key: hkdf(
                &shared,
                b"Pair-Verify-Encrypt-Salt",
                b"Pair-Verify-Encrypt-Info",
            ),
        })
    }

    /// An M3 whose sealed sub-TLV is `plain`, sealed correctly.
    pub fn m3_sealed(exchange: &Exchange, plain: &[u8]) -> Vec<u8> {
        let sealed = seal(&exchange.key, label_nonce(b"PV-Msg03"), b"", plain);
        tlv8(&[(tag::STATE, &[3]), (tag::ENCRYPTED_DATA, &sealed)])
    }

    /// An M3 that names `id` and signs the exchange with this controller's key.
    pub fn m3_signed(&self, exchange: &Exchange, id: &[u8]) -> Vec<u8> {
        let message = [
            &exchange.controller_public[..],
            id,
            &exchange.accessory_public,
        ]
        .concat();
        let sub = tlv8(&[
            (tag::IDENTIFIER, id),
            (tag::SIGNATURE, &self.sign(&message)),
        ]);
        Self::m3_sealed(exchange, &sub)
    }

    /// A whole genuine pair-verify: the accessory's session and ours.
    pub fn verify(&self, store: &Store) -> Option<(Verified, Session)> {
        let mut handshake = Handshake::default();
        let exchange = Self::start(&mut handshake, store)?;
        let m3 = self.m3_signed(&exchange, self.id.as_bytes());
        let verified = handshake.pair_verify(store, &m3).verified?;
        Some((verified, Session::new(&exchange.shared)))
    }
}

/// The controller's end of a verified session: frames it sends and opens.
pub struct Session {
    write: ChaCha20Poly1305,
    read: ChaCha20Poly1305,
    sent: u64,
    received: u64,
}

impl Session {
    fn new(shared: &[u8; 32]) -> Self {
        let key = |info: &[u8]| ChaCha20Poly1305::new(&hkdf(shared, b"Control-Salt", info).into());
        Self {
            write: key(b"Control-Write-Encryption-Key"),
            read: key(b"Control-Read-Encryption-Key"),
            sent: 0,
            received: 0,
        }
    }

    /// One frame carrying all of `plain`, its length field saying so even
    /// when that is over HAP's 1024-byte limit (up to 65535).
    pub fn frame(&mut self, plain: &[u8]) -> Vec<u8> {
        let length = (plain.len() as u16).to_le_bytes();
        let sealed = self
            .write
            .encrypt(
                &counter_nonce(self.sent).into(),
                Payload {
                    msg: plain,
                    aad: &length,
                },
            )
            .expect("ChaCha20-Poly1305 seals anything this small");
        self.sent += 1;
        [&length[..], &sealed].concat()
    }

    /// The plaintext of every frame in `wire`, which must hold whole frames.
    pub fn open_all(&mut self, mut wire: &[u8]) -> Option<Vec<u8>> {
        let mut plain = Vec::new();
        while let [low, high, rest @ ..] = wire {
            let length = [*low, *high];
            let sealed = rest.get(..usize::from(u16::from_le_bytes(length)) + 16)?;
            plain.extend(open(
                &self.read,
                counter_nonce(self.received),
                &length,
                sealed,
            )?);
            self.received += 1;
            wire = &rest[sealed.len()..];
        }
        wire.is_empty().then_some(plain)
    }
}
