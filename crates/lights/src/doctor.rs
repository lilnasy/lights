//! `lights doctor`: every health check, passing or not.
//!
//! The checks are pure functions of what the daemon knows ([`Health`],
//! the HAP server's [`Stats`] and TXT record, the hub's reports, the mode,
//! the home) plus two [`network`] probes for the Mac's place on the home LAN. A check that
//! does not apply to the daemon's mode passes as skipped.

mod network;

use std::time::SystemTime;

use lights_core::control::{Check, LightReport};
use lights_core::home::{Home, Lan};
use lights_hap_server::{Stats, Txt};

use crate::mode::{Chosen, Mode};
use crate::render;

/// The state of one subsystem, as the daemon last saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    /// Working.
    pub ok: bool,
    /// What was found, or why it is not working.
    pub detail: String,
}

impl Probe {
    /// Working, with what was found.
    pub fn up(detail: impl Into<String>) -> Self {
        Self {
            ok: true,
            detail: detail.into(),
        }
    }

    /// Not working, and why.
    pub fn down(detail: impl Into<String>) -> Self {
        Self {
            ok: false,
            detail: detail.into(),
        }
    }
}

impl Default for Probe {
    fn default() -> Self {
        Self::down("not started yet")
    }
}

/// What the daemon's subsystems report about themselves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Health {
    /// `home.json` loaded (with its light count) or the exact error.
    pub home: Probe,
    /// `hap.json` loaded (with its pairing count) or why not.
    pub store: Probe,
    /// The HomeKit TCP listener.
    pub listener: Probe,
    /// The Bonjour advertisement.
    pub bonjour: Probe,
}

/// Everything the pure checks look at.
pub struct Inputs<'a> {
    /// The daemon's mode, and why, if it is not the file's.
    pub mode: &'a Chosen,
    /// The daemon runs as root.
    pub root: bool,
    /// Subsystem states.
    pub health: &'a Health,
    /// HAP server counters.
    pub stats: &'a Stats,
    /// The TXT record the server wants published.
    pub txt: &'a Txt,
    /// The home, if `home.json` loaded.
    pub home: Option<&'a Home>,
    /// Every light.
    pub lights: &'a [LightReport],
    /// Now, for "last request N s ago".
    pub now: SystemTime,
}

/// The HomeKit checks, by name, in order. Agents read these names from
/// `lights doctor --json` (e.g. waiting on `homekit-listener`): keep them.
const HOMEKIT_CHECKS: [&str; 4] = ["store", "homekit-listener", "homekit-txt", "bonjour"];

/// Every check: the mode, privileges, the home, HomeKit, each light, then
/// the network.
pub fn checks(inputs: &Inputs<'_>) -> Vec<Check> {
    let mode = inputs.mode.mode;
    let mut checks = vec![
        mode_check(inputs.mode),
        privileges(inputs.root),
        check("home", &inputs.health.home),
    ];
    checks.extend(homekit(inputs));
    let lights = inputs.lights.iter();
    checks.extend(lights.map(|report| light(mode, inputs.home, report)));
    checks.extend(lan(mode, inputs.home));
    checks
}

/// The Mac's place on the home LAN. Without a home there is no LAN to
/// check, and the daemon is in standby anyway.
fn lan(mode: Mode, home: Option<&Home>) -> [Check; 2] {
    let Some(bridge) = home.map(Home::bridge) else {
        return [skipped("lan-address", mode), skipped("lan-route", mode)];
    };
    [
        when(mode.serves_homekit(), "lan-address", mode, || {
            network::lan_address(bridge)
        }),
        when(mode.drives_wiz(), "lan-route", mode, || {
            network::lan_route(bridge.lan())
        }),
    ]
}

/// Fails when the mode file was unusable and the daemon fell back to standby.
fn mode_check(chosen: &Chosen) -> Check {
    let (ok, detail) = match &chosen.problem {
        None => (true, chosen.mode.name().to_owned()),
        Some(problem) => (false, format!("{} ({problem})", chosen.mode)),
    };
    Check {
        name: "mode".into(),
        ok,
        detail,
    }
}

/// macOS Local Network privacy silently drops LAN traffic from a
/// LaunchDaemon unless it runs as root (Apple TN3179). Not mode-dependent:
/// it is how the daemon was installed.
fn privileges(root: bool) -> Check {
    let detail = if root {
        "root (needed for Local Network access)"
    } else {
        "not root: macOS Local Network privacy will drop LAN traffic"
    };
    Check {
        name: "privileges".into(),
        ok: root,
        detail: detail.into(),
    }
}

fn homekit(inputs: &Inputs<'_>) -> Vec<Check> {
    let mode = inputs.mode.mode;
    if !mode.serves_homekit() {
        return HOMEKIT_CHECKS.map(|name| skipped(name, mode)).to_vec();
    }
    let [store_name, listener_name, txt_name, bonjour_name] = HOMEKIT_CHECKS;
    vec![
        store(store_name, &inputs.health.store, inputs.stats),
        listener(
            listener_name,
            &inputs.health.listener,
            inputs.stats,
            inputs.now,
            inputs.home.map(|home| home.bridge().lan()),
        ),
        txt(txt_name, inputs.txt),
        check(bonjour_name, &inputs.health.bonjour),
    ]
}

/// `probe()` if it applies to `mode`, else a pass that says it was skipped.
fn when(applies: bool, name: &str, mode: Mode, probe: impl FnOnce() -> Check) -> Check {
    if applies {
        probe()
    } else {
        skipped(name, mode)
    }
}

fn skipped(name: &str, mode: Mode) -> Check {
    Check {
        name: name.into(),
        ok: true,
        detail: format!("skipped in {mode} mode"),
    }
}

fn check(name: &str, probe: &Probe) -> Check {
    Check {
        name: name.into(),
        ok: probe.ok,
        detail: probe.detail.clone(),
    }
}

/// A failed save leaves pairing changes only in memory: fail loudly.
fn store(name: &str, probe: &Probe, stats: &Stats) -> Check {
    let mut result = check(name, probe);
    if let Some(error) = &stats.store_error {
        result.ok = false;
        result.detail = format!(
            "{}; saving failed: {error} (pairing changes would be lost on restart)",
            probe.detail
        );
    }
    result
}

/// The listener, the network it serves, and its counters.
fn listener(name: &str, probe: &Probe, stats: &Stats, now: SystemTime, lan: Option<Lan>) -> Check {
    let mut result = check(name, probe);
    if probe.ok {
        let accepting = lan
            .map(|lan| format!("accepting only {}; ", network::describe(lan)))
            .unwrap_or_default();
        let last = stats
            .last_request
            .and_then(|at| now.duration_since(at).ok())
            .map_or_else(
                || "no requests yet".into(),
                |ago| format!("last request {}s ago", ago.as_secs()),
            );
        result.detail = format!(
            "{}; {accepting}{} refused; {} connection(s), {} verified, {} pairing(s), {last}",
            probe.detail, stats.rejected_peers, stats.connections, stats.verified, stats.pairings
        );
    }
    result
}

/// TXT `c#` and `sf`: `sf=1` means unpaired, so Home would not recognise it.
fn txt(name: &str, txt: &Txt) -> Check {
    let value = |key: &str| {
        txt.iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value.as_str())
    };
    let (ok, detail) = match (value("c#"), value("sf")) {
        (Some(config), Some("0")) => (true, format!("c#={config} sf=0 (paired)")),
        (Some(config), Some(flag)) => (false, format!("c#={config} sf={flag} (not paired)")),
        _ => (
            false,
            "not published yet (the HomeKit server sets it)".into(),
        ),
    };
    Check {
        name: name.into(),
        ok,
        detail,
    }
}

/// Whether a light answers, where and when it was last heard, and why not.
fn light(mode: Mode, home: Option<&Home>, report: &LightReport) -> Check {
    let fixture = home.and_then(|home| home.light(&report.light));
    if fixture.is_some_and(|fixture| !mode.drives(fixture.hardware())) {
        return skipped(&report.light, mode);
    }
    let address = report.address.as_deref().unwrap_or("unknown address");
    let seen = render::seen(report.seen_seconds_ago);
    let state = if report.online { "online" } else { "offline" };
    let note = report
        .note
        .as_ref()
        .map(|note| format!(": {note}"))
        .unwrap_or_default();
    Check {
        name: report.light.clone(),
        ok: report.online,
        detail: format!("{state} at {address}, {seen}{note}"),
    }
}

#[cfg(test)]
mod tests;
