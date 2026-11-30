//! What a Tuya bulb's TCP connection delivers: 6699 frame splitting and
//! resynchronisation, header checks, AES-GCM opening, payload layouts, the
//! handshake response, data-point JSON and its mapping to a light state
//! (`lights_tuya::fuzzing::stream`). Frames are sealed under tinytuya's
//! vector session key, so the vector's bulb frames are valid as they stand.
//!
//! An attacker without the local key only reaches the splitting and the
//! failed authentication; everything after `frame::open` assumes the bulb
//! itself (or its firmware) is hostile.
//!
//! Input: byte 0 picks how the stream is cut into reads (`chunks`); byte 1
//! mod 3 the bulb's white range (2700-6500 K, a one-point 2200 K range, or
//! 1000-10000 K); then operations: an even byte appends a raw record, an
//! odd byte appends an authentic frame: a command byte, then a record as
//! the payload. Records are a u16 little-endian length and that many bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use lights_domain::{Kelvin, KelvinRange};
use lights_fuzz::{Bytes, chunks, hex_array, tinytuya};
use lights_tuya::fuzzing::{self, Command, Frame, Key};

fn range(warmest: u16, coolest: u16) -> KelvinRange {
    KelvinRange {
        warmest: Kelvin::new(warmest).expect("valid kelvin"),
        coolest: Kelvin::new(coolest).expect("valid kelvin"),
    }
}

fuzz_target!(|data: &[u8]| {
    let key = Key::new(hex_array(&tinytuya()["handshake"]["session_key"]));
    let mut input = Bytes::new(data);
    let pattern = input.byte();
    let range = match input.byte() % 3 {
        0 => range(2700, 6500),
        1 => range(2200, 2200),
        _ => range(1000, 10_000),
    };
    let mut wire = Vec::new();
    let mut seqno = 0u32;
    while !input.is_empty() {
        if input.byte() % 2 == 0 {
            wire.extend_from_slice(input.record().unwrap_or_default());
            continue;
        }
        let frame = Frame {
            seqno,
            command: Command(u32::from(input.byte())),
            payload: input.record().unwrap_or_default().to_vec(),
        };
        if let Some(sealed) = fuzzing::seal(&key, &frame, [seqno as u8; 12]) {
            wire.extend(sealed);
        }
        seqno = seqno.wrapping_add(1);
    }
    fuzzing::stream(&key, &chunks(pattern, &wire), range);
});
