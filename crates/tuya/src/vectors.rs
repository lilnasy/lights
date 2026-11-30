//! Test vectors from the reference implementations, and end-to-end checks
//! that combine the pure layers exactly as a session does.
//!
//! `tinytuya_vectors.json` was generated with tinytuya 1.18.0 and tuya_local
//! using a dummy key and device id; its `_provenance` field says exactly how.
//! The discovery broadcasts are synthetic (fictional ids, documentation-range
//! IPs) but sealed in the real format under the public discovery key.

use serde_json::Value;

use crate::crypto::{IV_LEN, Key};

/// The whole vector file.
pub(crate) fn get() -> Value {
    serde_json::from_str(include_str!("tinytuya_vectors.json")).unwrap()
}

/// A hex string field as bytes.
pub(crate) fn hex(value: &Value) -> Vec<u8> {
    let text = value.as_str().unwrap();
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

/// A hex string field as a fixed-size array.
pub(crate) fn array<const N: usize>(value: &Value) -> [u8; N] {
    hex(value).try_into().unwrap()
}

/// A hex string field as a key.
pub(crate) fn key(value: &Value) -> Key {
    Key::new(array(value))
}

/// A hex string field as an IV.
pub(crate) fn iv(value: &Value) -> [u8; IV_LEN] {
    array(value)
}

mod end_to_end {
    use super::*;
    use crate::frame::{self, Command, Frame};
    use crate::message::{self, Request};
    use crate::session::Handshake;

    fn sealed(key: &Key, seqno: u32, request: &Request<'_>, iv: [u8; IV_LEN]) -> Vec<u8> {
        let frame = Frame {
            seqno,
            command: request.command(),
            payload: request.payload().unwrap(),
        };
        frame::seal(key, &frame, iv).unwrap()
    }

    #[test]
    fn handshake_matches_tinytuya_byte_for_byte() {
        let all = get();
        let hs = &all["handshake"];
        let local_key = key(&all["key"]);
        let client_iv = iv(&hs["client_iv"]);
        let handshake = Handshake::new(local_key.clone(), array(&hs["local_nonce"]));

        let start = Request::SessionStart(handshake.start());
        assert_eq!(sealed(&local_key, 1, &start, client_iv), hex(&hs["start"]));

        let response = frame::open(&local_key, &hex(&hs["response"])).unwrap();
        assert_eq!(response.command, Command::SESSION_RESPONSE);
        let reply = message::Reply::parse(&response.payload);
        let established = handshake.finish(reply.body).unwrap();

        let finish = Request::SessionFinish(&established.finish);
        assert_eq!(
            sealed(&local_key, 2, &finish, client_iv),
            hex(&hs["finish"])
        );
        assert_eq!(established.session_key, key(&hs["session_key"]));
    }

    #[test]
    fn requests_match_tinytuya_byte_for_byte() {
        let all = get();
        let session_key = key(&all["handshake"]["session_key"]);
        let client_iv = iv(&all["handshake"]["client_iv"]);
        let dps = serde_json::json!({"20": true, "21": "colour", "24": "00f003e8019a"});
        let device_id = all["device_id"].as_str().unwrap();
        let cases = [
            (
                "control",
                Request::Control {
                    dps: dps.as_object().unwrap(),
                    unix_time: 1_700_000_000,
                },
            ),
            ("heartbeat", Request::Heartbeat { device_id }),
            ("query", Request::Query),
        ];
        for (name, request) in cases {
            let expected = &all[name];
            let payload = request.payload().unwrap();
            assert!(payload.ends_with(expected["payload"].as_str().unwrap().as_bytes()));
            let seqno = u32::try_from(expected["seqno"].as_u64().unwrap()).unwrap();
            assert_eq!(
                request.command().0,
                u32::try_from(expected["cmd"].as_u64().unwrap()).unwrap()
            );
            assert_eq!(
                sealed(&session_key, seqno, &request, client_iv),
                hex(&expected["frame"]),
                "{name}"
            );
        }
    }

    #[test]
    fn bulb_frames_decode_like_tinytuya() {
        let all = get();
        let session_key = key(&all["handshake"]["session_key"]);
        for case in all["inbound"].as_array().unwrap() {
            let frame = frame::open(&session_key, &hex(&case["frame"])).unwrap();
            assert_eq!(u64::from(frame.command.0), case["cmd"].as_u64().unwrap());
            let reply = message::Reply::parse(&frame.payload);
            assert_eq!(reply.return_code, Some(0));
            let dps = reply.dps().map_or(Value::Null, Value::Object);
            assert_eq!(dps, case["dps"], "{case}");
        }
    }
}
