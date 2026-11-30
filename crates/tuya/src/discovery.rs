//! Discovery broadcasts. Every few seconds a 3.5 bulb broadcasts a frame to
//! UDP 6667 sealed with a public key (md5 of a constant baked into every
//! Tuya app; tinytuya `core/udp_helper.py`). It names the bulb's device id
//! and current IP, which is how the driver finds a bulb that has moved.

use std::net::IpAddr;
use std::sync::LazyLock;

use md5::{Digest, Md5};
use serde::Deserialize;

use crate::crypto::Key;
use crate::frame;
use crate::message::Reply;

/// UDP port the broadcasts arrive on.
pub(crate) const PORT: u16 = 6667;

static BROADCAST_KEY: LazyLock<Key> =
    LazyLock::new(|| Key::new(Md5::digest(b"yGAdlopoPVldABfn").into()));

/// A bulb saying where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Announcement {
    /// Tuya device id (`gwId`).
    pub(crate) device_id: String,
    /// The bulb's current address.
    pub(crate) ip: IpAddr,
}

#[derive(Deserialize)]
struct Broadcast {
    ip: String,
    #[serde(rename = "gwId")]
    gw_id: String,
}

/// The announcement in one datagram, or `None` for anything else (other
/// protocol versions, other software, corrupt packets).
pub(crate) fn decode(datagram: &[u8]) -> Option<Announcement> {
    let frame = frame::open(&BROADCAST_KEY, datagram).ok()?;
    let reply = Reply::parse(&frame.payload);
    // The Tuya app pads with NULs; tinytuya trims them too.
    let broadcast: Broadcast = serde_json::from_slice(trim_nuls(reply.body)).ok()?;
    Some(Announcement {
        device_id: broadcast.gw_id,
        ip: broadcast.ip.parse().ok()?,
    })
}

fn trim_nuls(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().rposition(|&b| b != 0).map_or(0, |at| at + 1);
    bytes.get(..end).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vectors::{self, hex};

    #[test]
    fn key_is_tinytuyas() {
        let expected = vectors::key(&vectors::get()["discovery"]["udp_key"]);
        assert_eq!(*BROADCAST_KEY, expected);
    }

    #[test]
    fn decodes_tinytuya_vectors() {
        let all = vectors::get();
        for name in ["broadcast", "padded"] {
            let case = &all["discovery"][name];
            let announcement = decode(&hex(&case["frame"])).unwrap();
            assert_eq!(
                announcement.device_id,
                case["json"]["gwId"].as_str().unwrap()
            );
            assert_eq!(
                announcement.ip.to_string(),
                case["json"]["ip"].as_str().unwrap()
            );
        }
    }

    #[test]
    fn ignores_foreign_datagrams() {
        assert_eq!(decode(b"hello"), None);
        let mut bytes = hex(&vectors::get()["discovery"]["broadcast"]["frame"]);
        bytes[60] ^= 0x80;
        assert_eq!(decode(&bytes), None);
    }

    #[test]
    fn trims_only_trailing_nuls() {
        assert_eq!(trim_nuls(b"{}\0\0"), b"{}");
        assert_eq!(trim_nuls(b"\0\0"), b"");
        assert_eq!(trim_nuls(b"{}"), b"{}");
    }
}
