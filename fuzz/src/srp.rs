//! The controller's side of pair-setup: SRP-6a (RFC 5054 3072-bit group,
//! SHA-512, username `Pair-Setup`) with pyhap's byte conventions, as in
//! `crates/hap-pairing/src/srp.rs`'s test client; and the M5 that follows.

use std::sync::LazyLock;

use crypto_bigint::modular::{FixedMontyForm, FixedMontyParams};
use crypto_bigint::{Odd, U256, U512, U3072};
use sha2::{Digest, Sha512};

use crate::controller::{Controller, hkdf, label_nonce, seal, tag};
use crate::tlv8;

const LIMBS: usize = U3072::LIMBS;
const ELEMENT_BYTES: usize = 384;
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

struct Group {
    params: FixedMontyParams<LIMBS>,
    g: Element,
    k: Element,
    group_hash: [u8; 64],
}

static GROUP: LazyLock<Group> = LazyLock::new(|| {
    let params = FixedMontyParams::new_vartime(MODULUS);
    let n = MODULUS.to_be_bytes();
    let mut g_padded = [0u8; ELEMENT_BYTES];
    g_padded[ELEMENT_BYTES - 1] = 5;
    let k = U512::from_be_slice(&sha512(&[n.as_slice(), &g_padded]));
    let (h_n, h_g) = (sha512(&[n.as_slice()]), sha512(&[&[5]]));
    let mut group_hash = [0u8; 64];
    for ((out, x), y) in group_hash.iter_mut().zip(h_n).zip(h_g) {
        *out = x ^ y;
    }
    Group {
        g: Element::new(&U3072::from_u8(5), &params),
        k: Element::new(&k.resize(), &params),
        params,
        group_hash,
    }
});

/// What the controller sends in M3 and keeps for M5.
pub struct Proof {
    pub public: Vec<u8>,
    pub proof: [u8; 64],
    pub key: [u8; 64],
}

/// Answer M2's `salt` and `b_public` for setup code `code`.
pub fn respond(code: &str, salt: &[u8], b_public: &[u8]) -> Option<Proof> {
    let group = &*GROUP;
    let a = U256::from_be_slice(&[0x17; 32]);
    let public = minimal(&group.g.pow(&a).retrieve());
    let inner = sha512(&[b"Pair-Setup", b":", code.as_bytes()]);
    let x = U512::from_be_slice(&sha512(&[salt, &inner]));
    let u = U512::from_be_slice(&sha512(&[&padded(&public)?, &padded(b_public)?]));
    let b = Element::new(&U3072::from_be_slice(&padded(b_public)?), &group.params);
    let base = b.sub(&group.k.mul(&group.g.pow(&x)));
    let shared = base.pow(&a).mul(&base.pow(&u).pow(&x));
    let key = sha512(&[&minimal(&shared.retrieve())]);
    let proof = sha512(&[
        &group.group_hash,
        &sha512(&[b"Pair-Setup"]),
        salt,
        &public,
        b_public,
        &key,
    ]);
    Some(Proof { public, proof, key })
}

/// An M5 whose sealed sub-TLV is `plain`, sealed under the session key.
pub fn m5_sealed(key: &[u8; 64], plain: &[u8]) -> Vec<u8> {
    let encrypt = hkdf(key, b"Pair-Setup-Encrypt-Salt", b"Pair-Setup-Encrypt-Info");
    let sealed = seal(&encrypt, label_nonce(b"PS-Msg05"), b"", plain);
    tlv8(&[(tag::STATE, &[5]), (tag::ENCRYPTED_DATA, &sealed)])
}

/// A genuine M5 from `controller` that names itself `id`.
pub fn m5_signed(key: &[u8; 64], controller: &Controller, id: &[u8]) -> Vec<u8> {
    let x = hkdf(
        key,
        b"Pair-Setup-Controller-Sign-Salt",
        b"Pair-Setup-Controller-Sign-Info",
    );
    let public = controller.public_key();
    let signature = controller.sign(&[&x[..], id, &public].concat());
    let sub = tlv8(&[
        (tag::IDENTIFIER, id),
        (tag::PUBLIC_KEY, &public),
        (tag::SIGNATURE, &signature),
    ]);
    m5_sealed(key, &sub)
}

fn sha512(parts: &[&[u8]]) -> [u8; 64] {
    let mut hash = Sha512::new();
    for part in parts {
        hash.update(part);
    }
    hash.finalize().into()
}

fn padded(bytes: &[u8]) -> Option<[u8; ELEMENT_BYTES]> {
    let mut out = [0u8; ELEMENT_BYTES];
    let start = ELEMENT_BYTES.checked_sub(bytes.len())?;
    out[start..].copy_from_slice(bytes);
    Some(out)
}

fn minimal(value: &U3072) -> Vec<u8> {
    value
        .to_be_bytes()
        .iter()
        .copied()
        .skip_while(|byte| *byte == 0)
        .collect()
}
