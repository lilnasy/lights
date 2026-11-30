//! Loading and validating `home.json`, against the fictional example home
//! shipped in `deploy/home.example.json`.

use std::net::{IpAddr, Ipv4Addr};

use serde_json::{Value, json};

use super::*;

pub(crate) const EXAMPLE: &str = include_str!("../../../../deploy/home.example.json");

/// The fictional example home every core test runs against.
pub(crate) fn example() -> Home {
    Home::from_json(EXAMPLE).unwrap()
}

/// The example light with this slug.
pub(crate) fn light(slug: &str) -> Fixture {
    example().light(slug).unwrap().clone()
}

#[test]
fn the_example_home_loads() {
    let home = example();
    let bridge = home.bridge();
    assert_eq!(bridge.name(), "Example Bridge");
    assert_eq!(bridge.info().name(), bridge.name());
    assert_eq!(bridge.info().hardware(), None);
    assert_eq!(bridge.hostname(), "example-bridge.local.");
    assert_eq!(bridge.port(), 51826);
    let lan = bridge.lan();
    assert_eq!(
        (lan.network(), lan.prefix()),
        (Ipv4Addr::new(192, 0, 2, 0), 24)
    );
    assert_eq!(lan.broadcast(), Ipv4Addr::new(192, 0, 2, 255));
    assert!(lan.contains(IpAddr::from([192, 0, 2, 7])));
    assert!(!lan.contains(IpAddr::from([192, 0, 3, 7])));
}

#[test]
fn the_example_lights_load() {
    let home = example();
    let slugs: Vec<&str> = home.lights().iter().map(|l| l.id().as_str()).collect();
    assert_eq!(slugs, ["reading-lamp", "desk-lamp", "hall-light"]);
    let hall = home.light("hall-light").unwrap();
    assert_eq!(hall.name(), "Hall Light");
    assert!(
        matches!(hall.hardware(), Hardware::Tuya { device_id, .. } if device_id == "example0tuya0device01")
    );
    assert_eq!(hall.kelvin().warmest.get(), 2700);
    assert_eq!(hall.accessory().aid(), 4);
    assert_eq!(hall.accessory().lightbulb().service(), 8);
    assert_eq!(hall.accessory().lightbulb().color_temperature(), 13);
    assert_eq!(home.by_aid(4), Some(hall));
    assert_eq!(home.fixture(hall.id()), Some(hall));
}

#[test]
fn wiz_lights_have_a_hardware_revision() {
    let home = example();
    let reading = home.light("reading-lamp").unwrap();
    let mac: Mac = "02:00:00:00:00:01".parse().unwrap();
    assert_eq!(reading.hardware(), &Hardware::Wiz { mac });
    assert_eq!(reading.accessory().info().hardware(), Some("1.0"));
    assert_eq!(reading.accessory().lightbulb().on(), 10);
    assert_eq!(home.light("nope"), None);
}

#[test]
fn slugs_are_validated() {
    assert!(LightId::new("desk-lamp-2").is_some());
    for bad in ["", "Desk", "desk lamp", "desk_lamp", "lâmp"] {
        assert_eq!(LightId::new(bad), None, "{bad:?}");
    }
}

/// The example with one edit applied, as the error it gives.
fn refused(edit: impl FnOnce(&mut Value)) -> String {
    let mut home: Value = serde_json::from_str(EXAMPLE).unwrap();
    edit(&mut home);
    Home::from_json(&home.to_string()).unwrap_err().to_string()
}

/// The example with the value at JSON `pointer` replaced, as the error it gives.
fn refused_at(pointer: &str, value: Value) -> String {
    refused(|home| *home.pointer_mut(pointer).unwrap() = value)
}

#[test]
fn bad_light_identities_are_refused_by_name() {
    let cases = [
        (
            "/lights/1/slug",
            json!("reading-lamp"),
            "light reading-lamp: slug used twice",
        ),
        (
            "/lights/1/homekit/aid",
            json!(2),
            "light desk-lamp: aid 2 used twice",
        ),
        (
            "/lights/1/homekit/aid",
            json!(1),
            "light desk-lamp: aid 1 is reserved",
        ),
        (
            "/lights/1/device/mac",
            json!("02:00"),
            "light desk-lamp: mac \"02:00\" is not",
        ),
    ];
    for (pointer, value, problem) in cases {
        let error = refused_at(pointer, value);
        assert!(error.contains(problem), "{error}");
    }
}

#[test]
fn bad_light_values_are_refused_by_name() {
    let long = "x".repeat(65);
    let cases = [
        (
            "/lights/1/kelvin/warmest",
            json!(7000),
            "light desk-lamp: warmest 7000 K is above",
        ),
        (
            "/lights/1/kelvin/coolest",
            json!(12000),
            "light desk-lamp: 12000 K is outside",
        ),
        (
            "/lights/1/homekit/lightbulb/on",
            json!(15),
            "light desk-lamp: lightbulb iids",
        ),
        (
            "/lights/1/name",
            json!(""),
            "light desk-lamp: name must be 1–64",
        ),
        (
            "/lights/1/homekit/info/name",
            json!(long),
            "light desk-lamp: homekit name must",
        ),
        (
            "/lights/2/device/device_id",
            json!("a b"),
            "light hall-light: device_id",
        ),
        (
            "/lights/0/slug",
            json!("Reading"),
            "light \"Reading\": slug must be",
        ),
    ];
    for (pointer, value, problem) in cases {
        let error = refused_at(pointer, value);
        assert!(error.contains(problem), "{error}");
    }
}

#[test]
fn iids_must_follow_the_information_service() {
    // Without a hardware revision the Lightbulb service must move down to 8.
    let error = refused(|home| {
        let info = home.pointer_mut("/lights/0/homekit/info").unwrap();
        info.as_object_mut().unwrap().remove("hardware");
    });
    assert!(
        error.contains("light reading-lamp: lightbulb iids must be service 8"),
        "{error}"
    );
}

/// Both names are published as DNS labels, so 63 bytes is the limit even
/// where HomeKit would take 64 characters.
#[test]
fn bridge_names_must_fit_a_dns_label() {
    let name = refused_at("/bridge/name", json!("é".repeat(32)));
    assert!(
        name.contains("bridge: name must be at most 63 bytes"),
        "{name}"
    );
    let host = refused_at(
        "/bridge/hostname",
        json!(format!("{}.local.", "h".repeat(64))),
    );
    assert!(host.contains("at most 63 bytes"), "{host}");
}

#[test]
fn bad_bridges_and_shapes_are_refused() {
    let cases = [
        ("/bridge/hostname", json!("bridge.lan"), "bridge: hostname"),
        ("/bridge/port", json!(0), "bridge: port must not be 0"),
        (
            "/bridge/lan/prefix",
            json!(7),
            "bridge: lan 192.0.2.0/7 must have a prefix of 8–30",
        ),
        (
            "/bridge/lan/network",
            json!("192.0.2.1"),
            "bridge: lan 192.0.2.1/24 must have a prefix of 8–30, no host bits set",
        ),
        (
            "/bridge/lan/network",
            json!("127.0.0.0"),
            "bridge: lan 127.0.0.0/24 must",
        ),
        ("/bridge/name", json!(""), "bridge: name must be"),
        (
            "/bridge/lan/prefix",
            json!(31),
            "bridge: lan 192.0.2.0/31 must",
        ),
        ("/lights", json!([]), "no lights"),
        (
            "/lights/0/device",
            json!({"kind": "hue", "mac": "02:00:00:00:00:01"}),
            "unknown variant",
        ),
    ];
    for (pointer, value, problem) in cases {
        let error = refused_at(pointer, value);
        assert!(error.contains(problem), "{error}");
    }
    let typo = refused(|home| home["lights"][0]["colour"] = json!(1));
    assert!(typo.contains("unknown field `colour`"), "{typo}");
    let missing = Home::load(Path::new("/nonexistent/home.json")).unwrap_err();
    assert!(
        missing.to_string().contains("/nonexistent/home.json"),
        "{missing}"
    );
}
