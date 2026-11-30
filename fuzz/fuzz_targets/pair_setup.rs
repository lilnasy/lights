//! Pair-setup (M1, M3, M5) fed arbitrary bodies, from a fresh state or
//! mid-exchange (after a genuine M1, so an arbitrary M3 reaches the SRP
//! proof check), on an unpaired or an already paired accessory.
//!
//! Input: byte 0 bit 0 sends a genuine M1 first, bit 1 starts paired; then
//! up to `MAX_STEPS` bodies, each a u16 little-endian length and that many
//! bytes. Check: no body sequence pairs anyone or changes the pairings,
//! since none can know the setup code's SRP secret.
//!
//! Not covered past 100 wrong proofs per process: pair-setup then refuses
//! M1 until restart (HAP's try limit, `setup.rs` `MAX_FAILURES`), so later
//! inputs only reach the refusal. `pair_setup_m5` covers M5.
#![no_main]

use libfuzzer_sys::fuzz_target;
use lights_fuzz::controller::tag;
use lights_fuzz::{Bytes, MAX_STEPS, paired_store, tlv8, unpaired_store};
use lights_hap_pairing::Handshake;

fuzz_target!(|data: &[u8]| {
    let mut input = Bytes::new(data);
    let mode = input.byte();
    let mut store = if mode & 2 == 0 {
        unpaired_store()
    } else {
        paired_store()
    };
    let before = store.pairings.clone();
    let mut handshake = Handshake::default();
    if mode & 1 != 0 {
        let m1 = tlv8(&[(tag::METHOD, &[0]), (tag::STATE, &[1])]);
        handshake.pair_setup(&mut store, &m1);
    }
    for _ in 0..MAX_STEPS {
        let Some(body) = input.record() else { break };
        let reply = handshake.pair_setup(&mut store, body);
        assert!(!reply.paired, "pair-setup paired from fuzzed bytes");
        assert_eq!(store.pairings, before, "pairings changed");
        assert_eq!(
            reply.response.get(..2),
            Some(&[6, 1][..]),
            "reply {:02x?}",
            reply.response
        );
    }
});
