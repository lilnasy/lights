//! The configuration number (`c#`) and the Bonjour TXT record.
//!
//! `c#` tells controllers to refetch `/accessories`; it is bumped whenever
//! the accessory database hash changes and wraps 65535 → 1 (pyhap
//! `State.increment_config_version`). TXT keys and values follow pyhap's
//! `_get_advert_data`.

use lights_hap_pairing::Store;

use crate::Txt;

/// Largest `c#` HAP allows.
const MAX_CONFIG_NUMBER: u32 = 65_535;

/// The `c#` after `current`.
pub(crate) fn next_config_number(current: u32) -> u32 {
    if current >= MAX_CONFIG_NUMBER {
        1
    } else {
        current + 1
    }
}

/// Record `hash` as the database's; true when `store` changed and must be saved.
pub(crate) fn refresh(store: &mut Store, hash: &str) -> bool {
    if store.config_hash == hash && store.config_number != 0 {
        return false;
    }
    store.config_number = next_config_number(store.config_number);
    store.config_hash = hash.to_owned();
    true
}

/// Everything the TXT record says about the bridge.
#[derive(Debug)]
pub(crate) struct Advert<'a> {
    /// `c#`.
    pub config_number: u32,
    /// `id`: the device id.
    pub device_id: &'a str,
    /// `md`: the model name.
    pub model: &'a str,
    /// `ci`: the HomeKit category.
    pub category: u8,
    /// Whether any controller is paired (`sf`).
    pub paired: bool,
    /// `sh`: the setup hash.
    pub setup_hash: String,
}

impl<'a> Advert<'a> {
    /// The advert for `store`'s current state.
    pub(crate) fn of(store: &'a Store, model: &'a str, category: u8) -> Self {
        Self {
            config_number: store.config_number,
            device_id: &store.identity.device_id,
            model,
            category,
            paired: store.is_paired(),
            setup_hash: store.identity.setup_hash(),
        }
    }

    /// TXT pairs in pyhap's order.
    pub(crate) fn txt(&self) -> Txt {
        let status_flag = if self.paired { "0" } else { "1" };
        [
            ("c#", self.config_number.to_string()),
            ("ff", "0".to_owned()),
            ("id", self.device_id.to_owned()),
            ("md", self.model.to_owned()),
            ("pv", "1.1".to_owned()),
            ("s#", "1".to_owned()),
            ("sf", status_flag.to_owned()),
            ("ci", self.category.to_string()),
            ("sh", self.setup_hash.clone()),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lights_hap_pairing::{Identity, Pairing};

    /// A fictional bridge: device id, setup code and setup id are made up.
    const DEVICE_ID: &str = "0E:4A:21:9C:5D:77";

    fn store(config_number: u32, config_hash: &str) -> Store {
        Store {
            identity: Identity::from_seed(
                DEVICE_ID.into(),
                [7; 32],
                "111-22-333".into(),
                "ABCD".into(),
            ),
            pairings: Vec::new(),
            config_number,
            config_hash: config_hash.into(),
        }
    }

    #[test]
    fn config_number_wraps_like_pyhap() {
        assert_eq!(next_config_number(7), 8);
        assert_eq!(next_config_number(65_534), 65_535);
        assert_eq!(next_config_number(65_535), 1);
        assert_eq!(next_config_number(0), 1);
    }

    #[test]
    fn refresh_bumps_only_on_a_new_hash() {
        // An imported store: some c#, no hash of ours yet.
        let mut imported = store(7, "");
        assert!(refresh(&mut imported, "abc"));
        assert_eq!(
            (imported.config_number, imported.config_hash.as_str()),
            (8, "abc")
        );
        assert!(!refresh(&mut imported, "abc"));
        assert_eq!(imported.config_number, 8);
        assert!(refresh(&mut imported, "def"));
        assert_eq!(imported.config_number, 9);
        let mut invalid = store(0, "abc");
        assert!(refresh(&mut invalid, "abc"));
        assert_eq!(invalid.config_number, 1);
    }

    /// Keys and values as pyhap's `_get_advert_data` builds them. `sh` is
    /// base64(SHA-512("ABCD" ‖ device id)[..4]), computed independently with
    /// `printf %s ABCD0E:4A:21:9C:5D:77 | openssl dgst -sha512 -binary | head -c 4 | base64`.
    #[test]
    fn txt_follows_pyhap_advert_data() {
        let mut paired = store(7, "");
        paired.pairings.push(Pairing {
            id: "AAAAAAAA-1111-2222-3333-444444444444".into(),
            public_key: [1; 32],
            admin: true,
        });
        assert_eq!(
            Advert::of(&paired, "Example Bridge", 2).txt(),
            [
                ("c#", "7"),
                ("ff", "0"),
                ("id", DEVICE_ID),
                ("md", "Example Bridge"),
                ("pv", "1.1"),
                ("s#", "1"),
                ("sf", "0"),
                ("ci", "2"),
                ("sh", "SGng8g=="),
            ]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
        );
        let unpaired = Advert::of(&store(1, ""), "Example Bridge", 2).txt();
        assert!(unpaired.contains(&("sf".to_owned(), "1".to_owned())));
    }
}
