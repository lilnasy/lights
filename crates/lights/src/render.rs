//! Plain-text rendering of daemon responses and diagnostics for the CLI.

use lights_core::control::{Check, LightReport, Response};
use lights_domain::{Color, LightState};
use lights_wiz::Pilot;

/// How the CLI shows a response, and whether it counts as a failure.
#[derive(Debug, PartialEq, Eq)]
pub struct Rendered {
    /// Text for stdout (or stderr when `failed`).
    pub text: String,
    /// Exit 1.
    pub failed: bool,
}

/// `response` as text: a table for status, one line per doctor check.
/// A failing doctor check or an error response is a failure.
pub fn response(response: &Response) -> Rendered {
    match response {
        Response::Status { mode, lights } => Rendered {
            text: status(mode.as_deref(), lights),
            failed: false,
        },
        Response::Doctor { checks } => doctor(checks),
        Response::Done => Rendered {
            text: "done".into(),
            failed: false,
        },
        Response::Error { message } => Rendered {
            text: format!("error: {message}"),
            failed: true,
        },
    }
}

/// `mode: drivers`, then one line per light.
fn status(mode: Option<&str>, lights: &[LightReport]) -> String {
    let mode = format!("mode: {}", mode.unwrap_or("unknown (older daemon)"));
    let lines: Vec<String> = if lights.is_empty() {
        vec!["no lights reported".into()]
    } else {
        lights.iter().map(status_line).collect()
    };
    format!("{mode}\n{}", lines.join("\n"))
}

/// `hall-light       on    40%  2700K           198.51.100.7     seen 3s ago`
pub fn status_line(light: &LightReport) -> String {
    let power = match (light.online, light.on) {
        (false, _) => "offline",
        (true, true) => "on",
        (true, false) => "off",
    };
    let address = light.address.as_deref().unwrap_or("-");
    let note = light
        .note
        .as_ref()
        .map(|note| format!("  ({note})"))
        .unwrap_or_default();
    format!(
        "{:<16} {power:<7} {:>3}%  {:<15} {address:<15}  {}{note}",
        light.light,
        light.brightness,
        light.color,
        seen(light.seen_seconds_ago),
    )
}

fn doctor(checks: &[Check]) -> Rendered {
    let failures = checks.iter().filter(|check| !check.ok).count();
    let mut lines: Vec<String> = checks
        .iter()
        .map(|check| {
            let verdict = if check.ok { "ok  " } else { "FAIL" };
            format!("{verdict}  {:<18} {}", check.name, check.detail)
        })
        .collect();
    lines.push(match failures {
        0 => format!("all {} checks passed", checks.len()),
        n => format!("{n} of {} checks failed", checks.len()),
    });
    Rendered {
        text: lines.join("\n"),
        failed: failures > 0,
    }
}

/// `seen 3s ago`, `seen 5m ago`, `never seen`.
pub fn seen(seconds_ago: Option<u64>) -> String {
    match seconds_ago {
        None => "never seen".into(),
        Some(s) if s < 120 => format!("seen {s}s ago"),
        Some(s) if s < 7200 => format!("seen {}m ago", s / 60),
        Some(s) if s < 172_800 => format!("seen {}h ago", s / 3600),
        Some(s) => format!("seen {}d ago", s / 86_400),
    }
}

/// `2700K` or `hue 30 sat 50`, as `lights status` shows colours.
pub fn color(color: Color) -> String {
    match color {
        Color::White(kelvin) => format!("{}K", kelvin.get()),
        Color::Hs { hue, saturation } => {
            format!("hue {} sat {}", hue.degrees(), saturation.percent())
        }
    }
}

/// A light state on one line: `on 40% 2700K`.
pub fn state(state: &LightState) -> String {
    let power = if state.on { "on" } else { "off" };
    format!(
        "{power} {}% {}",
        state.brightness.percent(),
        color(state.color)
    )
}

/// A WiZ bulb's direct reply, as text or as a JSON object.
pub fn pilot(pilot: &Pilot, json: bool) -> String {
    if json {
        return serde_json::json!({
            "mac": pilot.mac.to_string(),
            "on": pilot.state.on,
            "brightness": pilot.state.brightness.percent(),
            "color": color(pilot.state.color),
            "rssi": pilot.rssi,
        })
        .to_string();
    }
    let rssi = pilot
        .rssi
        .map(|dbm| format!("  rssi {dbm} dBm"))
        .unwrap_or_default();
    format!("{}  {}{rssi}", pilot.mac, state(&pilot.state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lights_domain::{Brightness, Hue, Kelvin, Saturation};

    fn report(online: bool) -> LightReport {
        LightReport {
            light: "hall-light".into(),
            name: "Hall Light".into(),
            online,
            on: true,
            brightness: 40,
            color: "2700K".into(),
            address: online.then(|| "198.51.100.7".into()),
            seen_seconds_ago: Some(3),
            note: (!online).then(|| "no reply to getPilot".into()),
        }
    }

    #[test]
    fn status_lines() {
        assert_eq!(
            status_line(&report(true)),
            "hall-light       on       40%  2700K           198.51.100.7     seen 3s ago"
        );
        assert_eq!(
            status_line(&report(false)),
            "hall-light       offline  40%  2700K           -                seen 3s ago  \
             (no reply to getPilot)"
        );
    }

    #[test]
    fn status_starts_with_the_mode() {
        let status = |mode: &str, lights| Response::Status {
            mode: Some(mode.into()),
            lights,
        };
        let text = response(&status("drivers", vec![report(true)])).text;
        assert!(text.starts_with("mode: drivers\nhall-light "), "{text}");
        let empty = response(&status("standby", Vec::new())).text;
        assert_eq!(empty, "mode: standby\nno lights reported");
    }

    #[test]
    fn doctor_fails_when_any_check_fails() {
        let check = |name: &str, ok| Check {
            name: name.into(),
            ok,
            detail: "found".into(),
        };
        let all_ok = response(&Response::Doctor {
            checks: vec![check("store", true)],
        });
        assert_eq!(
            all_ok.text,
            "ok    store              found\nall 1 checks passed"
        );
        assert!(!all_ok.failed);
        let bad = response(&Response::Doctor {
            checks: vec![check("store", true), check("lan-gateway", false)],
        });
        assert!(bad.failed);
        assert!(bad.text.contains("FAIL  lan-gateway"), "{}", bad.text);
        assert!(bad.text.ends_with("1 of 2 checks failed"));
    }

    #[test]
    fn errors_and_done() {
        let error = response(&Response::Error {
            message: "hall-light is offline".into(),
        });
        assert_eq!(error.text, "error: hall-light is offline");
        assert!(error.failed);
        assert_eq!(response(&Response::Done).text, "done");
    }

    #[test]
    fn durations_and_colours() {
        assert_eq!(seen(None), "never seen");
        assert_eq!(seen(Some(119)), "seen 119s ago");
        assert_eq!(seen(Some(300)), "seen 5m ago");
        assert_eq!(seen(Some(7200)), "seen 2h ago");
        assert_eq!(seen(Some(200_000)), "seen 2d ago");
        let red = Color::Hs {
            hue: Hue::new(0).unwrap(),
            saturation: Saturation::new(100).unwrap(),
        };
        let state = LightState {
            on: true,
            brightness: Brightness::new(5).unwrap(),
            color: red,
        };
        assert_eq!(super::state(&state), "on 5% hue 0 sat 100");
        assert_eq!(color(Color::White(Kelvin::new(6500).unwrap())), "6500K");
    }
}
