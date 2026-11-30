//! Datagrams from bulbs: replies to our requests and unsolicited pushes.
//!
//! Parsing is lenient like pywizlight's: unknown fields are ignored and a
//! datagram that is not WiZ JSON (the app's `test` probes, garbage) is
//! dropped. Everything a bulb says becomes an [`Inbound`].

use lights_domain::Mac;
use serde::Deserialize;

/// The light fields of a `getPilot` result or a `syncPilot` push. Numbers are
/// read as `f64` so a firmware that sends `50.0` instead of `50` still parses.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct PilotFields {
    /// Lit or not.
    pub state: Option<bool>,
    /// Brightness in percent.
    pub dimming: Option<f64>,
    /// White temperature in kelvin; 0 or absent in colour mode.
    pub temp: Option<f64>,
    /// Red, 0–255.
    pub r: Option<f64>,
    /// Green, 0–255.
    pub g: Option<f64>,
    /// Blue, 0–255.
    pub b: Option<f64>,
    /// Warm white, 0–255.
    pub w: Option<f64>,
    /// Running scene; 0 when none.
    #[serde(rename = "sceneId")]
    pub scene_id: Option<f64>,
    /// Present while a rhythm (schedule) drives the bulb.
    #[serde(rename = "schdPsetId")]
    pub schedule: Option<serde_json::Value>,
    /// Signal strength in dBm.
    pub rssi: Option<f64>,
}

/// One datagram from a bulb.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Inbound {
    /// The sender's MAC, when the message carries one (`setPilot` replies do not).
    pub mac: Option<Mac>,
    /// What it said.
    pub kind: Kind,
}

/// What a bulb said.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind {
    /// Its current light: a `getPilot` reply or a `syncPilot` push.
    Pilot(PilotFields),
    /// It exists: a `registration` or `getSystemConfig` reply (discovery), or
    /// `firstBeat` right after it booted.
    Hello {
        /// Sent at boot (`firstBeat`): it has forgotten our push registration.
        booted: bool,
    },
    /// It accepted a `setPilot`.
    Applied,
    /// It answered a request with an error.
    Refused {
        /// The refused method, when the bulb names it.
        method: Option<String>,
        /// The bulb's explanation.
        reason: String,
    },
}

#[derive(Deserialize)]
struct Envelope {
    method: Option<String>,
    params: Option<Body>,
    result: Option<Body>,
    error: Option<Fault>,
}

#[derive(Deserialize)]
struct Body {
    mac: Option<String>,
    success: Option<bool>,
    #[serde(flatten)]
    pilot: PilotFields,
}

#[derive(Deserialize)]
struct Fault {
    code: Option<i64>,
    message: Option<String>,
}

/// Decode one datagram; `None` for anything that is not a message we use.
pub(crate) fn parse(datagram: &[u8]) -> Option<Inbound> {
    let envelope: Envelope = serde_json::from_slice(datagram).ok()?;
    if let Some(fault) = envelope.error {
        let reason = format!(
            "{} (code {})",
            fault.message.as_deref().unwrap_or("error"),
            fault.code.unwrap_or_default()
        );
        let method = envelope.method;
        return Some(Inbound {
            mac: None,
            kind: Kind::Refused { method, reason },
        });
    }
    let method = envelope.method?;
    let body = match method.as_str() {
        "syncPilot" | "firstBeat" => envelope.params?,
        _ => envelope.result?,
    };
    let mac = body.mac.as_deref().and_then(|text| text.parse().ok());
    let kind = classify(&method, body)?;
    Some(Inbound { mac, kind })
}

fn classify(method: &str, body: Body) -> Option<Kind> {
    let kind = match method {
        "getPilot" | "syncPilot" => Kind::Pilot(body.pilot),
        "registration" | "getSystemConfig" => Kind::Hello { booted: false },
        "firstBeat" => Kind::Hello { booted: true },
        "setPilot" if body.success == Some(false) => Kind::Refused {
            method: Some(method.to_owned()),
            reason: "success: false".to_owned(),
        },
        "setPilot" => Kind::Applied,
        _ => return None,
    };
    Some(kind)
}

#[cfg(test)]
mod tests {
    //! Message shapes from pywizlight 0.6.3's own tests (`tests/fake_bulb.py`,
    //! `tests/test_push_manager.py`) and the bulbs' documented replies.
    use super::*;

    fn mac() -> Option<Mac> {
        "a8bb5006033d".parse().ok()
    }

    #[test]
    fn get_pilot_reply() {
        let reply = br#"{"method":"getPilot","env":"pro","result":{"mac":"ABCABCABCABC","rssi":-62,"src":"udp","state":false,"sceneId":0,"r":255,"g":127,"b":0,"c":0,"w":0,"temp":0,"dimming":13}}"#;
        let inbound = parse(reply).unwrap();
        assert_eq!(inbound.mac, "abcabcabcabc".parse().ok());
        let Kind::Pilot(fields) = inbound.kind else {
            panic!("{inbound:?}")
        };
        assert_eq!(fields.state, Some(false));
        assert_eq!(fields.dimming, Some(13.0));
        assert_eq!(
            [fields.r, fields.g, fields.b, fields.w],
            [255.0, 127.0, 0.0, 0.0].map(Some)
        );
        assert_eq!(fields.temp, Some(0.0));
        assert_eq!(fields.rssi, Some(-62.0));
    }

    #[test]
    fn sync_pilot_push() {
        let push = br#"{"method":"syncPilot","env":"pro","params":{"mac":"a8bb5006033d","rssi":-71,"src":"hb","mqttCd":255,"ts":1644593327,"pc":660,"state":false,"sceneId":0,"temp":6500,"dimming":100}}"#;
        let inbound = parse(push).unwrap();
        assert_eq!(inbound.mac, mac());
        let Kind::Pilot(fields) = inbound.kind else {
            panic!("{inbound:?}")
        };
        assert_eq!(fields.temp, Some(6500.0));
        assert_eq!(fields.scene_id, Some(0.0));
        assert_eq!(fields.schedule, None);
    }

    #[test]
    fn hellos() {
        let registration =
            br#"{"method":"registration","env":"pro","result":{"mac":"a8bb5006033d","success":true}}"#;
        let first_beat = br#"{"method":"firstBeat","env":"pro","params":{"mac":"a8bb5006033d"}}"#;
        assert_eq!(
            parse(registration),
            Some(Inbound {
                mac: mac(),
                kind: Kind::Hello { booted: false }
            })
        );
        assert_eq!(
            parse(first_beat),
            Some(Inbound {
                mac: mac(),
                kind: Kind::Hello { booted: true }
            })
        );
    }

    #[test]
    fn system_config_replies_are_hellos() {
        // pywizlight `tests/fake_bulb.py` SYSTEM_CONFIGS, ESP01_SHRGB_03 1.25.0.
        let reply = br#"{"method":"getSystemConfig","env":"pro","result":{"mac":"a8bb5006033d","homeId":653906,"roomId":989983,"moduleName":"ESP01_SHRGB_03","fwVersion":"1.25.0","groupId":0,"drvConf":[30,1],"ewf":[255,0,255,255,0,0,0],"ewfHex":"ff00ffff000000","ping":0}}"#;
        let older = br#"{"method":"getSystemConfig","env":"pro","result":{"mac":"a8bb50df7693","homeId":5385975,"roomId":8201410,"homeLock":false,"pairingLock":false,"typeId":0,"moduleName":"ESP10_SOCKET_06","fwVersion":"1.16.71","groupId":0,"drvConf":[20,2]}}"#;
        let hello = Kind::Hello { booted: false };
        assert_eq!(
            parse(reply),
            Some(Inbound {
                mac: mac(),
                kind: hello.clone()
            })
        );
        let older = parse(older).unwrap();
        assert_eq!(
            (older.mac, older.kind),
            ("a8bb50df7693".parse().ok(), hello)
        );
    }

    #[test]
    fn set_pilot_replies_carry_no_mac() {
        let ok = br#"{"method":"setPilot","env":"pro","result":{"success":true}}"#;
        assert_eq!(
            parse(ok),
            Some(Inbound {
                mac: None,
                kind: Kind::Applied
            })
        );
        let failed = br#"{"method":"setPilot","env":"pro","result":{"success":false}}"#;
        assert!(matches!(parse(failed).unwrap().kind, Kind::Refused { .. }));
    }

    #[test]
    fn errors_are_refusals() {
        let not_found =
            br#"{"method":"getModelConfig","env":"pro","error":{"code":-32601,"message":"Method not found"}}"#;
        let Kind::Refused { method, reason } = parse(not_found).unwrap().kind else {
            panic!()
        };
        assert_eq!(method.as_deref(), Some("getModelConfig"));
        assert_eq!(reason, "Method not found (code -32601)");
        let parse_error = br#"{"env":"pro","error":{"code":-32700,"message":"Parse error"}}"#;
        assert!(matches!(
            parse(parse_error).unwrap().kind,
            Kind::Refused { method: None, .. }
        ));
    }

    #[test]
    fn junk_is_ignored() {
        assert_eq!(parse(b"test"), None);
        assert_eq!(parse(b"GARBAGE"), None);
        assert_eq!(parse(br#"{"method":"getUserConfig","result":{}}"#), None);
        assert_eq!(parse(br#"{"method":"syncPilot"}"#), None);
        assert_eq!(
            parse(br#"{"method":"getPilot","result":{"state":"yes"}}"#),
            None
        );
    }

    #[test]
    fn rhythm_and_bad_mac() {
        let push = br#"{"method":"syncPilot","params":{"mac":"nope","state":true,"schdPsetId":9,"dimming":70}}"#;
        let inbound = parse(push).unwrap();
        assert_eq!(inbound.mac, None);
        let Kind::Pilot(fields) = inbound.kind else {
            panic!()
        };
        assert!(fields.schedule.is_some());
    }
}
