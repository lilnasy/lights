//! The control-socket protocol between the daemon and the `lights` CLI.
//!
//! One JSON object per line in each direction: the CLI sends a [`Request`],
//! the daemon answers with one [`Response`] and closes the connection.
//! Field names are the stable interface agents read; keep them plain.

use serde::{Deserialize, Serialize};

/// What the CLI asks the daemon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "kebab-case")]
pub enum Request {
    /// Every light's state.
    Status,
    /// Change one light.
    Set {
        /// A light slug, e.g. `desk-lamp`.
        light: String,
        /// What to change.
        change: ChangeSpec,
    },
    /// Health checks for the whole system.
    Doctor,
    /// Exit cleanly so launchd restarts the daemon (picks up a new binary).
    Restart,
}

/// A change in plain units. Ranges are validated by the daemon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeSpec {
    /// Turn on or off.
    pub on: Option<bool>,
    /// Percent, 1–100.
    pub brightness: Option<u8>,
    /// White temperature in kelvin.
    pub kelvin: Option<u16>,
    /// Hue in degrees, 0–359.
    pub hue: Option<u16>,
    /// Saturation in percent, 0–100.
    pub saturation: Option<u8>,
}

/// The daemon's answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "response", rename_all = "kebab-case")]
pub enum Response {
    /// Answer to [`Request::Status`] and [`Request::Set`].
    Status {
        /// The daemon's mode: `standby`, `drivers` or `bridge`.
        #[serde(default)]
        mode: Option<String>,
        /// One entry per light.
        lights: Vec<LightReport>,
    },
    /// Answer to [`Request::Doctor`].
    Doctor {
        /// Every check, passing or not.
        checks: Vec<Check>,
    },
    /// The request was done and has nothing to report.
    Done,
    /// The request failed.
    Error {
        /// One line for a human or an agent.
        message: String,
    },
}

/// One light, as the CLI shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LightReport {
    /// Slug, e.g. `desk-lamp`.
    pub light: String,
    /// The name in Apple Home.
    pub name: String,
    /// The bulb answered recently.
    pub online: bool,
    /// Lit.
    pub on: bool,
    /// Percent.
    pub brightness: u8,
    /// `2700K` or `hue 30 sat 50`.
    pub color: String,
    /// Current LAN address, if known.
    pub address: Option<String>,
    /// Seconds since the bulb was last heard from.
    pub seen_seconds_ago: Option<u64>,
    /// Why it is offline or degraded.
    pub note: Option<String>,
}

/// One health check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    /// Short name, e.g. `homekit-listener`.
    pub name: String,
    /// Passing.
    pub ok: bool,
    /// What was found.
    pub detail: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_format_is_tagged_kebab_case() {
        let set = Request::Set {
            light: "desk-lamp".into(),
            change: ChangeSpec {
                on: Some(true),
                ..ChangeSpec::default()
            },
        };
        let json = serde_json::to_string(&set).unwrap();
        assert!(
            json.starts_with(r#"{"request":"set","light":"desk-lamp""#),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), set);
        assert_eq!(
            serde_json::to_string(&Response::Done).unwrap(),
            r#"{"response":"done"}"#
        );
    }
}
