//! `/pairings`: an admin controller adds, removes or lists pairings
//! (`hap_handler.py` `handle_pairings`, HAP §5.10–5.12).
//!
//! Admin rights are checked against the store as it is now, not as it was
//! at pair-verify. Removing the last admin removes every pairing. Listed
//! identifiers are the stored bytes: iOS 16+ unpairs on a changed spelling.

use crate::ids::same_controller;
use crate::tlv8::{self, Items, Refusal, tag};
use crate::{Controller, Pairing, PairingsReply, Store};

const ADD: u8 = 3;
const REMOVE: u8 = 4;
const LIST: u8 = 5;
/// HAP asks accessories to hold at least 16 pairings.
const MAX_PAIRINGS: usize = 16;
const ADMIN: &[u8] = &[1];
const USER: &[u8] = &[0];

/// Handle one `/pairings` request body from `controller`.
pub(crate) fn handle(store: &mut Store, controller: &Controller, body: &[u8]) -> PairingsReply {
    if !is_admin(store, controller) {
        return unchanged(tlv8::refusal(2, Refusal::Authentication));
    }
    let Ok(request) = tlv8::decode(body) else {
        return unchanged(tlv8::refusal(2, Refusal::Unknown));
    };
    match request.get_byte(tag::METHOD) {
        Some(ADD) => add(store, &request),
        Some(REMOVE) => remove(store, &request),
        Some(LIST) => unchanged(list(store)),
        _ => unchanged(tlv8::refusal(2, Refusal::Unknown)),
    }
}

fn is_admin(store: &Store, controller: &Controller) -> bool {
    store
        .pairings
        .iter()
        .any(|pairing| pairing.admin && same_controller(&pairing.id, &controller.id))
}

fn unchanged(response: Vec<u8>) -> PairingsReply {
    PairingsReply {
        response,
        changed: false,
        removed: Vec::new(),
    }
}

fn success() -> Vec<u8> {
    tlv8::encode(&[(tag::STATE, &[2])])
}

/// Add a pairing, or change an existing one's permissions.
fn add(store: &mut Store, request: &Items) -> PairingsReply {
    let result = addition(request)
        .ok_or(Refusal::Unknown)
        .and_then(|pairing| insert(store, pairing));
    match result {
        Ok(changed) => PairingsReply {
            response: success(),
            changed,
            removed: Vec::new(),
        },
        Err(why) => unchanged(tlv8::refusal(2, why)),
    }
}

fn addition(request: &Items) -> Option<Pairing> {
    let id = std::str::from_utf8(request.get(tag::IDENTIFIER)?).ok()?;
    if id.is_empty() {
        return None;
    }
    Some(Pairing {
        id: id.to_owned(),
        public_key: request.get_array(tag::PUBLIC_KEY)?,
        admin: request.get_byte(tag::PERMISSIONS)? & 1 == 1,
    })
}

/// Whether the store changed.
fn insert(store: &mut Store, pairing: Pairing) -> Result<bool, Refusal> {
    let existing = store
        .pairings
        .iter_mut()
        .find(|stored| same_controller(&stored.id, &pairing.id));
    if let Some(existing) = existing {
        // HAP: a known identifier with a different key is an error, not a replacement.
        if existing.public_key != pairing.public_key {
            return Err(Refusal::Unknown);
        }
        let changed = existing.admin != pairing.admin;
        existing.admin = pairing.admin;
        return Ok(changed);
    }
    if store.pairings.len() >= MAX_PAIRINGS {
        return Err(Refusal::MaxPeers);
    }
    store.pairings.push(pairing);
    Ok(true)
}

/// Remove a pairing (unknown identifiers succeed too, per HAP).
fn remove(store: &mut Store, request: &Items) -> PairingsReply {
    let Some(id) = request
        .get(tag::IDENTIFIER)
        .and_then(|id| std::str::from_utf8(id).ok())
    else {
        return unchanged(tlv8::refusal(2, Refusal::Unknown));
    };
    let (gone, kept): (Vec<Pairing>, Vec<Pairing>) = std::mem::take(&mut store.pairings)
        .into_iter()
        .partition(|pairing| same_controller(&pairing.id, id));
    store.pairings = kept;
    let mut removed: Vec<String> = gone.into_iter().map(|pairing| pairing.id).collect();
    if !removed.is_empty() && !store.pairings.iter().any(|pairing| pairing.admin) {
        removed.extend(store.pairings.drain(..).map(|pairing| pairing.id));
    }
    PairingsReply {
        response: success(),
        changed: !removed.is_empty(),
        removed,
    }
}

/// Every pairing, separated, in stored order.
fn list(store: &Store) -> Vec<u8> {
    let mut items: Vec<(u8, &[u8])> = vec![(tag::STATE, &[2])];
    for (i, pairing) in store.pairings.iter().enumerate() {
        if i > 0 {
            items.push((tag::SEPARATOR, &[]));
        }
        items.push((tag::IDENTIFIER, pairing.id.as_bytes()));
        items.push((tag::PUBLIC_KEY, &pairing.public_key));
        items.push((tag::PERMISSIONS, if pairing.admin { ADMIN } else { USER }));
    }
    tlv8::encode(&items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{hex, paired_store, vectors};

    fn as_admin(store: &Store) -> Controller {
        Controller {
            id: store.pairings[0].id.clone(),
            admin: true,
        }
    }

    #[test]
    fn replays_pyhaps_sequence_byte_for_byte() {
        let v = &vectors()["pairings"];
        let mut store = paired_store();
        let admin = as_admin(&store);
        let user = Controller {
            id: v["user_id"].as_str().unwrap().to_owned(),
            admin: false,
        };
        let mut removed = Vec::new();
        for entry in v["sequence"].as_array().unwrap() {
            let who = if entry["as"] == "admin" {
                &admin
            } else {
                &user
            };
            let reply = handle(&mut store, who, &hex(&entry["request"]));
            assert_eq!(reply.response, hex(&entry["response"]), "{entry}");
            assert_eq!(
                store.pairings.len() as u64,
                entry["paired_after"].as_u64().unwrap()
            );
            removed.extend(reply.removed);
        }
        // The admin removed itself: the user pairing went with it.
        assert_eq!(removed, [admin.id, user.id]);
    }

    #[test]
    fn lists_identifiers_exactly_as_stored() {
        let mut store = paired_store();
        store.pairings[0].id = "c7a0e5b2-4f1d-4e8a-9b3c-2d6f8e1a5b7c".to_owned();
        let admin = as_admin(&store);
        let reply = handle(
            &mut store,
            &admin,
            &tlv8::encode(&[(tag::METHOD, &[LIST]), (tag::STATE, &[1])]),
        );
        let listed = tlv8::decode(&reply.response).unwrap();
        assert_eq!(listed.get(tag::IDENTIFIER), Some(admin.id.as_bytes()));
    }

    #[test]
    fn adding_a_known_identifier_updates_permissions_but_never_the_key() {
        let mut store = paired_store();
        let admin = as_admin(&store);
        let key = store.pairings[0].public_key;
        let lowered = admin.id.to_lowercase();
        let demote = tlv8::encode(&[
            (tag::METHOD, &[ADD]),
            (tag::IDENTIFIER, lowered.as_bytes()),
            (tag::PUBLIC_KEY, &[7; 32]),
            (tag::PERMISSIONS, &[0]),
        ]);
        assert_eq!(
            handle(&mut store, &admin, &demote).response,
            [6, 1, 2, 7, 1, 1]
        );
        let same_key = tlv8::encode(&[
            (tag::METHOD, &[ADD]),
            (tag::IDENTIFIER, lowered.as_bytes()),
            (tag::PUBLIC_KEY, &key),
            (tag::PERMISSIONS, &[1]),
        ]);
        let reply = handle(&mut store, &admin, &same_key);
        assert_eq!((reply.response, reply.changed), (vec![6, 1, 2], false));
        assert_eq!(store.pairings.len(), 1);
    }

    #[test]
    fn refuses_more_than_sixteen_pairings() {
        let mut store = paired_store();
        let admin = as_admin(&store);
        for i in 1..=MAX_PAIRINGS {
            let id = format!("controller-{i}");
            let body = tlv8::encode(&[
                (tag::METHOD, &[ADD]),
                (tag::IDENTIFIER, id.as_bytes()),
                (tag::PUBLIC_KEY, &[i as u8; 32]),
                (tag::PERMISSIONS, &[0]),
            ]);
            let expected: &[u8] = if i < MAX_PAIRINGS {
                &[6, 1, 2]
            } else {
                &[6, 1, 2, 7, 1, 4]
            };
            assert_eq!(handle(&mut store, &admin, &body).response, expected);
        }
    }

    #[test]
    fn removing_an_unknown_identifier_succeeds_without_change() {
        let mut store = paired_store();
        let admin = as_admin(&store);
        let body = tlv8::encode(&[(tag::METHOD, &[REMOVE]), (tag::IDENTIFIER, b"nobody")]);
        let reply = handle(&mut store, &admin, &body);
        assert_eq!((reply.response, reply.changed), (vec![6, 1, 2], false));
        assert_eq!(store.pairings.len(), 1);
    }
}
