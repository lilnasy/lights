//! Pair-verify, M1–M4 (`hap_handler.py` `handle_pair_verify`): an
//! ephemeral X25519 exchange in which both sides sign with their long-term
//! Ed25519 keys. Success installs the session [`Cipher`].
//!
//! The controller is looked up by the identifier it sends, compared the way
//! pyhap compares it (as a UUID, so case does not matter); the session then
//! carries the identifier exactly as stored.

use std::fmt;

use x25519_dalek::{X25519_BASEPOINT_BYTES, x25519};

use crate::crypto::{self, hkdf, label_nonce};
use crate::ids::same_controller;
use crate::tlv8::{self, Items, Refusal, tag};
use crate::{Cipher, Controller, Identity, Pairing, Store, Verified, VerifyReply};

const SALT: &[u8] = b"Pair-Verify-Encrypt-Salt";
const INFO: &[u8] = b"Pair-Verify-Encrypt-Info";

/// Where one connection is in pair-verify.
#[derive(Default)]
pub(crate) enum Verify {
    /// Nothing yet, or the last attempt finished or failed.
    #[default]
    Idle,
    /// M2 sent: waiting for the controller's signature (M3).
    Started(Box<Started>),
}

/// Names the step only; never prints keys.
impl fmt::Debug for Verify {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Idle => "Idle",
            Self::Started(_) => "Started",
        })
    }
}

/// The ephemeral exchange between M2 and M3.
pub(crate) struct Started {
    accessory_public: [u8; 32],
    controller_public: [u8; 32],
    shared: [u8; 32],
    key: crypto::Key,
}

/// What one accepted request produced.
struct Step {
    next: Verify,
    response: Vec<u8>,
    verified: Option<Verified>,
}

/// Handle one `/pair-verify` request body. `ephemeral` supplies the
/// accessory's X25519 secret for M2.
pub(crate) fn step(
    verify: &mut Verify,
    store: &Store,
    body: &[u8],
    ephemeral: &dyn Fn() -> Option<[u8; 32]>,
) -> VerifyReply {
    let request = tlv8::decode(body).ok();
    let state = request.as_ref().and_then(|r| r.get_byte(tag::STATE));
    let current = std::mem::take(verify);
    let result = match (&request, state, current) {
        _ if !store.is_paired() => Err(Refusal::Authentication),
        (Some(request), Some(1), _) => start(&store.identity, request, ephemeral),
        (Some(request), Some(3), Verify::Started(started)) => finish(&started, store, request),
        _ => Err(Refusal::Unknown),
    };
    match result {
        Ok(step) => {
            *verify = step.next;
            VerifyReply {
                response: step.response,
                verified: step.verified,
            }
        }
        Err(why) => VerifyReply {
            response: tlv8::refusal(state.unwrap_or(1).saturating_add(1), why),
            verified: None,
        },
    }
}

/// M1 → M2: our ephemeral key and signed proof of identity.
fn start(
    identity: &Identity,
    request: &Items,
    ephemeral: &dyn Fn() -> Option<[u8; 32]>,
) -> Result<Step, Refusal> {
    let controller_public = request.get_array(tag::PUBLIC_KEY).ok_or(Refusal::Unknown)?;
    let secret = ephemeral().ok_or(Refusal::Unknown)?;
    let accessory_public = x25519(secret, X25519_BASEPOINT_BYTES);
    let shared = x25519(secret, controller_public);
    // A low-order controller key gives an all-zero secret anyone could know.
    if crypto::same_secret(&shared, &[0; 32]) {
        return Err(Refusal::Authentication);
    }
    let key = hkdf(&shared, SALT, INFO).ok_or(Refusal::Unknown)?;
    let device = identity.device_id.as_bytes();
    let signature =
        identity.sign(&[accessory_public.as_slice(), device, &controller_public].concat());
    let sub = tlv8::encode(&[(tag::IDENTIFIER, device), (tag::SIGNATURE, &signature)]);
    let sealed = crypto::seal(&key, label_nonce(b"PV-Msg02"), b"", &sub).ok_or(Refusal::Unknown)?;
    let response = tlv8::encode(&[
        (tag::STATE, &[2]),
        (tag::ENCRYPTED_DATA, &sealed),
        (tag::PUBLIC_KEY, &accessory_public),
    ]);
    let started = Started {
        accessory_public,
        controller_public,
        shared,
        key,
    };
    Ok(Step {
        next: Verify::Started(Box::new(started)),
        response,
        verified: None,
    })
}

/// M3 → M4: check the controller is paired and signed this exchange.
fn finish(started: &Started, store: &Store, request: &Items) -> Result<Step, Refusal> {
    let sealed = request.get(tag::ENCRYPTED_DATA).ok_or(Refusal::Unknown)?;
    let pairing = signed_controller(started, store, sealed).ok_or(Refusal::Authentication)?;
    let cipher = Cipher::accessory(&started.shared).ok_or(Refusal::Unknown)?;
    let controller = Controller {
        id: pairing.id.clone(),
        admin: pairing.admin,
    };
    Ok(Step {
        next: Verify::Idle,
        response: tlv8::encode(&[(tag::STATE, &[4])]),
        verified: Some(Verified { cipher, controller }),
    })
}

/// The stored pairing of the controller that sealed M3, if it signed this
/// exchange with that pairing's key.
fn signed_controller<'a>(
    started: &Started,
    store: &'a Store,
    sealed: &[u8],
) -> Option<&'a Pairing> {
    let plain = crypto::open(&started.key, label_nonce(b"PV-Msg03"), b"", sealed)?;
    let sub = tlv8::decode(&plain).ok()?;
    let sent_id = sub.get(tag::IDENTIFIER)?;
    let signature = sub.get(tag::SIGNATURE)?;
    let sent_text = std::str::from_utf8(sent_id).ok()?;
    let pairing = store
        .pairings
        .iter()
        .find(|pairing| same_controller(&pairing.id, sent_text))?;
    // Signed over the identifier bytes exactly as the controller sent them.
    let message = [
        started.controller_public.as_slice(),
        sent_id,
        &started.accessory_public,
    ]
    .concat();
    crypto::verify(&pairing.public_key, &message, signature).then_some(pairing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{array, hex, paired_store, unpaired_store, vectors};

    /// Replays one of pyhap's pair-verify transcripts against `store`.
    fn replay(case: &serde_json::Value, store: &Store) -> Option<Verified> {
        let fixed: [u8; 32] = array(&vectors()["pair_verify"]["exact"]["accessory_ephemeral"]);
        let mut verify = Verify::Idle;
        let mut verified = None;
        for exchange in case["steps"].as_array().unwrap() {
            let reply = step(&mut verify, store, &hex(&exchange[0]), &|| Some(fixed));
            assert_eq!(reply.response, hex(&exchange[1]));
            verified = reply.verified;
        }
        verified
    }

    #[test]
    fn replays_pyhaps_transcript_byte_for_byte() {
        let store = paired_store();
        let case = &vectors()["pair_verify"]["exact"];
        let verified = replay(case, &store).unwrap();
        assert_eq!(
            verified.controller,
            Controller {
                id: case["controller_id"].as_str().unwrap().to_owned(),
                admin: true
            }
        );
    }

    #[test]
    fn session_cipher_matches_pyhaps_frames() {
        let store = paired_store();
        let mut cipher = replay(&vectors()["pair_verify"]["exact"], &store)
            .unwrap()
            .cipher;
        let frames = &vectors()["cipher"][0];
        assert_eq!(
            frames["shared"],
            vectors()["pair_verify"]["exact"]["shared"]
        );
        let [plain, sealed] = [&frames["outbound"][0][0], &frames["outbound"][0][1]];
        assert_eq!(cipher.seal(&hex(plain)), hex(sealed));
        let mut buffer = hex(&frames["inbound"][0][1]);
        assert_eq!(
            cipher.open(&mut buffer).unwrap(),
            Some(hex(&frames["inbound"][0][0]))
        );
    }

    #[test]
    fn lowercase_identifier_finds_the_stored_pairing() {
        // pyhap parses the identifier as a UUID, so Apple's case does not matter;
        // the session keeps the identifier as stored (uppercase).
        let store = paired_store();
        let verified = replay(&vectors()["pair_verify"]["lowercase_id"], &store).unwrap();
        assert_eq!(verified.controller.id, store.pairings[0].id);
    }

    #[test]
    fn unknown_controller_is_refused() {
        let store = paired_store();
        assert!(replay(&vectors()["pair_verify"]["unknown_id"], &store).is_none());
    }

    #[test]
    fn unpaired_accessory_refuses_everything() {
        let body = hex(&vectors()["pair_verify"]["exact"]["steps"][0][0]);
        let reply = step(&mut Verify::Idle, &unpaired_store(), &body, &|| {
            Some([1; 32])
        });
        assert_eq!(reply.response, [6, 1, 2, 7, 1, 2]);
    }

    #[test]
    fn out_of_order_and_low_order_keys_are_refused() {
        let store = paired_store();
        let m3 = tlv8::encode(&[(tag::STATE, &[3]), (tag::ENCRYPTED_DATA, &[0; 40])]);
        let reply = step(&mut Verify::Idle, &store, &m3, &|| Some([1; 32]));
        assert_eq!(reply.response, [6, 1, 4, 7, 1, 1]);
        let m1 = tlv8::encode(&[(tag::STATE, &[1]), (tag::PUBLIC_KEY, &[0; 32])]);
        let reply = step(&mut Verify::Idle, &store, &m1, &|| Some([1; 32]));
        assert_eq!(reply.response, [6, 1, 2, 7, 1, 2]);
    }

    #[test]
    fn signature_by_another_key_is_refused() {
        let mut store = paired_store();
        store.pairings[0].public_key = array(&vectors()["pairings"]["user_ltpk"]);
        assert!(replay_until_m4(&store).is_none());
    }

    fn replay_until_m4(store: &Store) -> Option<Verified> {
        let case = &vectors()["pair_verify"]["exact"];
        let fixed: [u8; 32] = array(&case["accessory_ephemeral"]);
        let mut verify = Verify::Idle;
        step(&mut verify, store, &hex(&case["steps"][0][0]), &|| {
            Some(fixed)
        });
        let reply = step(&mut verify, store, &hex(&case["steps"][1][0]), &|| {
            Some(fixed)
        });
        assert_eq!(reply.response, [6, 1, 4, 7, 1, 2]);
        reply.verified
    }
}
