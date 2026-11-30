//! End to end through the public API: a fresh identity, an in-test
//! controller pairing with the setup code, verifying, talking over the
//! encrypted channel, managing pairings, and the store surviving a restart.

use crate::testing::{TestController, decode};
use crate::tlv8::{self, Refusal, tag};
use crate::{Handshake, Identity, Store, pairings};

fn fresh_store() -> Store {
    Store {
        identity: Identity::generate().unwrap(),
        pairings: Vec::new(),
        config_number: 1,
        config_hash: String::new(),
    }
}

#[test]
fn pair_verify_and_talk() {
    let mut store = fresh_store();
    let code = store.identity.setup_code.clone();
    let iphone = TestController::new("3F2A1B0C-9D8E-4F7A-8B6C-5D4E3F2A1B0C", [0x11; 32]);

    // Pair-setup, then pair-verify on the same connection, as iOS does.
    let mut connection = Handshake::default();
    iphone.pair_setup(&mut connection, &mut store, &code);
    assert_eq!(store.pairings.len(), 1);
    assert!(store.pairings[0].admin);
    assert_eq!(store.pairings[0].public_key, iphone.public_key());
    let (session, mut iphone_end) = iphone.pair_verify(&mut connection, &store);
    assert_eq!(session.controller.id, iphone.id);
    assert!(session.controller.admin);
    let mut accessory_end = session.cipher;

    // Requests and responses, including multi-frame bodies and split reads.
    let request = b"GET /accessories HTTP/1.1\r\nHost: bridge\r\n\r\n".to_vec();
    let mut wire = iphone_end.seal(&request);
    let mut buffer = wire.split_off(10);
    let mut received = wire;
    assert_eq!(accessory_end.open(&mut received), Ok(None));
    received.append(&mut buffer);
    assert_eq!(accessory_end.open(&mut received), Ok(Some(request)));
    let response = vec![b'{'; 5000];
    let mut wire = accessory_end.seal(&response);
    assert_eq!(iphone_end.open(&mut wire), Ok(Some(response)));

    // A second connection verifies independently.
    let (again, _) = iphone.pair_verify(&mut Handshake::default(), &store);
    assert_eq!(again.controller, session.controller);
}

#[test]
fn second_pair_setup_is_refused_once_paired() {
    let mut store = fresh_store();
    let code = store.identity.setup_code.clone();
    let iphone = TestController::new("3F2A1B0C-9D8E-4F7A-8B6C-5D4E3F2A1B0C", [0x11; 32]);
    iphone.pair_setup(&mut Handshake::default(), &mut store, &code);
    let intruder = Handshake::default().pair_setup(
        &mut store,
        &tlv8::encode(&[(tag::METHOD, &[0]), (tag::STATE, &[1])]),
    );
    assert_eq!(intruder.response, tlv8::refusal(2, Refusal::Unavailable));
    assert!(!intruder.paired);
}

#[test]
fn shared_users_and_unpairing() {
    let mut store = fresh_store();
    let code = store.identity.setup_code.clone();
    let owner = TestController::new("3F2A1B0C-9D8E-4F7A-8B6C-5D4E3F2A1B0C", [0x11; 32]);
    let guest = TestController::new("A1B2C3D4-E5F6-4789-9ABC-DEF012345678", [0x22; 32]);
    owner.pair_setup(&mut Handshake::default(), &mut store, &code);
    let (owner_session, _) = owner.pair_verify(&mut Handshake::default(), &store);

    // The owner shares the home: the guest becomes a non-admin pairing.
    let add = tlv8::encode(&[
        (tag::STATE, &[1]),
        (tag::METHOD, &[3]),
        (tag::IDENTIFIER, guest.id.as_bytes()),
        (tag::PUBLIC_KEY, &guest.public_key()),
        (tag::PERMISSIONS, &[0]),
    ]);
    let reply = pairings(&mut store, &owner_session.controller, &add);
    assert_eq!((reply.response, reply.changed), (vec![6, 1, 2], true));
    let (guest_session, _) = guest.pair_verify(&mut Handshake::default(), &store);
    assert!(!guest_session.controller.admin);

    // Guests may not manage pairings.
    let list = tlv8::encode(&[(tag::STATE, &[1]), (tag::METHOD, &[5])]);
    let refused = pairings(&mut store, &guest_session.controller, &list);
    assert_eq!(refused.response, tlv8::refusal(2, Refusal::Authentication));

    // Removing the owner (the last admin) unpairs everyone.
    let remove = tlv8::encode(&[
        (tag::STATE, &[1]),
        (tag::METHOD, &[4]),
        (tag::IDENTIFIER, owner.id.as_bytes()),
    ]);
    let reply = pairings(&mut store, &owner_session.controller, &remove);
    assert_eq!(reply.removed, [owner.id.clone(), guest.id.clone()]);
    assert!(reply.changed && !store.is_paired());
    let refused = Handshake::default().pair_verify(
        &store,
        &tlv8::encode(&[(tag::STATE, &[1]), (tag::PUBLIC_KEY, &[9; 32])]),
    );
    assert_eq!(
        decode(&refused.response).get_byte(tag::ERROR),
        Some(Refusal::Authentication as u8)
    );
}

#[test]
fn pairing_survives_a_restart() {
    let dir = std::env::temp_dir().join(format!("lights-hap-pairing-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("hap.json");
    let mut store = fresh_store();
    let code = store.identity.setup_code.clone();
    let iphone = TestController::new("3F2A1B0C-9D8E-4F7A-8B6C-5D4E3F2A1B0C", [0x11; 32]);
    iphone.pair_setup(&mut Handshake::default(), &mut store, &code);
    store.save(&path).unwrap();

    let restarted = Store::load(&path).unwrap();
    assert_eq!(restarted.identity.public_key(), store.identity.public_key());
    let (session, _) = iphone.pair_verify(&mut Handshake::default(), &restarted);
    assert_eq!(session.controller.id, iphone.id);
    std::fs::remove_dir_all(dir).unwrap();
}
