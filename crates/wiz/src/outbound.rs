//! Datagrams to bulbs, written byte-for-byte as pywizlight writes them so the
//! firmware sees exactly what it saw under Home Assistant.

use std::net::IpAddr;

use lights_domain::color::Rgbw;
use lights_domain::{Brightness, Kelvin, Mac};

use crate::inbound::PilotFields;

/// Port every bulb listens on.
pub(crate) const BULB_PORT: u16 = 38899;
/// Port bulbs push to; we send from it so replies come back to it too.
pub(crate) const PUSH_PORT: u16 = 38900;

/// Discovery broadcast (pywizlight `REGISTER_MESSAGE`): `register:false`
/// makes every bulb answer with its MAC without registering anyone.
pub(crate) const DISCOVERY: &[u8] = br#"{"method":"registration","params":{"phoneMac":"AAAAAAAAAAAA","register":false,"phoneIp":"1.2.3.4","id":"1"}}"#;

/// Ask a bulb for its current light.
pub(crate) const GET_PILOT: &[u8] = br#"{"method":"getPilot","params":{}}"#;

/// Ask one host for its identity (pywizlight `getBulbConfig`). Sent to each
/// host in turn, it finds bulbs where broadcasts do not reach them.
pub(crate) const GET_SYSTEM_CONFIG: &[u8] = br#"{"method":"getSystemConfig","params":{}}"#;

/// Where a datagram goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// Every bulb on the LAN.
    Broadcast,
    /// One bulb.
    Bulb(IpAddr),
}

/// One datagram to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Datagram {
    /// Where.
    pub to: Target,
    /// The JSON bytes.
    pub payload: Vec<u8>,
}

/// Ask a bulb to push `syncPilot` to `phone_ip`:38900 (pywizlight
/// `PushManager.register_msg`). It forgets after a while, so this is resent.
pub(crate) fn register(phone_ip: IpAddr, phone_mac: Mac) -> Vec<u8> {
    let mac = phone_mac.compact();
    format!(
        r#"{{"params":{{"phoneIp":"{phone_ip}","register":true,"phoneMac":"{mac}"}},"method":"registration"}}"#
    )
    .into_bytes()
}

/// The WiZ `dimming` value: brightness in percent, never below 10 because
/// the hardware cannot go lower (pywizlight `PilotBuilder._set_brightness`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Dimming(u8);

impl Dimming {
    /// Dimmest value the bulbs accept.
    const MIN: u8 = 10;

    /// The percent sent to the bulb.
    pub fn percent(self) -> u8 {
        self.0
    }
}

impl From<Brightness> for Dimming {
    fn from(brightness: Brightness) -> Self {
        Self(brightness.percent().max(Self::MIN))
    }
}

/// What one `setPilot` tells a bulb to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Setting {
    /// Dark.
    Off,
    /// Lit as it was before it went dark (`{"state":true}`, HomeKit On).
    On,
    /// Lit at a new brightness, colour, scene or rhythm untouched.
    Dim {
        /// Brightness.
        dimming: Dimming,
    },
    /// Lit white.
    White {
        /// Brightness.
        dimming: Dimming,
        /// Temperature, already inside the bulb's range.
        temp: Kelvin,
    },
    /// Lit in colour.
    Colour {
        /// Brightness.
        dimming: Dimming,
        /// Colour and white channels.
        rgbw: Rgbw,
    },
}

impl Setting {
    /// The `setPilot` request, as pywizlight's `turn_on`/`turn_off` send it.
    pub fn request(&self) -> Vec<u8> {
        let params = match *self {
            Self::Off => r#"{"state":false}"#.to_owned(),
            Self::On => r#"{"state":true}"#.to_owned(),
            Self::Dim { dimming } => {
                format!(r#"{{"dimming":{},"state":true}}"#, dimming.percent())
            }
            Self::White { dimming, temp } => format!(
                r#"{{"dimming":{},"temp":{},"state":true}}"#,
                dimming.percent(),
                temp.get()
            ),
            Self::Colour { dimming, rgbw } => format!(
                r#"{{"dimming":{},"r":{},"g":{},"b":{},"w":{},"state":true}}"#,
                dimming.percent(),
                rgbw.r,
                rgbw.g,
                rgbw.b,
                rgbw.w
            ),
        };
        format!(r#"{{"method":"setPilot","params":{params}}}"#).into_bytes()
    }

    /// Whether a reported pilot (push or poll) shows this setting took effect.
    /// Only this settles a command: `setPilot` replies carry no id, so a late
    /// one may belong to an older command.
    pub fn is_confirmed_by(&self, pilot: &PilotFields) -> bool {
        // Each pair is (what the bulb reports, what we sent).
        let fields: Vec<(Option<f64>, u16)> = match *self {
            Self::Off | Self::On => Vec::new(),
            Self::Dim { dimming } => vec![(pilot.dimming, dimming.percent().into())],
            Self::White { dimming, temp } => vec![
                (pilot.dimming, dimming.percent().into()),
                (pilot.temp, temp.get()),
            ],
            Self::Colour { dimming, rgbw } => vec![
                (pilot.dimming, dimming.percent().into()),
                (pilot.r, rgbw.r.into()),
                (pilot.g, rgbw.g.into()),
                (pilot.b, rgbw.b.into()),
                (pilot.w, rgbw.w.into()),
            ],
        };
        let lit = *self != Self::Off;
        pilot.state == Some(lit)
            && fields
                .into_iter()
                .all(|(seen, sent)| seen == Some(f64::from(sent)))
    }
}

#[cfg(test)]
mod tests {
    //! Requests against pywizlight 0.6.3's bytes (`pywizlight_vectors.json`,
    //! `requests`); setPilot bodies are covered with the mapping vectors.
    use super::*;
    use serde_json::Value;

    fn request(name: &str) -> String {
        let all: Value = serde_json::from_str(include_str!("pywizlight_vectors.json")).unwrap();
        all["requests"][name].as_str().unwrap().to_owned()
    }

    #[test]
    fn fixed_requests_match_pywizlight() {
        assert_eq!(DISCOVERY, request("discovery").as_bytes());
        assert_eq!(GET_PILOT, request("get_pilot").as_bytes());
        assert_eq!(GET_SYSTEM_CONFIG, request("get_system_config").as_bytes());
    }

    #[test]
    fn registration_matches_pywizlight() {
        let phone_mac = "0123456789ab".parse().unwrap();
        let bytes = register("192.168.1.20".parse().unwrap(), phone_mac);
        assert_eq!(String::from_utf8(bytes).unwrap(), request("register"));
    }

    #[test]
    fn dimming_never_below_ten() {
        assert_eq!(Dimming::from(Brightness::MIN).percent(), 10);
        assert_eq!(Dimming::from(Brightness::new(11).unwrap()).percent(), 11);
        assert_eq!(Dimming::from(Brightness::MAX).percent(), 100);
    }

    #[test]
    fn pushes_confirm_matching_white_and_partial_settings() {
        let white = Setting::White {
            dimming: Dimming(40),
            temp: Kelvin::new(2700).unwrap(),
        };
        let mut pilot = PilotFields {
            state: Some(true),
            dimming: Some(40.0),
            temp: Some(2700.0),
            ..PilotFields::default()
        };
        assert!(white.is_confirmed_by(&pilot));
        assert!(!Setting::Off.is_confirmed_by(&pilot));
        assert!(Setting::On.is_confirmed_by(&pilot));
        assert!(
            Setting::Dim {
                dimming: Dimming(40)
            }
            .is_confirmed_by(&pilot)
        );
        assert!(
            !Setting::Dim {
                dimming: Dimming(41)
            }
            .is_confirmed_by(&pilot)
        );
        pilot.dimming = Some(41.0);
        assert!(!white.is_confirmed_by(&pilot));
    }

    #[test]
    fn pushes_confirm_colours_channel_by_channel() {
        let rgbw = Rgbw {
            r: 255,
            g: 0,
            b: 0,
            w: 85,
        };
        let colour = Setting::Colour {
            dimming: Dimming(80),
            rgbw,
        };
        let mut pilot = PilotFields {
            state: Some(true),
            dimming: Some(80.0),
            r: Some(255.0),
            g: Some(0.0),
            b: Some(0.0),
            w: Some(85.0),
            ..PilotFields::default()
        };
        assert!(colour.is_confirmed_by(&pilot));
        pilot.g = Some(1.0);
        assert!(!colour.is_confirmed_by(&pilot));
        pilot.state = Some(false);
        assert!(Setting::Off.is_confirmed_by(&pilot));
    }
}
