//! Owner-only files written atomically, so a crash never leaves half a file
//! and no one else ever sees the contents (the same steps as
//! `lights-hap-pairing`'s store). A file belongs to its directory's owner,
//! even when the root daemon writes it (see [`crate::ownership`]).

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::ownership::{self, Owner};

/// Owner read/write only.
const PRIVATE: u32 = 0o600;

/// Replace `path` with `contents`, mode 0600, owned by the directory's
/// owner: a fresh temp file beside it, fsynced, renamed over `path`, then
/// the directory fsynced.
pub fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    let owner = Owner::of(directory(path))?;
    let temp = temp_path(path);
    // A leftover from a crashed write may have any mode; never reuse it.
    match fs::remove_file(&temp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let written = write_new(&temp, contents, owner).and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        // Best effort: the error that matters is `written`.
        let _ = fs::remove_file(&temp);
    }
    written?;
    sync_directory(path);
    Ok(())
}

/// Create `path` (it must not exist) as 0600 for `owner` and write
/// `contents` durably.
fn write_new(path: &Path, contents: &[u8], owner: Owner) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PRIVATE)
        .open(path)?;
    // `mode` is filtered by the umask; set it outright.
    file.set_permissions(Permissions::from_mode(PRIVATE))?;
    ownership::hand_over_open(&file, path, owner)?;
    file.write_all(contents)?;
    file.sync_all()
}

/// Make the rename itself durable. Best effort: not every filesystem lets a
/// directory be synced, and the data is already safe either way.
fn sync_directory(path: &Path) {
    if let Ok(directory) = File::open(directory(path)) {
        let _ = directory.sync_all();
    }
}

/// The directory `path` is in.
fn directory(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// `path` with `.tmp` appended, in the same directory so rename is atomic.
fn temp_path(path: &Path) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(".tmp");
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lights-files-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn temp_file_sits_next_to_the_target() {
        assert_eq!(
            temp_path(Path::new("/a/secrets.json")),
            PathBuf::from("/a/secrets.json.tmp")
        );
        assert_eq!(
            temp_path(Path::new("/a/mode")),
            PathBuf::from("/a/mode.tmp")
        );
    }

    #[test]
    fn replaces_contents_as_owner_only() {
        let dir = scratch("replace");
        let path = dir.join("mode");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"new\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
        assert_eq!(mode_of(&path), 0o600);
        assert!(!temp_path(&path).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_leftover_world_readable_temp_is_not_reused() {
        let dir = scratch("leftover");
        let path = dir.join("secrets.json");
        let temp = temp_path(&path);
        fs::write(&temp, "stale").unwrap();
        fs::set_permissions(&temp, Permissions::from_mode(0o666)).unwrap();
        write_private(&path, b"{}").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
        assert_eq!(mode_of(&path), 0o600);
        fs::remove_dir_all(dir).unwrap();
    }
}
