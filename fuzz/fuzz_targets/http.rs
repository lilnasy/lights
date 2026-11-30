//! HAP's HTTP/1.1 dialect as an unpaired LAN peer reaches it: request
//! heads, bodies, pipelining and every way a socket can cut them.
//!
//! Input: byte 0 picks how the rest is cut into reads (`chunks`); the rest
//! is the byte stream. Drives `lights_hap_server::fuzzing::http_stream`,
//! which is `Transport::receive` + `next_request` as `connection::run` uses
//! them. Seeds: the aiohomekit/pyhap requests in `http.rs`'s tests.
#![no_main]

use libfuzzer_sys::fuzz_target;
use lights_fuzz::{Bytes, chunks};

fuzz_target!(|data: &[u8]| {
    let mut input = Bytes::new(data);
    let pattern = input.byte();
    lights_hap_server::fuzzing::http_stream(&chunks(pattern, input.rest()));
});
