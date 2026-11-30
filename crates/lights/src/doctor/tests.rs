//! Doctor checks over the fictional example home (`reading-lamp` and
//! `desk-lamp` are WiZ, `hall-light` is Tuya).

use super::*;
use crate::example;
use lights_core::control::Response;
use std::time::Duration;

fn pair(key: &str, value: &str) -> (String, String) {
    (key.into(), value.into())
}

fn chosen(mode: Mode) -> Chosen {
    Chosen {
        mode,
        problem: None,
    }
}

fn report(light: &str, online: bool) -> LightReport {
    LightReport {
        light: light.into(),
        name: "Some Light".into(),
        online,
        on: false,
        brightness: 1,
        color: "2700K".into(),
        address: None,
        seen_seconds_ago: None,
        note: (!online).then(|| "no local key".into()),
    }
}

/// Every check for `mode` in the example home, with the listener up and
/// nothing else known.
fn all_checks(mode: Mode, stats: &Stats) -> Vec<Check> {
    let chosen = chosen(mode);
    let health = Health {
        home: Probe::up("3 lights from /state/home.json"),
        listener: Probe::up("listening on 0.0.0.0:51826"),
        ..Health::default()
    };
    let home = example::home();
    let lights = [report("desk-lamp", true), report("hall-light", false)];
    checks(&Inputs {
        mode: &chosen,
        root: true,
        health: &health,
        stats,
        txt: &Txt::new(),
        home: Some(&home),
        lights: &lights,
        now: SystemTime::UNIX_EPOCH,
    })
}

fn named<'a>(checks: &'a [Check], name: &str) -> &'a Check {
    checks.iter().find(|check| check.name == name).unwrap()
}

#[test]
fn txt_needs_config_number_and_paired_flag() {
    let paired = txt("homekit-txt", &vec![pair("c#", "8"), pair("sf", "0")]);
    assert!(paired.ok);
    assert_eq!(paired.detail, "c#=8 sf=0 (paired)");
    let unpaired = txt("homekit-txt", &vec![pair("c#", "8"), pair("sf", "1")]);
    assert!(!unpaired.ok);
    assert!(!txt("homekit-txt", &Txt::new()).ok);
}

#[test]
fn listener_detail_includes_stats() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
    let stats = Stats {
        connections: 3,
        verified: 2,
        pairings: 1,
        last_request: Some(now - Duration::from_secs(4)),
        store_error: None,
        rejected_peers: 2,
    };
    let lan = Some(example::home().bridge().lan());
    let up = listener(
        "homekit-listener",
        &Probe::up("listening on 0.0.0.0:51826"),
        &stats,
        now,
        lan,
    );
    assert!(up.ok);
    assert_eq!(
        up.detail,
        "listening on 0.0.0.0:51826; accepting only 192.0.2.0/24; 2 refused; \
         3 connection(s), 2 verified, 1 pairing(s), last request 4s ago"
    );
    let down = listener(
        "homekit-listener",
        &Probe::down("address in use"),
        &stats,
        now,
        lan,
    );
    assert_eq!((down.ok, down.detail.as_str()), (false, "address in use"));
}

/// Agents wait on exactly this JSON (e.g. with jq): keep its shape.
#[test]
fn homekit_listener_json_shape() {
    let checks = all_checks(Mode::Bridge, &Stats::default());
    let json = serde_json::to_string(&Response::Doctor { checks }).unwrap();
    assert!(
        json.contains(r#"{"name":"homekit-listener","ok":true,"detail":"#),
        "{json}"
    );
}

#[test]
fn store_error_fails_the_store_check() {
    let stats = Stats {
        store_error: Some("disk full".into()),
        ..Stats::default()
    };
    let checks = all_checks(Mode::Bridge, &stats);
    let store = named(&checks, "store");
    assert!(!store.ok);
    assert!(
        store.detail.contains("saving failed: disk full"),
        "{}",
        store.detail
    );
}

#[test]
fn drivers_mode_skips_homekit_and_tuya() {
    let checks = all_checks(Mode::Drivers, &Stats::default());
    for name in [
        "store",
        "homekit-listener",
        "homekit-txt",
        "bonjour",
        "hall-light",
        "lan-address",
    ] {
        let check = named(&checks, name);
        assert!(check.ok, "{name}");
        assert_eq!(check.detail, "skipped in drivers mode");
    }
    assert_eq!(named(&checks, "mode").detail, "drivers");
    assert_eq!(
        named(&checks, "home").detail,
        "3 lights from /state/home.json"
    );
    assert_eq!(
        named(&checks, "desk-lamp").detail,
        "online at unknown address, never seen"
    );
    assert!(named(&checks, "lan-route").detail != "skipped in drivers mode");
}

#[test]
fn standby_skips_every_light_and_the_network() {
    let checks = all_checks(Mode::Standby, &Stats::default());
    for name in ["desk-lamp", "hall-light", "lan-route", "homekit-listener"] {
        assert_eq!(
            named(&checks, name).detail,
            "skipped in standby mode",
            "{name}"
        );
    }
}

#[test]
fn privileges_need_root() {
    let root = privileges(true);
    assert_eq!(root.name, "privileges");
    assert!(root.ok);
    assert_eq!(root.detail, "root (needed for Local Network access)");
    let user = privileges(false);
    assert!(!user.ok);
    assert_eq!(
        user.detail,
        "not root: macOS Local Network privacy will drop LAN traffic"
    );
    assert!(named(&all_checks(Mode::Standby, &Stats::default()), "privileges").ok);
}

#[test]
fn a_bad_mode_file_fails_the_mode_check() {
    let fallback = Chosen {
        mode: Mode::Standby,
        problem: Some("mode names no mode".into()),
    };
    let check = mode_check(&fallback);
    assert!(!check.ok);
    assert_eq!(check.detail, "standby (mode names no mode)");
}

#[test]
fn light_check_follows_online() {
    let home = example::home();
    let check = light(Mode::Bridge, Some(&home), &report("hall-light", false));
    assert!(!check.ok);
    assert_eq!(check.name, "hall-light");
    assert_eq!(
        check.detail,
        "offline at unknown address, never seen: no local key"
    );
}

#[test]
fn without_a_home_the_home_check_fails_and_the_lan_is_skipped() {
    let chosen = chosen(Mode::Standby);
    let health = Health {
        home: Probe::down("cannot read /state/home.json: not found"),
        ..Health::default()
    };
    let checks = checks(&Inputs {
        mode: &chosen,
        root: true,
        health: &health,
        stats: &Stats::default(),
        txt: &Txt::new(),
        home: None,
        lights: &[],
        now: SystemTime::UNIX_EPOCH,
    });
    let home = named(&checks, "home");
    assert!(!home.ok);
    assert_eq!(home.detail, "cannot read /state/home.json: not found");
    assert_eq!(
        named(&checks, "lan-address").detail,
        "skipped in standby mode"
    );
}

#[test]
fn health_starts_down() {
    let health = Health::default();
    assert!(!health.store.ok && !health.listener.ok && !health.bonjour.ok);
}
