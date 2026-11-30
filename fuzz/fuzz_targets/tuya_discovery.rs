//! A datagram on the Tuya discovery port (UDP 6667) from any LAN host. Its
//! key is public (md5 of a constant in every Tuya app), so anyone can forge
//! an announcement: frame checks, AES-GCM, payload layout, JSON
//! (`lights_tuya::fuzzing::discovery`).
//!
//! Input: byte 0 even: the rest is the datagram as received; odd: the rest
//! is a payload the harness seals under the broadcast key first.
//! Seeds: tinytuya's broadcast vectors.
#![no_main]

use libfuzzer_sys::fuzz_target;
use lights_fuzz::{Bytes, hex_array, tinytuya};
use lights_tuya::fuzzing::{self, Command, Frame, Key};

fuzz_target!(|data: &[u8]| {
    let mut input = Bytes::new(data);
    let mode = input.byte();
    let rest = input.rest();
    if mode % 2 == 0 {
        fuzzing::discovery(rest);
        return;
    }
    let key = Key::new(hex_array(&tinytuya()["discovery"]["udp_key"]));
    let announcement = Frame {
        seqno: 0,
        command: Command(0x13), // UDP_NEW, as 3.5 bulbs broadcast
        payload: rest.to_vec(),
    };
    if let Some(datagram) = fuzzing::seal(&key, &announcement, [0; 12]) {
        fuzzing::discovery(&datagram);
    }
});
