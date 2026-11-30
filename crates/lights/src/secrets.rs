//! `secrets.json`: driver secrets that must never reach logs, git or tests.
//!
//! Wire format: `{"tuya":{"<device id>":"<16-character local key>"}}`,
//! written atomically with mode 0600.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::files;

/// A Tuya local key: 16 ASCII characters, used as the raw AES-128 key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LocalKey([u8; 16]);

impl LocalKey {
    /// `None` unless `text` is exactly 16 ASCII characters.
    pub fn parse(text: &str) -> Option<Self> {
        if !text.is_ascii() {
            return None;
        }
        text.as_bytes().try_into().ok().map(Self)
    }

    /// The key bytes, for the driver.
    pub fn bytes(self) -> [u8; 16] {
        self.0
    }
}

/// Redacted: the key never appears in debug output.
impl fmt::Debug for LocalKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalKey(..)")
    }
}

/// Every secret the daemon needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Secrets {
    tuya: BTreeMap<String, LocalKey>,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    tuya: BTreeMap<String, String>,
}

impl Secrets {
    /// Read `secrets.json`.
    pub fn load(path: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(path)?;
        Self::from_json(&text).map_err(io::Error::other)
    }

    /// Parse the wire format. Errors name the device, never the key.
    pub fn from_json(text: &str) -> Result<Self, String> {
        // Position only: serde messages can quote the offending value.
        let file: File = serde_json::from_str(text).map_err(|e| {
            format!(
                "secrets.json is malformed at line {} column {}",
                e.line(),
                e.column()
            )
        })?;
        let mut secrets = Self::default();
        for (device_id, key) in file.tuya {
            let key = LocalKey::parse(&key)
                .ok_or_else(|| format!("tuya key for {device_id} is not 16 ASCII characters"))?;
            secrets.tuya.insert(device_id, key);
        }
        Ok(secrets)
    }

    /// The wire format.
    pub fn to_json(&self) -> io::Result<String> {
        let tuya = self
            .tuya
            .iter()
            .map(|(id, key)| (id.clone(), String::from_utf8_lossy(&key.0).into_owned()))
            .collect();
        serde_json::to_string_pretty(&File { tuya }).map_err(io::Error::other)
    }

    /// Write atomically (temp file + rename), mode 0600.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut json = self.to_json()?;
        json.push('\n');
        files::write_private(path, json.as_bytes())
    }

    /// The local key for a Tuya device.
    pub fn tuya_key(&self, device_id: &str) -> Option<LocalKey> {
        self.tuya.get(device_id).copied()
    }

    /// Record the local key for a Tuya device.
    pub fn set_tuya_key(&mut self, device_id: &str, key: LocalKey) {
        self.tuya.insert(device_id.to_owned(), key);
    }

    /// Devices with a stored Tuya key.
    pub fn tuya_devices(&self) -> impl Iterator<Item = &str> {
        self.tuya.keys().map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE_KEY: &str = "0123456789abcdef";

    #[test]
    fn round_trips_the_wire_format() {
        let secrets =
            Secrets::from_json(&format!(r#"{{"tuya":{{"dev1":"{FAKE_KEY}"}}}}"#)).unwrap();
        assert_eq!(
            secrets.tuya_key("dev1").map(LocalKey::bytes),
            Some(*b"0123456789abcdef")
        );
        assert_eq!(
            Secrets::from_json(&secrets.to_json().unwrap()).unwrap(),
            secrets
        );
        assert_eq!(Secrets::from_json("{}").unwrap(), Secrets::default());
    }

    #[test]
    fn bad_keys_are_named_by_device_not_value() {
        let error = Secrets::from_json(r#"{"tuya":{"dev1":"tooshort"}}"#).unwrap_err();
        assert!(error.contains("dev1"), "{error}");
        assert!(!error.contains("tooshort"), "{error}");
        assert_eq!(LocalKey::parse("0123456789abcdeé"), None);
    }

    #[test]
    fn debug_output_hides_keys() {
        let mut secrets = Secrets::default();
        secrets.set_tuya_key("dev1", LocalKey::parse(FAKE_KEY).unwrap());
        assert!(!format!("{secrets:?}").contains(FAKE_KEY));
    }
}
