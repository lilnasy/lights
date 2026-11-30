//! tuya_local's config entries in Home Assistant's `core.config_entries`:
//! where the Tuya local keys come from, for the Tuya lights `home.json` names.

use lights_core::home::{Fixture, Hardware, Home};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::secrets::{LocalKey, Secrets};

#[derive(Deserialize)]
struct ConfigEntries {
    data: EntriesData,
}

#[derive(Deserialize)]
struct EntriesData {
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    domain: String,
    #[serde(default)]
    data: Map<String, Value>,
    #[serde(default)]
    options: Map<String, Value>,
}

impl Entry {
    /// tuya_local reads `{**data, **options}`: options win.
    fn setting(&self, key: &str) -> Option<&str> {
        self.options
            .get(key)
            .or_else(|| self.data.get(key))
            .and_then(Value::as_str)
    }
}

/// The local key of every Tuya light in `home`, from tuya_local's entries.
pub fn tuya_secrets(entries: &str, home: &Home) -> Result<Secrets, String> {
    // Position only: serde messages can quote the offending value.
    let entries: ConfigEntries = serde_json::from_str(entries).map_err(|e| {
        format!(
            "config entries are malformed (line {} column {})",
            e.line(),
            e.column()
        )
    })?;
    let mut secrets = Secrets::default();
    for (light, device_id) in tuya_lights(home) {
        let key = local_key(&entries.data.entries, light, device_id)?;
        secrets.set_tuya_key(device_id, key);
    }
    Ok(secrets)
}

fn tuya_lights(home: &Home) -> impl Iterator<Item = (&Fixture, &str)> {
    home.lights()
        .iter()
        .filter_map(|light| match light.hardware() {
            Hardware::Tuya { device_id, .. } => Some((light, device_id.as_str())),
            Hardware::Wiz { .. } => None,
        })
}

fn local_key(entries: &[Entry], light: &Fixture, device_id: &str) -> Result<LocalKey, String> {
    let entry = entries
        .iter()
        .find(|entry| entry.domain == "tuya_local" && entry.setting("device_id") == Some(device_id))
        .ok_or_else(|| format!("no tuya_local entry for {} ({device_id})", light.id()))?;
    entry
        .setting("local_key")
        .and_then(LocalKey::parse)
        .ok_or_else(|| format!("tuya_local local_key for {device_id} is not 16 ASCII characters"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::example::{self, TUYA_DEVICE};
    use serde_json::json;

    const FAKE_TUYA_KEY: &str = "0123456789abcdef";

    fn entries(data: Value, options: Value) -> String {
        json!({"version": 1, "minor_version": 5, "key": "core.config_entries", "data": {
            "entries": [
                {"domain": "homekit", "data": {"name": "Example Bridge"}, "options": {}},
                {"domain": "tuya_local", "data": data, "options": options},
            ]
        }})
        .to_string()
    }

    #[test]
    fn reads_the_tuya_key_with_options_winning() {
        let home = example::home();
        let plain = entries(
            json!({"device_id": TUYA_DEVICE, "local_key": FAKE_TUYA_KEY}),
            json!({}),
        );
        let secrets = tuya_secrets(&plain, &home).unwrap();
        assert_eq!(
            secrets.tuya_key(TUYA_DEVICE).map(LocalKey::bytes),
            Some(*b"0123456789abcdef")
        );
        let overridden = entries(
            json!({"device_id": TUYA_DEVICE, "local_key": "short"}),
            json!({"local_key": "fedcba9876543210"}),
        );
        let secrets = tuya_secrets(&overridden, &home).unwrap();
        assert_eq!(
            secrets.tuya_key(TUYA_DEVICE).map(LocalKey::bytes),
            Some(*b"fedcba9876543210")
        );
    }

    #[test]
    fn tuya_errors_never_echo_the_key() {
        let home = example::home();
        let bad = entries(
            json!({"device_id": TUYA_DEVICE, "local_key": "secret-ish"}),
            json!({}),
        );
        let error = tuya_secrets(&bad, &home).unwrap_err();
        assert!(!error.contains("secret-ish"), "{error}");
        let missing = entries(json!({"device_id": "other"}), json!({}));
        assert_eq!(
            tuya_secrets(&missing, &home).unwrap_err(),
            format!("no tuya_local entry for hall-light ({TUYA_DEVICE})")
        );
    }
}
