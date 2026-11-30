//! The session cipher after a genuine pair-verify (`Cipher::open` on what
//! the controller sends, `Cipher::seal` on what the accessory sends):
//! frame splitting, partial frames, oversized length fields, garbage.
//!
//! Input: a sequence of operations, each a byte (mod 4) and its operands:
//! 0 append n (next byte) raw bytes to the receive buffer; 1 append one
//! authentic frame of the next n (u16 mod 1100) bytes, n over 1024 being
//! refused by HAP; 2 call `open` on the buffer; 3 `seal` the next n (u16 mod
//! 4096) bytes and open the result as the controller would. The buffer is
//! opened once more at the end.
//!
//! Checks: `seal` output always opens to its input; with only authentic
//! frames of at most 1024 bytes, `open` never fails and returns exactly
//! what was sent, in order, consuming every byte.
#![no_main]

use libfuzzer_sys::fuzz_target;
use lights_fuzz::controller::Controller;
use lights_fuzz::{Bytes, paired_store};
use lights_hap_pairing::Cipher;

fuzz_target!(|data: &[u8]| {
    let store = paired_store();
    let (verified, mut session) = Controller::paired()
        .verify(&store)
        .expect("genuine pair-verify failed");
    let mut cipher = verified.cipher;
    let mut input = Bytes::new(data);
    let (mut wire, mut sent, mut received) = (Vec::new(), Vec::new(), Vec::new());
    let mut authentic = true;
    while !input.is_empty() {
        match input.byte() % 4 {
            0 => {
                let n = usize::from(input.byte());
                wire.extend_from_slice(input.take(n));
                authentic = false;
            }
            1 => {
                let n = usize::from(input.u16() % 1100);
                let plain = input.take(n);
                authentic &= plain.len() <= 1024;
                wire.extend(session.frame(plain));
                sent.extend_from_slice(plain);
            }
            2 => {
                if !open(&mut cipher, &mut wire, &mut received, authentic) {
                    return;
                }
            }
            _ => {
                let n = usize::from(input.u16() % 4096);
                let plain = input.take(n);
                let sealed = cipher.seal(plain);
                let opened = session.open_all(&sealed);
                assert_eq!(opened.as_deref(), Some(plain), "seal does not round-trip");
            }
        }
    }
    if open(&mut cipher, &mut wire, &mut received, authentic) && authentic {
        assert_eq!(
            received, sent,
            "opened plaintext differs from what was sent"
        );
        assert!(wire.is_empty(), "{} bytes left unopened", wire.len());
    }
});

/// False once the connection would close.
fn open(cipher: &mut Cipher, wire: &mut Vec<u8>, received: &mut Vec<u8>, authentic: bool) -> bool {
    match cipher.open(wire) {
        Ok(plain) => {
            received.extend(plain.unwrap_or_default());
            true
        }
        Err(_) => {
            assert!(!authentic, "authentic frames refused");
            false
        }
    }
}
