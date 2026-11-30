//! The bridge's long-term identity: generating one, signing with it, and
//! the setup values derived from it (Bonjour `sh`, the `X-HM://` URI).

use std::io;

use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha512};

use crate::Identity;
use crate::crypto;
use crate::encoding::{base36, base64};

/// Setup codes HAP forbids because they are trivial to guess.
const DISALLOWED_CODES: [u32; 12] = [
    0, 11_111_111, 22_222_222, 33_333_333, 44_444_444, 55_555_555, 66_666_666, 77_777_777,
    88_888_888, 99_999_999, 12_345_678, 87_654_321,
];
const CODES: u32 = 100_000_000;
/// The largest multiple of [`CODES`] below 2^32: draws above it would bias the code.
const UNBIASED_DRAWS: u32 = 42 * CODES;
/// The setup URI's flags field: reachable over IP.
const IP_FLAG: u64 = 2;

/// The Ed25519 public key for `seed`.
pub(crate) fn public_key(seed: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

impl Identity {
    /// Sign `message` with the long-term key.
    pub(crate) fn sign(&self, message: &[u8]) -> [u8; 64] {
        SigningKey::from_bytes(&self.seed).sign(message).to_bytes()
    }

    /// The secret seed, for the store file only.
    pub(crate) fn seed(&self) -> &[u8; 32] {
        &self.seed
    }
}

/// A fresh random identity.
pub(crate) fn generate() -> io::Result<Identity> {
    let device = crypto::random::<6>().ok_or_else(no_randomness)?;
    Ok(Identity {
        device_id: device_id(device),
        seed: crypto::random().ok_or_else(no_randomness)?,
        setup_code: random_setup_code()?,
        setup_id: random_setup_id()?,
    })
}

fn no_randomness() -> io::Error {
    io::Error::other("lights-hap-pairing: the OS random source failed")
}

/// `XX:XX:XX:XX:XX:XX`, uppercase like pyhap's.
fn device_id(bytes: [u8; 6]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn random_setup_code() -> io::Result<String> {
    for _ in 0..64 {
        let draw = u32::from_be_bytes(crypto::random().ok_or_else(no_randomness)?);
        if let Some(code) = setup_code(draw) {
            return Ok(code);
        }
    }
    Err(no_randomness())
}

/// The setup code for a uniform random `draw`, or `None` to draw again.
fn setup_code(draw: u32) -> Option<String> {
    if draw >= UNBIASED_DRAWS {
        return None;
    }
    let n = draw % CODES;
    if DISALLOWED_CODES.contains(&n) {
        return None;
    }
    Some(format!(
        "{:03}-{:02}-{:03}",
        n / 100_000,
        n / 1_000 % 100,
        n % 1_000
    ))
}

fn random_setup_id() -> io::Result<String> {
    let mut id = String::new();
    for _ in 0..8 {
        // 252 = 7 × 36: larger bytes would bias the alphabet.
        let bytes: [u8; 16] = crypto::random().ok_or_else(no_randomness)?;
        for byte in bytes.into_iter().filter(|byte| *byte < 252) {
            if id.len() == 4 {
                return Ok(id);
            }
            id.push(alphanumeric(byte % 36));
        }
    }
    if id.len() == 4 {
        Ok(id)
    } else {
        Err(no_randomness())
    }
}

fn alphanumeric(value: u8) -> char {
    char::from_digit(u32::from(value), 36)
        .unwrap_or('0')
        .to_ascii_uppercase()
}

/// The setup code's eight digits as a number, if it is `XXX-XX-XXX`.
pub(crate) fn setup_code_number(code: &str) -> Option<u32> {
    let groups: Vec<&str> = code.split('-').collect();
    let lengths: Vec<usize> = groups.iter().map(|group| group.len()).collect();
    if lengths != [3, 2, 3] || !groups.concat().chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    groups.concat().parse().ok()
}

/// Whether `id` is six colon-separated hex bytes.
pub(crate) fn is_device_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split(':').collect();
    parts.len() == 6
        && parts
            .iter()
            .all(|part| part.len() == 2 && part.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Whether `id` is four characters of `0-9A-Z`.
pub(crate) fn is_setup_id(id: &str) -> bool {
    id.len() == 4
        && id
            .chars()
            .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
}

/// Bonjour `sh` (`accessory_driver.py` `_setup_hash`).
pub(crate) fn setup_hash(identity: &Identity) -> String {
    let digest = Sha512::new()
        .chain_update(identity.setup_id.as_bytes())
        .chain_update(identity.device_id.as_bytes())
        .finalize();
    base64(digest.get(..4).unwrap_or_default())
}

/// The QR payload (`accessory.py` `xhm_uri`): version 0, `category`, the IP
/// flag and the setup code, in base36, then the setup id.
pub(crate) fn setup_uri(identity: &Identity, category: u8) -> String {
    let code = setup_code_number(&identity.setup_code).unwrap_or(0);
    let payload = (u64::from(category) << 31) | (IP_FLAG << 27) | u64::from(code & 0x07FF_FFFF);
    format!("X-HM://{:0>9}{}", base36(payload), identity.setup_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{hex, identity, vectors};

    #[test]
    fn public_key_and_setup_values_match_pyhap() {
        let id = identity();
        assert_eq!(
            id.public_key().to_vec(),
            hex(&vectors()["identity"]["public_key"])
        );
        let setup = &vectors()["setup"];
        assert_eq!(id.setup_hash(), setup["sh"]);
        assert_eq!(id.setup_uri(2), setup["uri_bridge"]);
        assert_eq!(id.setup_uri(5), setup["uri_lightbulb"]);
    }

    #[test]
    fn generated_identities_are_well_formed_and_distinct() {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        for id in [&a, &b] {
            assert!(is_device_id(&id.device_id) && id.device_id == id.device_id.to_uppercase());
            let code = setup_code_number(&id.setup_code).unwrap();
            assert!(!DISALLOWED_CODES.contains(&code));
            assert!(is_setup_id(&id.setup_id));
        }
        assert_ne!(a.seed, b.seed);
        assert_ne!(a.device_id, b.device_id);
    }

    #[test]
    fn setup_codes_avoid_bias_and_trivial_codes() {
        assert_eq!(setup_code(48_291_375).as_deref(), Some("482-91-375"));
        assert_eq!(setup_code(CODES + 5).as_deref(), Some("000-00-005"));
        assert_eq!(setup_code(12_345_678), None);
        assert_eq!(setup_code(3 * CODES), None);
        assert_eq!(setup_code(UNBIASED_DRAWS), None);
        assert_eq!(setup_code(UNBIASED_DRAWS - 1), None); // 999-99-999
        assert_eq!(
            setup_code(UNBIASED_DRAWS - 2).as_deref(),
            Some("999-99-998")
        );
    }

    #[test]
    fn validates_formats() {
        assert_eq!(setup_code_number("031-45-154"), Some(3_145_154));
        assert_eq!(setup_code_number("03145154"), None);
        assert_eq!(setup_code_number("031-45-15a"), None);
        assert!(is_device_id("1A:2B:3C:4D:5E:6F"));
        assert!(!is_device_id("1A:2B:3C:4D:5E"));
        assert!(!is_setup_id("7k2q"));
    }
}
