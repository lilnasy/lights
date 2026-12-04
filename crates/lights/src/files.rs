//! Owner-only files written atomically, so a crash never leaves half a file
//! and no one else ever sees the contents (the same steps as
//! `lights-hap-pairing`'s store). A file belongs to its directory's owner,
//! even when the root daemon writes it (see [`crate::ownership`]).

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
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
    let mut file = ownership::create_owned(path, owner, PRIVATE)?;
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
pub fn directory(path: &Path) -> &Path {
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
    use crate::ownership::attack;
    use std::fs::Permissions;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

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

    #[test]
    fn hard_links_at_either_name_are_replaced_not_written_through() {
        let dir = scratch("hardlink");
        let path = dir.join("mode");
        let before = attack::link_root_file(&path);
        attack::link_root_file(&temp_path(&path));
        write_private(&path, b"standby\n").unwrap();
        attack::assert_root_file_untouched(before);
        assert!(!attack::still_links_root_file(&path));
        assert_eq!(fs::read_to_string(&path).unwrap(), "standby\n");
        let written = fs::metadata(&path).unwrap();
        assert_eq!(written.uid(), Owner::of(&dir).unwrap().uid);
        assert_eq!(written.nlink(), 1);
        assert!(!temp_path(&path).exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
