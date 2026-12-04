//! `hap.json`: the identity, pairings and `c#`, as JSON with hex keys
//! (field names follow Home Assistant's state file where they overlap).
//!
//! Written to a temporary file in the same directory, flushed, then renamed
//! over the old one, so a crash leaves either the old or the new store.
//! Mode 0600: the file holds the bridge's private key. Errors never quote
//! the file's contents.

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::encoding::{hex, unhex};
use crate::identity::{is_device_id, is_setup_id, setup_code_number};
use crate::{Identity, Pairing, Store};

const PRIVATE: u32 = 0o600;

#[derive(Serialize, Deserialize)]
struct StoreFile {
    device_id: String,
    /// Ed25519 seed, hex.
    private_key: String,
    /// Derived from `private_key`; checked on load to catch a damaged file.
    public_key: String,
    setup_code: String,
    setup_id: String,
    pairings: Vec<PairingFile>,
    config_number: u32,
    config_hash: String,
}

#[derive(Serialize, Deserialize)]
struct PairingFile {
    id: String,
    public_key: String,
    admin: bool,
}

/// Read and validate a store.
pub(crate) fn load(path: &Path) -> io::Result<Store> {
    let text = fs::read_to_string(path)?;
    let file: StoreFile = serde_json::from_str(&text).map_err(|e| {
        invalid(&format!(
            "{}: not a store (line {}, column {})",
            path.display(),
            e.line(),
            e.column()
        ))
    })?;
    from_file(file).map_err(|why| invalid(&format!("{}: {why}", path.display())))
}

fn from_file(file: StoreFile) -> Result<Store, &'static str> {
    let seed = unhex::<32>(&file.private_key).ok_or("private_key is not 32 bytes of hex")?;
    let identity = Identity::from_seed(file.device_id, seed, file.setup_code, file.setup_id);
    if unhex::<32>(&file.public_key) != Some(identity.public_key()) {
        return Err("public_key does not match private_key");
    }
    check_identity(&identity)?;
    let pairings = file
        .pairings
        .into_iter()
        .map(|p| {
            let public_key = unhex::<32>(&p.public_key)
                .ok_or("a pairing's public_key is not 32 bytes of hex")?;
            Ok(Pairing {
                id: p.id,
                public_key,
                admin: p.admin,
            })
        })
        .collect::<Result<Vec<_>, &'static str>>()?;
    Ok(Store {
        identity,
        pairings,
        config_number: file.config_number,
        config_hash: file.config_hash,
    })
}

fn check_identity(identity: &Identity) -> Result<(), &'static str> {
    if !is_device_id(&identity.device_id) {
        return Err("device_id is not XX:XX:XX:XX:XX:XX");
    }
    if setup_code_number(&identity.setup_code).is_none() {
        return Err("setup_code is not XXX-XX-XXX");
    }
    if !is_setup_id(&identity.setup_id) {
        return Err("setup_id is not four characters of 0-9A-Z");
    }
    Ok(())
}

fn to_file(store: &Store) -> StoreFile {
    let identity = &store.identity;
    StoreFile {
        device_id: identity.device_id.clone(),
        private_key: hex(identity.seed()),
        public_key: hex(&identity.public_key()),
        setup_code: identity.setup_code.clone(),
        setup_id: identity.setup_id.clone(),
        pairings: store
            .pairings
            .iter()
            .map(|p| PairingFile {
                id: p.id.clone(),
                public_key: hex(&p.public_key),
                admin: p.admin,
            })
            .collect(),
        config_number: store.config_number,
        config_hash: store.config_hash.clone(),
    }
}

/// Replace the store at `path` atomically.
pub(crate) fn save(store: &Store, path: &Path) -> io::Result<()> {
    let mut json = serde_json::to_vec_pretty(&to_file(store)).map_err(io::Error::other)?;
    json.push(b'\n');
    let temporary = temporary_path(path)?;
    let written = write_private(&temporary, &json).and_then(|()| fs::rename(&temporary, path));
    if written.is_err() {
        // Best effort: the error that matters is `written`.
        let _ = fs::remove_file(&temporary);
    }
    written?;
    sync_directory(path);
    Ok(())
}

/// `.hap.json.tmp` next to `hap.json`.
fn temporary_path(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "store path has no file name")
    })?;
    let mut temporary = std::ffi::OsString::from(".");
    temporary.push(name);
    temporary.push(".tmp");
    Ok(path.with_file_name(temporary))
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // The daemon runs as root in a directory the user owns: never open an
    // existing path (it could be a planted symlink, or a hard link to a file
    // the user does not own). Remove any leftover, then create exclusively;
    // O_EXCL refuses any existing name and does not follow symlinks.
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let owner = fs::metadata(directory(path))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PRIVATE)
        .open(path)?;
    file.set_permissions(Permissions::from_mode(PRIVATE))?;
    // The store belongs to its directory's owner, even when root saves it.
    // Changed through the new file's descriptor, never by name: whoever
    // owns the directory can put a hard link to any file at a name in it.
    if file.metadata()?.uid() != owner.uid() {
        fchown(&file, Some(owner.uid()), Some(owner.gid()))?;
    }
    file.write_all(bytes)?;
    file.sync_all()
}

/// The directory `path` is in.
fn directory(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Make the rename itself durable. Best effort: not every filesystem lets
/// a directory be synced, and the data is already safe either way.
fn sync_directory(path: &Path) {
    if let Ok(directory) = File::open(directory(path)) {
        let _ = directory.sync_all();
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{paired_store, vectors};
    use std::os::unix::fs::symlink;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("lights-hap-pairing-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir.join("hap.json")
    }

    #[test]
    fn round_trips_with_private_permissions() {
        let path = scratch("round-trip");
        let mut store = paired_store();
        store.config_number = 155;
        store.config_hash = "abc".to_owned();
        store.save(&path).unwrap();
        store.pairings[0].admin = false;
        store.save(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let loaded = Store::load(&path).unwrap();
        assert_eq!(loaded.pairings, store.pairings);
        assert_eq!(loaded.identity.seed(), store.identity.seed());
        assert_eq!(loaded.identity.device_id, store.identity.device_id);
        assert_eq!(
            (loaded.config_number, loaded.config_hash.as_str()),
            (155, "abc")
        );
        assert!(!temporary_path(&path).unwrap().exists());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn file_uses_hex_keys_and_stored_identifiers() {
        let file = serde_json::to_value(to_file(&paired_store())).unwrap();
        let v = vectors();
        assert_eq!(file["private_key"], v["identity"]["seed"]);
        assert_eq!(file["public_key"], v["identity"]["public_key"]);
        assert_eq!(file["pairings"][0]["id"], v["pair_setup"]["controller_id"]);
        assert_eq!(
            file["pairings"][0]["public_key"],
            v["pair_setup"]["controller_ltpk"]
        );
    }

    #[test]
    fn refuses_damaged_files_without_quoting_them() {
        let path = scratch("damaged");
        let mut file = serde_json::to_value(to_file(&paired_store())).unwrap();
        file["public_key"] = serde_json::Value::from("00".repeat(32));
        fs::write(&path, file.to_string()).unwrap();
        let error = Store::load(&path).unwrap_err().to_string();
        assert!(error.contains("public_key does not match"), "{error}");
        fs::write(&path, b"{\"private_key\": 12345}").unwrap();
        let error = Store::load(&path).unwrap_err().to_string();
        assert!(!error.contains("12345"), "{error}");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// A root file on the same (Data) volume as the temp directory. macOS
    /// lets any user hard-link a file they do not own, so a program running
    /// as the user can put this one at either name the store uses. The
    /// tests run as an ordinary user, so a chown of it would fail; they
    /// check the save never reaches it at all.
    const ROOT_FILE: &str = "/private/etc/hosts";

    fn root_file_stamp() -> (u32, u32, u32) {
        let metadata = fs::metadata(ROOT_FILE).unwrap();
        assert_eq!(metadata.uid(), 0, "{ROOT_FILE} is not root's");
        (metadata.uid(), metadata.gid(), metadata.mode())
    }

    /// Plant names for root's file at `hap.json` and its temp name with
    /// `plant`, save, and check that both names were replaced by a fresh
    /// file of the directory owner's and root's file was left alone.
    fn save_over(name: &str, plant: fn(&str, &Path) -> io::Result<()>) {
        let before = root_file_stamp();
        let path = scratch(name);
        plant(ROOT_FILE, &path).unwrap();
        plant(ROOT_FILE, &temporary_path(&path).unwrap()).unwrap();
        paired_store().save(&path).unwrap();
        assert_eq!(root_file_stamp(), before);
        let saved = fs::symlink_metadata(&path).unwrap();
        assert!(saved.is_file());
        assert_ne!(saved.ino(), fs::metadata(ROOT_FILE).unwrap().ino());
        let directory = fs::metadata(path.parent().unwrap()).unwrap();
        assert_eq!((saved.uid(), saved.nlink()), (directory.uid(), 1));
        assert!(!temporary_path(&path).unwrap().exists());
        assert!(Store::load(&path).is_ok());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn hard_links_at_either_name_are_replaced_never_chowned() {
        save_over("hardlink", |target, at| fs::hard_link(target, at));
    }

    #[test]
    fn symlinks_at_either_name_are_replaced_never_followed() {
        save_over("symlink", |target, at| symlink(target, at));
    }

    #[test]
    fn debug_output_never_contains_the_seed() {
        let store = paired_store();
        let printed = format!("{store:?}");
        assert!(!printed.contains(&hex(store.identity.seed())));
        assert!(!printed.contains("seed"), "{printed}");
        assert!(printed.contains(&store.identity.device_id));
    }
}
