//! What travels inside frames, laid out as tinytuya does
//! (`core/XenonDevice.py`: `generate_payload`, `_encode_message`,
//! `_decode_payload`): the requests this driver sends and the replies and
//! pushes a bulb sends back.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::crypto::MAC_LEN;
use crate::frame::Command;
use crate::session::NONCE_LEN;

/// `"3.5"` and 12 zero bytes: prefixes CONTROL_NEW payloads and status pushes.
const VERSION_HEADER: &[u8; 15] = b"3.5\0\0\0\0\0\0\0\0\0\0\0\0";
/// Length of the return code at the start of every bulb payload.
const RETURN_CODE_LEN: usize = 4;

/// A message from this driver to a bulb.
#[derive(Debug)]
pub(crate) enum Request<'a> {
    /// Handshake step 1: the client nonce.
    SessionStart(&'a [u8; NONCE_LEN]),
    /// Handshake step 3: proof that the client holds the local key.
    SessionFinish(&'a [u8; MAC_LEN]),
    /// Keep-alive.
    Heartbeat {
        /// The bulb's device id (`gwId`).
        device_id: &'a str,
    },
    /// Ask for every data point.
    Query,
    /// Set data points.
    Control {
        /// Data point id → value.
        dps: &'a Map<String, Value>,
        /// Seconds since the Unix epoch, sent as `t`.
        unix_time: u64,
    },
}

#[derive(Serialize)]
struct HeartbeatBody<'a> {
    #[serde(rename = "gwId")]
    gw_id: &'a str,
    #[serde(rename = "devId")]
    dev_id: &'a str,
}

/// `{"protocol":5,"t":…,"data":{"dps":{…}}}`, fields in tinytuya's order.
#[derive(Serialize)]
struct ControlBody<'a> {
    protocol: u8,
    t: u64,
    data: ControlData<'a>,
}

#[derive(Serialize)]
struct ControlData<'a> {
    dps: &'a Map<String, Value>,
}

impl Request<'_> {
    /// The frame command this request travels as.
    pub(crate) const fn command(&self) -> Command {
        match self {
            Self::SessionStart(_) => Command::SESSION_START,
            Self::SessionFinish(_) => Command::SESSION_FINISH,
            Self::Heartbeat { .. } => Command::HEARTBEAT,
            Self::Query => Command::QUERY,
            Self::Control { .. } => Command::CONTROL,
        }
    }

    /// The clear payload. JSON is compact: bulbs ignore requests with spaces.
    pub(crate) fn payload(&self) -> Result<Vec<u8>, serde_json::Error> {
        match *self {
            Self::SessionStart(nonce) => Ok(nonce.to_vec()),
            Self::SessionFinish(proof) => Ok(proof.to_vec()),
            Self::Heartbeat { device_id } => serde_json::to_vec(&HeartbeatBody {
                gw_id: device_id,
                dev_id: device_id,
            }),
            Self::Query => Ok(b"{}".to_vec()),
            Self::Control { dps, unix_time } => {
                let body = ControlBody {
                    protocol: 5,
                    t: unix_time,
                    data: ControlData { dps },
                };
                Ok([&VERSION_HEADER[..], &serde_json::to_vec(&body)?].concat())
            }
        }
    }
}

/// A bulb payload split into its parts.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Reply<'a> {
    /// 0 on success. Absent when the payload starts straight with JSON.
    pub(crate) return_code: Option<u32>,
    /// What follows the return code and version header: JSON, a handshake
    /// response, or nothing.
    pub(crate) body: &'a [u8],
}

impl<'a> Reply<'a> {
    /// Splits a decrypted bulb payload.
    pub(crate) fn parse(payload: &'a [u8]) -> Self {
        let (return_code, rest) = split_return_code(payload);
        Self {
            return_code,
            body: rest.strip_prefix(VERSION_HEADER).unwrap_or(rest),
        }
    }

    /// The data points the body reports, under `dps` or `data.dps`.
    pub(crate) fn dps(&self) -> Option<Map<String, Value>> {
        let Ok(Value::Object(mut json)) = serde_json::from_slice::<Value>(self.body) else {
            return None;
        };
        match json.remove("dps") {
            Some(Value::Object(dps)) => Some(dps),
            _ => match json.remove("data")?.as_object_mut()?.remove("dps")? {
                Value::Object(dps) => Some(dps),
                _ => None,
            },
        }
    }
}

/// Bulbs put a 4-byte return code before every payload; tinytuya strips it
/// unconditionally. Discovery broadcasts may omit it, so JSON is left alone.
fn split_return_code(payload: &[u8]) -> (Option<u32>, &[u8]) {
    match payload.split_first_chunk::<RETURN_CODE_LEN>() {
        Some((code, rest)) if !payload.starts_with(b"{") => (Some(u32::from_be_bytes(*code)), rest),
        _ => (None, payload),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_return_code_and_version_header() {
        let payload = [
            &[0, 0, 0, 1][..],
            VERSION_HEADER,
            b"{\"dps\":{\"20\":true}}",
        ]
        .concat();
        let reply = Reply::parse(&payload);
        assert_eq!(reply.return_code, Some(1));
        assert_eq!(reply.body, b"{\"dps\":{\"20\":true}}");
        assert_eq!(reply.dps().unwrap()["20"], Value::Bool(true));
    }

    #[test]
    fn accepts_bare_json_and_empty_acks() {
        let bare = Reply::parse(b"{\"data\":{\"dps\":{\"22\":10}}}");
        assert_eq!(bare.return_code, None);
        assert_eq!(bare.dps().unwrap()["22"], 10);
        let ack = Reply::parse(&[0, 0, 0, 0]);
        assert_eq!((ack.return_code, ack.body), (Some(0), &b""[..]));
        assert_eq!(ack.dps(), None);
        assert_eq!(Reply::parse(b"").body, b"");
    }

    #[test]
    fn ignores_json_without_dps() {
        assert_eq!(Reply::parse(b"{\"data\":{\"x\":1}}").dps(), None);
        assert_eq!(Reply::parse(b"{\"dps\":3}").dps(), None);
        assert_eq!(Reply::parse(b"not json").dps(), None);
    }
}
