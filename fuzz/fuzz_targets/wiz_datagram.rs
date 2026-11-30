//! One datagram on the WiZ socket (UDP 38900), from any LAN host: JSON
//! decoding of replies and pushes, then reading a pilot into a light state
//! (`lights_wiz::fuzzing::datagram`).
//!
//! Input: the datagram. Seeds: the pywizlight message shapes in
//! `inbound.rs`'s tests.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    lights_wiz::fuzzing::datagram(data);
});
