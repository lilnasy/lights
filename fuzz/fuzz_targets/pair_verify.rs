//! Pair-verify (M1, M3) fed arbitrary bodies, from a fresh state or after a
//! genuine M1 (harness as the paired controller, `lights_fuzz::controller`).
//!
//! Input: byte 0 mod 4 picks the start: 0 fresh; after a genuine M1, the
//! next record becomes M3 as 1 the raw body, 2 a sub-TLV sealed under the
//! exchange key (reaches sub-TLV decoding, the identifier lookup with its
//! UUID parsing, and the signature check), 3 a correctly signed M3 naming
//! the record as the controller id. Then up to `MAX_STEPS` more raw bodies.
//! Records are a u16 little-endian length and that many bytes.
//!
//! Checks: only a signed M3 verifies, and then as the stored controller;
//! the stored id spelled exactly always verifies; nothing after verifies.
#![no_main]

use libfuzzer_sys::fuzz_target;
use lights_fuzz::controller::Controller;
use lights_fuzz::{Bytes, MAX_STEPS, paired_store};
use lights_hap_pairing::Handshake;

fuzz_target!(|data: &[u8]| {
    let mut input = Bytes::new(data);
    let mode = input.byte() % 4;
    let store = paired_store();
    let stored = store.pairings[0].id.clone();
    let mut handshake = Handshake::default();
    if mode != 0 {
        let controller = Controller::paired();
        let exchange = Controller::start(&mut handshake, &store).expect("genuine M1 refused");
        let part = input.record().unwrap_or_default();
        let m3 = match mode {
            1 => part.to_vec(),
            2 => Controller::m3_sealed(&exchange, part),
            _ => controller.m3_signed(&exchange, part),
        };
        let reply = handshake.pair_verify(&store, &m3);
        match &reply.verified {
            Some(verified) => {
                assert_eq!(mode, 3, "verified without a signature");
                assert_eq!(verified.controller.id, stored, "verified as someone else");
                assert_eq!(reply.response, [6, 1, 4]);
            }
            None => assert!(
                !(mode == 3 && part == stored.as_bytes()),
                "the stored controller was refused: {:02x?}",
                reply.response
            ),
        }
    }
    for _ in 0..MAX_STEPS {
        let Some(body) = input.record() else { break };
        let reply = handshake.pair_verify(&store, body);
        assert!(reply.verified.is_none(), "verified from fuzzed bytes");
        assert_eq!(
            reply.response.get(..2),
            Some(&[6, 1][..]),
            "reply {:02x?}",
            reply.response
        );
    }
});
