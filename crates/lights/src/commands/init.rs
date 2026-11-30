//! `lights init`: a fresh bridge identity, for a home with no Home Assistant
//! bridge to import. Apple Home then pairs with it from scratch.

use std::fs;
use std::process::ExitCode;

use lights_hap_pairing::{Identity, Store};

use super::{fail, pairing_text, print};
use crate::paths::Paths;

/// How to pair once the identity exists.
const NEXT: &str = "to pair: run the daemon in bridge mode (`lights mode bridge`), then add \
                    the bridge in Apple Home (Add Accessory) with this setup code";

/// Create `hap.json` and print its setup code and how to pair.
pub fn run(paths: &Paths, force: bool, json: bool) -> ExitCode {
    match create(paths, force) {
        Ok(store) if json => print(&pairing_text(&store, true)),
        Ok(store) => print(&format!("{}\n{NEXT}", pairing_text(&store, false))),
        Err(message) => fail(json, message),
    }
}

/// A new identity with no pairings, saved atomically (0600) by the store.
/// An existing `hap.json` (even a dangling symlink) is kept unless `force`:
/// replacing it unpairs every controller.
fn create(paths: &Paths, force: bool) -> Result<Store, String> {
    let path = paths.hap();
    if !force && fs::symlink_metadata(&path).is_ok() {
        return Err(format!(
            "{} already exists; pass --force to replace the bridge identity \
             (every paired controller would have to pair again)",
            path.display()
        ));
    }
    let identity = Identity::generate().map_err(|e| format!("cannot generate an identity: {e}"))?;
    let store = Store {
        identity,
        pairings: Vec::new(),
        config_number: 1,
        config_hash: String::new(),
    };
    let cannot = |e: std::io::Error| format!("cannot write {}: {e}", path.display());
    paths.ensure_dir().map_err(cannot)?;
    store.save(&path).map_err(cannot)?;
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fresh_home() -> Paths {
        let dir = std::env::temp_dir().join(format!("lights-init-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Paths::resolve(Some(dir.into()), None).unwrap()
    }

    #[test]
    fn creates_a_private_unpaired_identity_once() {
        let paths = fresh_home();
        let created = create(&paths, false).unwrap();
        let saved = Store::load(&paths.hap()).unwrap();
        assert_eq!(saved.identity.device_id, created.identity.device_id);
        assert_eq!(saved.identity.setup_code, created.identity.setup_code);
        assert!(saved.pairings.is_empty());
        assert_eq!(saved.config_number, 1);
        assert_eq!(saved.config_hash, "");
        let mode = fs::metadata(paths.hap()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let refused = create(&paths, false).unwrap_err();
        assert!(refused.contains("already exists"), "{refused}");
        let replaced = create(&paths, true).unwrap();
        assert_ne!(replaced.identity.device_id, created.identity.device_id);
        fs::remove_dir_all(paths.dir()).unwrap();
    }
}
