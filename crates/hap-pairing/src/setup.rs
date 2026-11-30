//! Pair-setup, M1–M6 (`hap_handler.py` `handle_pairing`): a controller
//! proves it knows the setup code with SRP (M1–M4), then both sides
//! exchange long-term Ed25519 keys signed under keys derived from the SRP
//! session (M5, M6). The first successful M6 makes that controller an admin.

use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::crypto::{self, hkdf, label_nonce};
use crate::srp;
use crate::tlv8::{self, Items, Refusal, tag};
use crate::{Identity, Pairing, SetupReply, Store};

const ENCRYPT_SALT: &[u8] = b"Pair-Setup-Encrypt-Salt";
const ENCRYPT_INFO: &[u8] = b"Pair-Setup-Encrypt-Info";
const CONTROLLER_SIGN_SALT: &[u8] = b"Pair-Setup-Controller-Sign-Salt";
const CONTROLLER_SIGN_INFO: &[u8] = b"Pair-Setup-Controller-Sign-Info";
const ACCESSORY_SIGN_SALT: &[u8] = b"Pair-Setup-Accessory-Sign-Salt";
const ACCESSORY_SIGN_INFO: &[u8] = b"Pair-Setup-Accessory-Sign-Info";

/// HAP: after 100 wrong setup codes the accessory refuses pair-setup
/// (here: until the process restarts), which caps guessing the 8 digits.
const MAX_FAILURES: u32 = 100;
static FAILURES: Failures = Failures::new();

/// Where one connection is in pair-setup.
#[derive(Default)]
pub(crate) enum Setup {
    /// Nothing yet, or the last attempt finished or failed.
    #[default]
    Idle,
    /// M2 sent: waiting for the controller's SRP proof (M3).
    Challenged(Box<srp::Server>),
    /// M4 sent: waiting for the controller's signed key (M5). Holds `K`.
    Proven(Box<[u8; 64]>),
}

/// Names the step only; never prints keys.
impl fmt::Debug for Setup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Idle => "Idle",
            Self::Challenged(_) => "Challenged",
            Self::Proven(_) => "Proven",
        })
    }
}

/// The random values M1 needs: the SRP salt and secret `b`.
pub(crate) struct Secrets {
    pub(crate) salt: [u8; 16],
    pub(crate) b: [u8; 32],
}

/// Fresh [`Secrets`] from the OS.
pub(crate) fn fresh_secrets() -> Option<Secrets> {
    Some(Secrets {
        salt: crypto::random()?,
        b: crypto::random()?,
    })
}

/// What one accepted request produced.
struct Step {
    next: Setup,
    response: Vec<u8>,
    paired: bool,
}

/// Handle one `/pair-setup` request body.
pub(crate) fn step(
    setup: &mut Setup,
    store: &mut Store,
    body: &[u8],
    secrets: &dyn Fn() -> Option<Secrets>,
) -> SetupReply {
    let request = tlv8::decode(body).ok();
    let state = request.as_ref().and_then(|r| r.get_byte(tag::STATE));
    let current = std::mem::take(setup);
    let result = match (&request, state) {
        _ if store.is_paired() => Err(Refusal::Unavailable),
        (Some(request), Some(state)) => advance(current, state, request, store, secrets),
        _ => Err(Refusal::Unknown),
    };
    match result {
        Ok(step) => {
            *setup = step.next;
            SetupReply {
                response: step.response,
                paired: step.paired,
            }
        }
        Err(why) => SetupReply {
            response: tlv8::refusal(state.unwrap_or(1).saturating_add(1), why),
            paired: false,
        },
    }
}

fn advance(
    current: Setup,
    state: u8,
    request: &Items,
    store: &mut Store,
    secrets: &dyn Fn() -> Option<Secrets>,
) -> Result<Step, Refusal> {
    match (state, current) {
        (1, _) => challenge(&store.identity.setup_code, secrets),
        (3, Setup::Challenged(server)) => prove(&server, request),
        (5, Setup::Proven(key)) => exchange(&key, request, store),
        _ => Err(Refusal::Unknown),
    }
}

/// M1 → M2: salt and `B`.
fn challenge(code: &str, secrets: &dyn Fn() -> Option<Secrets>) -> Result<Step, Refusal> {
    if FAILURES.exhausted() {
        return Err(Refusal::MaxTries);
    }
    let Secrets { salt, b } = secrets().ok_or(Refusal::Unknown)?;
    let server = srp::Server::new(code, salt, b);
    let response = tlv8::encode(&[
        (tag::STATE, &[2]),
        (tag::SALT, server.salt()),
        (tag::PUBLIC_KEY, server.public_key()),
    ]);
    Ok(Step {
        next: Setup::Challenged(Box::new(server)),
        response,
        paired: false,
    })
}

/// M3 → M4: check the controller's proof, send ours.
fn prove(server: &srp::Server, request: &Items) -> Result<Step, Refusal> {
    let a = request.get(tag::PUBLIC_KEY).ok_or(Refusal::Unknown)?;
    let m1 = request.get(tag::PROOF).ok_or(Refusal::Unknown)?;
    let Some(session) = server.verify(a, m1) else {
        FAILURES.record();
        return Err(Refusal::Authentication);
    };
    Ok(Step {
        next: Setup::Proven(Box::new(session.key)),
        response: tlv8::encode(&[(tag::STATE, &[4]), (tag::PROOF, &session.proof)]),
        paired: false,
    })
}

/// M5 → M6: store the controller's signed key as an admin, send ours.
fn exchange(key: &[u8; 64], request: &Items, store: &mut Store) -> Result<Step, Refusal> {
    let encrypt = hkdf(key, ENCRYPT_SALT, ENCRYPT_INFO).ok_or(Refusal::Unknown)?;
    let sealed = request.get(tag::ENCRYPTED_DATA).ok_or(Refusal::Unknown)?;
    let plain = crypto::open(&encrypt, label_nonce(b"PS-Msg05"), b"", sealed)
        .ok_or(Refusal::Authentication)?;
    let sub = tlv8::decode(&plain).map_err(|_| Refusal::Authentication)?;
    let pairing = signed_controller(key, &sub).ok_or(Refusal::Authentication)?;
    let response = accessory_proof(key, &encrypt, &store.identity).ok_or(Refusal::Unknown)?;
    store.pairings.push(pairing);
    Ok(Step {
        next: Setup::Idle,
        response,
        paired: true,
    })
}

/// The controller's identifier and key from M5, if its signature holds.
fn signed_controller(key: &[u8; 64], sub: &Items) -> Option<Pairing> {
    let id = sub.get(tag::IDENTIFIER)?;
    let public_key = sub.get_array(tag::PUBLIC_KEY)?;
    let signature = sub.get(tag::SIGNATURE)?;
    let x = hkdf(key, CONTROLLER_SIGN_SALT, CONTROLLER_SIGN_INFO)?;
    let message = [x.as_slice(), id, &public_key].concat();
    if !crypto::verify(&public_key, &message, signature) {
        return None;
    }
    let id = String::from_utf8(id.to_vec())
        .ok()
        .filter(|id| !id.is_empty())?;
    Some(Pairing {
        id,
        public_key,
        admin: true,
    })
}

/// The M6 body: our device id and key, signed, sealed.
fn accessory_proof(key: &[u8; 64], encrypt: &crypto::Key, identity: &Identity) -> Option<Vec<u8>> {
    let x = hkdf(key, ACCESSORY_SIGN_SALT, ACCESSORY_SIGN_INFO)?;
    let device = identity.device_id.as_bytes();
    let public_key = identity.public_key();
    let signature = identity.sign(&[x.as_slice(), device, &public_key].concat());
    let sub = tlv8::encode(&[
        (tag::IDENTIFIER, device),
        (tag::PUBLIC_KEY, &public_key),
        (tag::SIGNATURE, &signature),
    ]);
    let sealed = crypto::seal(encrypt, label_nonce(b"PS-Msg06"), b"", &sub)?;
    Some(tlv8::encode(&[
        (tag::STATE, &[6]),
        (tag::ENCRYPTED_DATA, &sealed),
    ]))
}

/// Failed SRP proofs across all connections.
struct Failures(AtomicU32);

impl Failures {
    const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    fn exhausted(&self) -> bool {
        self.0.load(Ordering::Relaxed) >= MAX_FAILURES
    }

    fn record(&self) {
        // Saturates instead of wrapping back to "no failures".
        let _ = self
            .0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{TestController, array, hex, unpaired_store, vectors};

    fn pyhap_secrets() -> Option<Secrets> {
        let v = &vectors()["srp"];
        Some(Secrets {
            salt: array(&v["salt"]),
            b: array(&v["b"]),
        })
    }

    fn send(setup: &mut Setup, store: &mut Store, body: &[u8]) -> SetupReply {
        step(setup, store, body, &pyhap_secrets)
    }

    #[test]
    fn replays_pyhaps_transcript_byte_for_byte() {
        let v = &vectors()["pair_setup"];
        let (mut setup, mut store) = (Setup::Idle, unpaired_store());
        let steps = v["steps"].as_array().unwrap();
        for (i, exchange) in steps.iter().enumerate() {
            let reply = send(&mut setup, &mut store, &hex(&exchange[0]));
            assert_eq!(reply.response, hex(&exchange[1]), "M{}", 2 * i + 2);
            assert_eq!(reply.paired, i == 2);
        }
        assert_eq!(
            store.pairings,
            [Pairing {
                id: v["controller_id"].as_str().unwrap().to_owned(),
                public_key: array(&v["controller_ltpk"]),
                admin: true,
            }]
        );
        let again = send(&mut setup, &mut store, &hex(&v["when_paired"][0]));
        assert_eq!(again.response, hex(&v["when_paired"][1]));
        assert!(!again.paired);
    }

    #[test]
    fn wrong_setup_code_is_an_authentication_error() {
        let mut store = unpaired_store();
        let controller = TestController::new("C7A0E5B2-4F1D-4E8A-9B3C-2D6F8E1A5B7C", [9; 32]);
        let mut handshake = crate::Handshake::default();
        let (m4, _) = controller.prove(&mut handshake, &mut store, "111-22-333");
        assert_eq!(m4.get_byte(tag::STATE), Some(4));
        assert_eq!(m4.get_byte(tag::ERROR), Some(Refusal::Authentication as u8));
        // The attempt is over: M5 now is out of order.
        let m5 = tlv8::encode(&[(tag::STATE, &[5]), (tag::ENCRYPTED_DATA, &[0; 32])]);
        let reply = handshake.pair_setup(&mut store, &m5);
        assert_eq!(reply.response, [6, 1, 6, 7, 1, 1]);
        assert!(store.pairings.is_empty());
    }

    #[test]
    fn tampered_m5_is_refused_and_pairs_nobody() {
        let v = &vectors()["pair_setup"];
        let (mut setup, mut store) = (Setup::Idle, unpaired_store());
        let steps = v["steps"].as_array().unwrap();
        send(&mut setup, &mut store, &hex(&steps[0][0]));
        send(&mut setup, &mut store, &hex(&steps[1][0]));
        let mut m5 = hex(&steps[2][0]);
        *m5.last_mut().unwrap() ^= 1;
        let reply = send(&mut setup, &mut store, &m5);
        assert_eq!(reply.response, [6, 1, 6, 7, 1, 2]);
        assert!(!reply.paired && store.pairings.is_empty());
    }

    #[test]
    fn malformed_bodies_get_unknown_error() {
        let (mut setup, mut store) = (Setup::Idle, unpaired_store());
        assert_eq!(
            send(&mut setup, &mut store, &[6]).response,
            [6, 1, 2, 7, 1, 1]
        );
        assert_eq!(
            send(&mut setup, &mut store, &[6, 1, 9]).response,
            [6, 1, 10, 7, 1, 1]
        );
    }

    #[test]
    fn failures_cap_at_the_limit() {
        let failures = Failures::new();
        for _ in 0..MAX_FAILURES - 1 {
            failures.record();
        }
        assert!(!failures.exhausted());
        failures.record();
        assert!(failures.exhausted());
    }
}
