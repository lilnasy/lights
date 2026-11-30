//! `/pairings` (add, remove, list) from a verified controller: TLV8 decoding
//! and the pairing-table rules (admins only, at most 16, a known id never
//! changes key, removing the last admin removes everyone).
//!
//! Input: byte 0 picks the caller (admin as stored, admin with its UUID
//! lowercased, the non-admin user, an unknown id); then up to 64 (enough
//! to fill the table) request bodies, each a u16 little-endian length and
//! that many bytes.
//! The store starts with pyhap's admin controller and user.
//!
//! Checks after every request: the reply starts with state M2; the table
//! never holds more than 16 pairings; an unchanged reply left the table
//! as it was; every removed id was in the table.
#![no_main]

use libfuzzer_sys::fuzz_target;
use lights_fuzz::{Bytes, hex_array, paired_store, pyhap};
use lights_hap_pairing::{Controller, Pairing, pairings};

fuzz_target!(|data: &[u8]| {
    let mut input = Bytes::new(data);
    let mut store = paired_store();
    let v = &pyhap()["pairings"];
    let user = Pairing {
        id: v["user_id"].as_str().expect("user id").to_owned(),
        public_key: hex_array(&v["user_ltpk"]),
        admin: false,
    };
    let admin = store.pairings[0].id.clone();
    let caller = match input.byte() % 4 {
        0 => Controller {
            id: admin,
            admin: true,
        },
        1 => Controller {
            id: admin.to_lowercase(),
            admin: true,
        },
        2 => Controller {
            id: user.id.clone(),
            admin: false,
        },
        _ => Controller {
            id: "unknown".to_owned(),
            admin: true,
        },
    };
    store.pairings.push(user);
    for _ in 0..64 {
        let Some(body) = input.record() else { break };
        let before = store.pairings.clone();
        let reply = pairings(&mut store, &caller, body);
        assert!(
            reply.response.starts_with(&[6, 1, 2]),
            "reply {:02x?}",
            reply.response
        );
        assert!(
            store.pairings.len() <= 16,
            "{} pairings",
            store.pairings.len()
        );
        if !reply.changed {
            assert_eq!(
                store.pairings, before,
                "an unchanged reply changed the table"
            );
        }
        for id in &reply.removed {
            assert!(
                before.iter().any(|p| &p.id == id),
                "removed {id:?}, never stored"
            );
        }
    }
});
