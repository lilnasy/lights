//! What the fuzz targets share: reading structure out of the fuzzer's
//! bytes, TLV8, the reference test vectors the crates already use (pyhap,
//! tinytuya, the example home), and a HomeKit controller (`controller`,
//! `srp`) so targets can get past each pairing step the way an iPhone does.
//!
//! The harness may panic only on a broken invariant of the code under test,
//! never on its own input: every panic libFuzzer reports is a finding.

pub mod controller;
pub mod srp;

use std::sync::LazyLock;

use lights_hap_pairing::{Identity, Pairing, Store};
use serde_json::Value;

/// Most pairing requests one input may send: each pair-setup M1 costs a
/// 3072-bit SRP exponentiation, and libFuzzer's timeout must not fire on
/// a long but legitimate sequence.
pub const MAX_STEPS: usize = 8;

/// The fuzzer's bytes, read front to back. Reading past the end yields
/// zeros and empty slices, so every input means something.
pub struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self(data)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn byte(&mut self) -> u8 {
        match self.0.split_first() {
            Some((first, rest)) => {
                self.0 = rest;
                *first
            }
            None => 0,
        }
    }

    pub fn u16(&mut self) -> u16 {
        u16::from_le_bytes([self.byte(), self.byte()])
    }

    pub fn take(&mut self, n: usize) -> &'a [u8] {
        let (head, rest) = self.0.split_at(n.min(self.0.len()));
        self.0 = rest;
        head
    }

    /// A little-endian u16 length, then that many bytes (fewer at the end).
    /// `None` once nothing is left.
    pub fn record(&mut self) -> Option<&'a [u8]> {
        if self.is_empty() {
            return None;
        }
        let n = usize::from(self.u16());
        Some(self.take(n))
    }

    pub fn rest(self) -> &'a [u8] {
        self.0
    }
}

/// `data` cut where a socket might deliver it: one piece for `pattern` 0,
/// else pieces of 1..=`pattern` bytes in a pseudo-random order fixed by
/// `pattern`, so a crash replays exactly.
pub fn chunks(pattern: u8, data: &[u8]) -> Vec<&[u8]> {
    if pattern == 0 {
        return vec![data];
    }
    let mut state = u32::from(pattern) | 0x5a00;
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let n = (state as usize % usize::from(pattern)) + 1;
        let (piece, tail) = rest.split_at(n.min(rest.len()));
        out.push(piece);
        rest = tail;
    }
    out
}

/// Newline-separated lines, for targets whose seeds are text.
pub fn lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|byte| *byte == b'\n')
}

/// TLV8 items, values over 255 bytes split into fragments (HAP spec).
pub fn tlv8(items: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(tag, value) in items {
        let mut pieces = value.chunks(255).peekable();
        if pieces.peek().is_none() {
            out.extend_from_slice(&[tag, 0]);
        }
        for piece in pieces {
            out.push(tag);
            out.push(piece.len() as u8);
            out.extend_from_slice(piece);
        }
    }
    out
}

/// The value of the first item with `tag`, its fragments joined.
pub fn tlv8_get(body: &[u8], tag: u8) -> Option<Vec<u8>> {
    let mut found: Option<Vec<u8>> = None;
    let mut rest = body;
    while let [t, n, tail @ ..] = rest {
        let value = tail.get(..usize::from(*n))?;
        match &mut found {
            Some(joined) if *t == tag => joined.extend_from_slice(value),
            Some(_) => return found,
            None if *t == tag => found = Some(value.to_vec()),
            None => {}
        }
        rest = &tail[value.len()..];
    }
    found
}

pub fn hex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).expect("hex vector"))
        .collect()
}

pub fn hex_array<const N: usize>(value: &Value) -> [u8; N] {
    hex(value.as_str().expect("hex string"))
        .try_into()
        .expect("vector length")
}

static PYHAP: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../crates/hap-pairing/testdata/pyhap.json"))
        .expect("pyhap vectors")
});

static TINYTUYA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../crates/tuya/src/tinytuya_vectors.json"))
        .expect("tinytuya vectors")
});

/// pyhap 5.0.0's vectors (`crates/hap-pairing/testdata/pyhap.json`).
pub fn pyhap() -> &'static Value {
    &PYHAP
}

/// tinytuya's vectors (`crates/tuya/src/tinytuya_vectors.json`).
pub fn tinytuya() -> &'static Value {
    &TINYTUYA
}

/// The test accessory pyhap was run as.
pub fn unpaired_store() -> Store {
    let v = &pyhap()["identity"];
    let identity = Identity::from_seed(
        v["device_id"].as_str().expect("device id").to_owned(),
        hex_array(&v["seed"]),
        v["setup_code"].as_str().expect("setup code").to_owned(),
        v["setup_id"].as_str().expect("setup id").to_owned(),
    );
    Store {
        identity,
        pairings: Vec::new(),
        config_number: 1,
        config_hash: String::new(),
    }
}

/// The test accessory after pyhap's pair-setup: one admin controller, whose
/// keys [`controller::Controller::paired`] holds.
pub fn paired_store() -> Store {
    let v = &pyhap()["pair_setup"];
    let mut store = unpaired_store();
    store.pairings.push(Pairing {
        id: v["controller_id"]
            .as_str()
            .expect("controller id")
            .to_owned(),
        public_key: hex_array(&v["controller_ltpk"]),
        admin: true,
    });
    store
}
