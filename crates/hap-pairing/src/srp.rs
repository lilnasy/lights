//! SRP-6a, accessory (server) side, as pair-setup uses it: the RFC 5054
//! 3072-bit group (g = 5), SHA-512, username `Pair-Setup`, the setup code
//! (with its dashes) as the password.
//!
//! Byte conventions follow pyhap's `hsrp.py`, which Apple Home pairs with:
//! `k` and `u` hash values padded to 384 bytes; `B` is sent and hashed
//! without leading zeros; `A` is hashed exactly as received; the session key
//! `K = H(S)` hashes `S` without leading zeros. One deliberate difference:
//! `K` is always the full 64-byte digest (pyhap drops a leading zero byte).
//!
//! All modular exponentiation is constant time (crypto-bigint).

use std::sync::LazyLock;

use crypto_bigint::modular::{FixedMontyForm, FixedMontyParams};
use crypto_bigint::zeroize::Zeroize;
use crypto_bigint::{Odd, U256, U512, U3072};
use sha2::{Digest, Sha512};

use crate::crypto::same_secret;

const LIMBS: usize = U3072::LIMBS;
/// Bytes in a group element.
const ELEMENT_BYTES: usize = 384;
const USERNAME: &[u8] = b"Pair-Setup";
const GENERATOR: u8 = 5;
/// RFC 5054 appendix A, 3072-bit group.
const MODULUS: Odd<U3072> = Odd::<U3072>::from_be_hex(concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74",
    "020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437",
    "4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF05",
    "98DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB",
    "9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B",
    "E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF695581718",
    "3995497CEA956AE515D2261898FA051015728E5A8AAAC42DAD33170D04507A33",
    "A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7",
    "ABF5AE8CDB0933D71E8C94E04A25619DCEE3D2261AD2EE6BF12FFA06D98A0864",
    "D87602733EC86A64521F2B18177B200CBBE117577A615D6C770988C0BAD946E2",
    "08E24FA074E5AB3143DB5BFCE0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF",
));

type Element = FixedMontyForm<LIMBS>;

/// The group constants every exchange shares.
struct Group {
    params: FixedMontyParams<LIMBS>,
    g: Element,
    /// The multiplier `k = H(N ‖ PAD(g))`.
    k: Element,
    /// `H(N) xor H(g)`, the first input of the proof `M1`.
    group_hash: [u8; 64],
}

static GROUP: LazyLock<Group> = LazyLock::new(|| {
    let params = FixedMontyParams::new_vartime(MODULUS);
    let n = MODULUS.to_be_bytes();
    let mut g_padded = [0u8; ELEMENT_BYTES];
    if let Some(last) = g_padded.last_mut() {
        *last = GENERATOR;
    }
    let k = U512::from_be_slice(&sha512(&[n.as_slice(), &g_padded]));
    let (h_n, h_g) = (sha512(&[n.as_slice()]), sha512(&[&[GENERATOR]]));
    let mut group_hash = [0u8; 64];
    for ((out, x), y) in group_hash.iter_mut().zip(h_n).zip(h_g) {
        *out = x ^ y;
    }
    Group {
        g: Element::new(&U3072::from_u8(GENERATOR), &params),
        k: Element::new(&k.resize(), &params),
        params,
        group_hash,
    }
});

/// One pair-setup attempt's SRP state, created at M1.
pub(crate) struct Server {
    salt: [u8; 16],
    /// The ephemeral secret `b`.
    secret: U256,
    /// The password verifier `v = g^x`.
    verifier: Element,
    /// `B = k·v + g^b`, minimal big-endian bytes.
    public: Vec<u8>,
}

/// A successful exchange: the shared session key and the server's proof.
pub(crate) struct Session {
    /// `K = H(S)`, input to every pair-setup HKDF.
    pub(crate) key: [u8; 64],
    /// `M2 = H(A ‖ M1 ‖ K)`, sent in M4.
    pub(crate) proof: [u8; 64],
}

impl Server {
    /// Start an exchange for `code` with a random `salt` and secret `b`.
    pub(crate) fn new(code: &str, salt: [u8; 16], secret: [u8; 32]) -> Self {
        let group = &*GROUP;
        let verifier = group.g.pow(&password_exponent(code, &salt));
        let secret = U256::from_be_slice(&secret);
        let public = group.k.mul(&verifier).add(&group.g.pow(&secret)).retrieve();
        Self {
            salt,
            secret,
            verifier,
            public: minimal(&public),
        }
    }

    /// The salt `s`, sent in M2.
    pub(crate) fn salt(&self) -> &[u8; 16] {
        &self.salt
    }

    /// The public key `B`, sent in M2.
    pub(crate) fn public_key(&self) -> &[u8] {
        &self.public
    }

    /// Check the controller's proof `M1` for its public key `A`.
    /// `None` means a wrong setup code (or a hostile `A`).
    pub(crate) fn verify(&self, a: &[u8], m1: &[u8]) -> Option<Session> {
        let group = &*GROUP;
        let a_value = element_value(a)?;
        // A ≡ 0 (mod N) would make S = 0 whatever the password is.
        if a_value.is_zero_vartime() || a_value >= *MODULUS {
            return None;
        }
        let u = U512::from_be_slice(&sha512(&[&padded(a)?, &padded(&self.public)?]));
        if u.is_zero_vartime() {
            return None;
        }
        let a_element = Element::new(&a_value, &group.params);
        let shared = a_element.mul(&self.verifier.pow(&u)).pow(&self.secret);
        let key = sha512(&[&minimal(&shared.retrieve())]);
        let expected = sha512(&[
            &group.group_hash,
            &sha512(&[USERNAME]),
            &self.salt,
            a,
            &self.public,
            &key,
        ]);
        if !same_secret(&expected, m1) {
            return None;
        }
        let proof = sha512(&[a, &expected, &key]);
        Some(Session { key, proof })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

/// `x = H(s ‖ H(I ‖ ":" ‖ p))`.
fn password_exponent(code: &str, salt: &[u8; 16]) -> U512 {
    let inner = sha512(&[USERNAME, b":", code.as_bytes()]);
    U512::from_be_slice(&sha512(&[salt, &inner]))
}

fn sha512(parts: &[&[u8]]) -> [u8; 64] {
    let mut hash = Sha512::new();
    for part in parts {
        hash.update(part);
    }
    hash.finalize().into()
}

/// `bytes` left-padded with zeros to a full group element.
fn padded(bytes: &[u8]) -> Option<[u8; ELEMENT_BYTES]> {
    let mut out = [0u8; ELEMENT_BYTES];
    let start = ELEMENT_BYTES.checked_sub(bytes.len())?;
    out.get_mut(start..)?.copy_from_slice(bytes);
    Some(out)
}

fn element_value(bytes: &[u8]) -> Option<U3072> {
    Some(U3072::from_be_slice(&padded(bytes)?))
}

/// Big-endian bytes without leading zeros (pyhap's `long_to_bytes`).
fn minimal(value: &U3072) -> Vec<u8> {
    value
        .to_be_bytes()
        .iter()
        .copied()
        .skip_while(|byte| *byte == 0)
        .collect()
}

/// The controller's side of the exchange, for tests.
#[cfg(test)]
pub(crate) mod client {
    use super::*;

    /// What a controller sends in M3 and derives for M5.
    pub(crate) struct Exchange {
        pub(crate) public: Vec<u8>,
        pub(crate) proof: [u8; 64],
        pub(crate) key: [u8; 64],
    }

    /// Answer M2 (`salt`, `b_public`) with secret `a`, as an iOS controller would.
    pub(crate) fn respond(code: &str, salt: &[u8; 16], b_public: &[u8], a: [u8; 32]) -> Exchange {
        let group = &*GROUP;
        let a = U256::from_be_slice(&a);
        let public = minimal(&group.g.pow(&a).retrieve());
        let x = password_exponent(code, salt);
        let u = U512::from_be_slice(&sha512(&[
            &padded(&public).unwrap(),
            &padded(b_public).unwrap(),
        ]));
        let b = Element::new(&element_value(b_public).unwrap(), &group.params);
        // S = (B - k·g^x)^(a + u·x), split as base^a · (base^u)^x.
        let base = b.sub(&group.k.mul(&group.g.pow(&x)));
        let shared = base.pow(&a).mul(&base.pow(&u).pow(&x));
        let key = sha512(&[&minimal(&shared.retrieve())]);
        let proof = sha512(&[
            &group.group_hash,
            &sha512(&[USERNAME]),
            salt,
            &public,
            b_public,
            &key,
        ]);
        Exchange { public, proof, key }
    }

    /// The server proof `M2` a controller expects in M4.
    pub(crate) fn expected_server_proof(exchange: &Exchange) -> [u8; 64] {
        sha512(&[&exchange.public, &exchange.proof, &exchange.key])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{hex, vectors};

    fn fixed() -> (serde_json::Value, Server) {
        let v = vectors()["srp"].clone();
        let salt = hex(&v["salt"]).try_into().unwrap();
        let b = hex(&v["b"]).try_into().unwrap();
        let server = Server::new(v["code"].as_str().unwrap(), salt, b);
        (v, server)
    }

    #[test]
    fn verifier_and_public_key_match_pyhap() {
        let (v, server) = fixed();
        assert_eq!(minimal(&server.verifier.retrieve()), hex(&v["verifier"]));
        assert_eq!(server.public_key(), hex(&v["B"]));
    }

    #[test]
    fn session_key_and_proofs_match_pyhap() {
        let (v, server) = fixed();
        let session = server.verify(&hex(&v["A"]), &hex(&v["M1"])).unwrap();
        assert_eq!(session.key.to_vec(), hex(&v["K"]));
        assert_eq!(session.proof.to_vec(), hex(&v["M2"]));
    }

    #[test]
    fn client_side_matches_pyhap() {
        let (v, server) = fixed();
        let a = hex(&v["a"]).try_into().unwrap();
        let salt = server.salt();
        let exchange = client::respond(v["code"].as_str().unwrap(), salt, server.public_key(), a);
        assert_eq!(exchange.public, hex(&v["A"]));
        assert_eq!(exchange.proof.to_vec(), hex(&v["M1"]));
        assert_eq!(
            client::expected_server_proof(&exchange).to_vec(),
            hex(&v["M2"])
        );
    }

    #[test]
    fn rejects_wrong_proofs() {
        let (v, server) = fixed();
        let mut m1 = hex(&v["M1"]);
        m1[0] ^= 1;
        assert!(server.verify(&hex(&v["A"]), &m1).is_none());
    }

    #[test]
    fn rejects_client_keys_that_force_a_known_session_key() {
        // With A ≡ 0 (mod N) the premaster secret is 0, so anyone could
        // compute the "right" proof without the setup code.
        let (_, server) = fixed();
        let n = MODULUS.to_be_bytes().to_vec();
        for a in [vec![0u8], vec![0u8; 384], n] {
            let key = sha512(&[&[]]);
            let forged = sha512(&[
                &GROUP.group_hash,
                &sha512(&[USERNAME]),
                &server.salt,
                &a,
                &server.public,
                &key,
            ]);
            assert!(server.verify(&a, &forged).is_none());
        }
        assert!(server.verify(&[1; 385], &[0; 64]).is_none());
    }
}
