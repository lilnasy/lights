//! Pair-setup's M5, after a genuine M1 to M4 with the right setup code
//! (the harness plays the controller's SRP side, `lights_fuzz::srp`).
//!
//! Input: byte 0 picks how the rest becomes M5: 0 the raw body, 1 the
//! sub-TLV sealed under the session key (reaches sub-TLV decoding and
//! signature checks), 2 a correctly signed M5 naming the rest as the
//! controller id. Check: a pairing is stored exactly when M5 was signed
//! and the id is non-empty UTF-8, and it is stored as sent; once paired,
//! a new M1 is refused.
//!
//! Slow (several 3072-bit exponentiations per input): expect ~tens of
//! executions per second per job.
#![no_main]

use libfuzzer_sys::fuzz_target;
use lights_fuzz::controller::{Controller, tag};
use lights_fuzz::srp::{m5_sealed, m5_signed, respond};
use lights_fuzz::{Bytes, tlv8, tlv8_get, unpaired_store};
use lights_hap_pairing::Handshake;

fuzz_target!(|data: &[u8]| {
    let mut input = Bytes::new(data);
    let mode = input.byte() % 3;
    let rest = input.rest();
    let mut store = unpaired_store();
    let mut handshake = Handshake::default();
    let m1 = tlv8(&[(tag::METHOD, &[0]), (tag::STATE, &[1])]);
    let m2 = handshake.pair_setup(&mut store, &m1).response;
    let (Some(salt), Some(b)) = (tlv8_get(&m2, tag::SALT), tlv8_get(&m2, tag::PUBLIC_KEY)) else {
        panic!("genuine M1 refused: {m2:02x?}");
    };
    let code = store.identity.setup_code.clone();
    let proof = respond(&code, &salt, &b).expect("M2's B fits the group");
    let m3 = tlv8(&[
        (tag::STATE, &[3]),
        (tag::PUBLIC_KEY, &proof.public),
        (tag::PROOF, &proof.proof),
    ]);
    let m4 = handshake.pair_setup(&mut store, &m3).response;
    assert_eq!(
        tlv8_get(&m4, tag::ERROR),
        None,
        "genuine M3 refused: {m4:02x?}"
    );
    let controller = Controller::paired();
    let m5 = match mode {
        0 => rest.to_vec(),
        1 => m5_sealed(&proof.key, rest),
        _ => m5_signed(&proof.key, &controller, rest),
    };
    let reply = handshake.pair_setup(&mut store, &m5);
    let valid_id = !rest.is_empty() && std::str::from_utf8(rest).is_ok();
    assert_eq!(
        reply.paired,
        mode == 2 && valid_id,
        "paired: {} (mode {mode})",
        reply.paired
    );
    if !reply.paired {
        assert!(store.pairings.is_empty(), "a refused M5 stored a pairing");
        return;
    }
    assert_eq!(store.pairings.len(), 1);
    assert_eq!(
        store.pairings[0].id.as_bytes(),
        rest,
        "stored id differs from the one sent"
    );
    assert_eq!(store.pairings[0].public_key, controller.public_key());
    let again = handshake.pair_setup(&mut store, &m1).response;
    assert_eq!(
        again,
        [6, 1, 2, 7, 1, 6],
        "pair-setup still open once paired"
    );
});
