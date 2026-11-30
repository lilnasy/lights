//! `lights import-ha`: carry a HomeKit bridge's identity, its pairings and
//! Tuya local keys over from Home Assistant, so Apple Home needs no
//! re-pairing.
//!
//! It reads copies of two Home Assistant files, named on the command line:
//! the HomeKit integration's state file (pyhap's `AccessoryEncoder` JSON)
//! and `.storage/core.config_entries` (for tuya_local's keys). Which Tuya
//! keys to take comes from `home.json`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use lights_core::home::Home;
use lights_hap_pairing::{Identity, Pairing, Store};
use serde::Deserialize;

mod entries;

use crate::hex;
use crate::paths::Paths;
use crate::secrets::Secrets;
use entries::tuya_secrets;

/// The Home Assistant files to import from.
#[derive(Clone, Copy, Debug)]
pub struct Sources<'a> {
    /// The HomeKit integration's state file (pyhap JSON).
    pub homekit_state: &'a Path,
    /// `.storage/core.config_entries`.
    pub config_entries: &'a Path,
}

/// pyhap's persisted state. Holds the private key: never `Debug`.
#[derive(Deserialize)]
pub struct HaState {
    mac: String,
    config_version: u32,
    paired_clients: BTreeMap<String, String>,
    /// Absent in files older than pyhap's permissions support: all admins then.
    client_properties: Option<BTreeMap<String, ClientProperties>>,
    #[serde(default)]
    client_uuid_to_bytes: BTreeMap<String, String>,
    private_key: String,
    public_key: String,
}

#[derive(Deserialize)]
struct ClientProperties {
    permissions: u8,
}

/// Parse the state file. Errors carry no key material.
pub fn parse_state(text: &str) -> Result<HaState, String> {
    // Position only: serde messages can quote the offending value.
    serde_json::from_str(text).map_err(|e| {
        format!(
            "not pyhap HomeKit state (line {} column {}: {:?})",
            e.line(),
            e.column(),
            e.classify()
        )
    })
}

/// The store for `state`, with `fresh`'s setup code and setup id (Home
/// Assistant regenerates those on every start, so there is nothing to keep).
/// Fails unless the private key derives the recorded public key.
pub fn build_store(state: &HaState, fresh: &Identity) -> Result<Store, String> {
    let seed = hex::decode32(&state.private_key).ok_or("private_key is not 32 bytes of hex")?;
    let identity = Identity::from_seed(
        state.mac.clone(),
        seed,
        fresh.setup_code.clone(),
        fresh.setup_id.clone(),
    );
    if hex::decode32(&state.public_key) != Some(identity.public_key()) {
        return Err("private_key does not derive public_key; refusing to import".into());
    }
    let pairings = state
        .paired_clients
        .iter()
        .map(|(uuid, ltpk)| pairing(state, uuid, ltpk))
        .collect::<Result<_, _>>()?;
    Ok(Store {
        identity,
        pairings,
        config_number: state.config_version,
        config_hash: String::new(),
    })
}

fn pairing(state: &HaState, uuid: &str, ltpk: &str) -> Result<Pairing, String> {
    let public_key = hex::decode32(ltpk)
        .ok_or_else(|| format!("paired client {uuid}: key is not 32 bytes of hex"))?;
    Ok(Pairing {
        id: identifier(uuid, state.client_uuid_to_bytes.get(uuid))?,
        public_key,
        admin: is_admin(state, uuid),
    })
}

/// The identifier exactly as the controller sent it; pyhap falls back to the
/// uppercase UUID, which is what iOS sends (and requires back).
fn identifier(uuid: &str, bytes: Option<&String>) -> Result<String, String> {
    let Some(bytes) = bytes else {
        return Ok(uuid.to_uppercase());
    };
    hex::decode(bytes)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| format!("paired client {uuid}: identifier bytes are not UTF-8 hex"))
}

/// pyhap's `State.is_admin`: the admin bit of `permissions`.
fn is_admin(state: &HaState, uuid: &str) -> bool {
    match &state.client_properties {
        None => true,
        Some(properties) => properties
            .get(uuid)
            .is_some_and(|client| client.permissions & 1 == 1),
    }
}

/// Read Home Assistant's files, write `hap.json` and `secrets.json`, and
/// describe what was imported (no secrets). `home.json` must exist first:
/// it names the Tuya devices whose keys to take.
pub fn run(sources: Sources<'_>, paths: &Paths, force: bool) -> Result<String, String> {
    refuse_overwrite(paths, force)?;
    let home = Home::load(&paths.home())
        .map_err(|e| format!("{e} (import-ha takes the Tuya device ids from it)"))?;
    let (store, secrets) = prepare(sources, &home)?;
    write(paths, &store, &secrets)?;
    Ok(summary(&store, &secrets, paths))
}

/// Everything to write, fully validated before anything is written.
fn prepare(sources: Sources<'_>, home: &Home) -> Result<(Store, Secrets), String> {
    let state_path = sources.homekit_state;
    let state =
        parse_state(&read(state_path)?).map_err(|e| format!("{}: {e}", state_path.display()))?;
    let secrets = tuya_secrets(&read(sources.config_entries)?, home)?;
    let fresh = Identity::generate().map_err(|e| format!("cannot generate a setup code: {e}"))?;
    Ok((build_store(&state, &fresh)?, secrets))
}

fn refuse_overwrite(paths: &Paths, force: bool) -> Result<(), String> {
    let existing: Vec<String> = [paths.hap(), paths.secrets()]
        .iter()
        .filter(|path| path.exists())
        .map(|path| path.display().to_string())
        .collect();
    if force || existing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} already exist(s); pass --force to overwrite (this replaces the bridge identity)",
        existing.join(" and ")
    ))
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

fn write(paths: &Paths, store: &Store, secrets: &Secrets) -> Result<(), String> {
    let dir = paths.dir().display();
    paths
        .ensure_dir()
        .map_err(|e| format!("cannot create {dir}: {e}"))?;
    store
        .save(&paths.hap())
        .map_err(|e| format!("cannot write hap.json in {dir}: {e}"))?;
    secrets
        .save(&paths.secrets())
        .map_err(|e| format!("cannot write secrets.json in {dir}: {e}"))
}

/// What was imported, without any secret.
pub fn summary(store: &Store, secrets: &Secrets, paths: &Paths) -> String {
    let mut lines = vec![
        format!("imported into {}", paths.dir().display()),
        format!("  bridge id     {}", store.identity.device_id),
        format!(
            "  c#            {} (bumped once on first serve)",
            store.config_number
        ),
        format!("  pairings      {}", store.pairings.len()),
    ];
    lines.extend(store.pairings.iter().map(|pairing| {
        let role = if pairing.admin { "admin" } else { "user" };
        format!("    {} ({role})", pairing.id)
    }));
    lines.extend(
        secrets
            .tuya_devices()
            .map(|device| format!("  tuya key      {device} (stored in secrets.json)")),
    );
    lines.push("  setup code    new (see `lights pairing-code`)".into());
    lines.push("next: stop Home Assistant's HomeKit bridge, then `lights mode bridge`".into());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::LocalKey;
    use serde_json::{Value, json};

    const SEED: [u8; 32] = [7; 32];
    const ADMIN_UUID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
    const USER_UUID: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    const FAKE_TUYA_KEY: &str = "0123456789abcdef";

    fn identity(seed: [u8; 32], code: &str, id: &str) -> Identity {
        Identity::from_seed("AA:BB:CC:DD:EE:FF".into(), seed, code.into(), id.into())
    }

    /// A fake pyhap state file in `AccessoryEncoder.persist`'s layout.
    fn fake_state() -> Value {
        let public = identity(SEED, "", "").public_key();
        json!({
            "mac": "AA:BB:CC:DD:EE:FF",
            "config_version": 42,
            "paired_clients": {
                ADMIN_UUID: hex::encode(&[1; 32]),
                USER_UUID: hex::encode(&[2; 32]),
            },
            "client_properties": {
                ADMIN_UUID: {"permissions": 1},
                USER_UUID: {"permissions": 0},
            },
            "accessories_hash": "ignored",
            "client_uuid_to_bytes": {
                ADMIN_UUID: hex::encode(ADMIN_UUID.to_uppercase().as_bytes()),
            },
            "private_key": hex::encode(&SEED),
            "public_key": hex::encode(&public),
        })
    }

    fn store_from(state: &Value) -> Result<Store, String> {
        let state = parse_state(&state.to_string())?;
        build_store(&state, &identity([9; 32], "123-45-678", "AB12"))
    }

    #[test]
    fn maps_identity_and_pairings() {
        let store = store_from(&fake_state()).unwrap();
        assert_eq!(store.identity.device_id, "AA:BB:CC:DD:EE:FF");
        assert_eq!(
            store.identity.public_key(),
            identity(SEED, "", "").public_key()
        );
        assert_eq!(store.identity.setup_code, "123-45-678");
        assert_eq!(store.identity.setup_id, "AB12");
        assert_eq!(store.config_number, 42);
        assert_eq!(store.config_hash, "");
        let expected = vec![
            Pairing {
                id: ADMIN_UUID.to_uppercase(),
                public_key: [1; 32],
                admin: true,
            },
            Pairing {
                id: USER_UUID.to_uppercase(), // no recorded bytes: pyhap's fallback
                public_key: [2; 32],
                admin: false,
            },
        ];
        assert_eq!(store.pairings, expected);
    }

    #[test]
    fn missing_properties_means_admin() {
        let mut state = fake_state();
        state.as_object_mut().unwrap().remove("client_properties");
        let store = store_from(&state).unwrap();
        assert!(store.pairings.iter().all(|pairing| pairing.admin));
    }

    #[test]
    fn refuses_a_mismatched_or_malformed_key() {
        let mut state = fake_state();
        let mut public = identity(SEED, "", "").public_key();
        public[0] ^= 1;
        state["public_key"] = json!(hex::encode(&public));
        assert!(store_from(&state).unwrap_err().contains("does not derive"));
        state["private_key"] = json!("abcd");
        assert!(store_from(&state).unwrap_err().contains("private_key"));
        assert!(parse_state("{\"mac\": 1}").is_err());
    }

    #[test]
    fn summary_has_no_secrets() {
        let store = store_from(&fake_state()).unwrap();
        let mut secrets = Secrets::default();
        secrets.set_tuya_key("dev1", LocalKey::parse(FAKE_TUYA_KEY).unwrap());
        let paths = Paths::resolve(Some("/tmp/lights".into()), None).unwrap();
        let text = summary(&store, &secrets, &paths);
        assert!(text.contains(&ADMIN_UUID.to_uppercase()), "{text}");
        for secret in [FAKE_TUYA_KEY, "123-45-678", &hex::encode(&SEED)] {
            assert!(!text.contains(secret), "{text}");
        }
    }
}
