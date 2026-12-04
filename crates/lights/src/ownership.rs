//! Who owns what the daemon creates in the state directory.
//!
//! The LaunchDaemon runs as root (macOS Local Network privacy exempts only
//! root, Apple TN3179), but the state directory and the CLI belong to the
//! user. A file the daemon creates there is handed to the directory's owner,
//! and only as it is born: [`create_owned`] makes it with `create_new`, which
//! refuses any name that already exists, and changes the owner through the
//! new file's own descriptor.
//!
//! Nothing changes the owner of an existing file, and nothing changes an
//! owner by name. The user controls every name in their directory, and macOS
//! lets a user hard-link a file they do not own, so a name there can stand
//! for any file on the same volume, the daemon's own binary included. No
//! look at the name first (is it a symlink, how many links has it) holds,
//! because the user can swap the name between the look and the change.

use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::path::Path;

/// The owner of a directory, and so of what the daemon puts in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owner {
    /// User id.
    pub uid: u32,
    /// Group id.
    pub gid: u32,
}

impl Owner {
    /// Whoever owns `dir`.
    pub fn of(dir: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(dir)?;
        Ok(Self {
            uid: metadata.uid(),
            gid: metadata.gid(),
        })
    }

    /// The file `metadata` describes is already this owner's.
    pub fn owns(self, metadata: &Metadata) -> bool {
        metadata.uid() == self.uid
    }
}

/// Create `path`, which must not exist yet, with exactly `mode` and
/// belonging to `owner`. Anything already at `path` (a file, a symlink, a
/// hard link to someone else's file) is refused with
/// [`io::ErrorKind::AlreadyExists`] and left as it was. A daemon not running
/// as root creates its files as their owner and never needs to `chown`.
pub fn create_owned(path: &Path, owner: Owner, mode: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)?;
    // `mode` is filtered by the umask; set it outright.
    file.set_permissions(Permissions::from_mode(mode))?;
    // Through the descriptor, which is the file just created whatever the
    // user has since done to the name, so this can reach nothing else.
    if !owner.owns(&file.metadata()?) {
        fchown(&file, Some(owner.uid), Some(owner.gid))?;
    }
    Ok(file)
}

/// `path`'s own metadata, if it is a regular file and the very one `file`
/// has open; an error for a symlink or anything swapped in since.
pub fn same_file(file: &File, path: &Path) -> io::Result<Metadata> {
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if named.is_file() && (named.dev(), named.ino()) == (opened.dev(), opened.ino()) {
        return Ok(named);
    }
    let why = format!("{} is not the regular file that was opened", path.display());
    Err(io::Error::new(io::ErrorKind::InvalidInput, why))
}

/// The user this process runs as. The standard library has no `getuid`, but
/// a file a process creates belongs to it, so create one in `dir` and look.
pub fn effective_uid(dir: &Path) -> io::Result<u32> {
    let probe = dir.join(format!(".lights-whoami-{}", std::process::id()));
    // Unlinking removes a planted symlink or hard link itself, never its
    // target.
    let _ = fs::remove_file(&probe);
    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&probe);
    let uid = created.and_then(|file| file.metadata()).map(|m| m.uid());
    let _ = fs::remove_file(&probe);
    uid
}

/// Replaying, in tests, what a program running as the user can do to the
/// state directory.
#[cfg(test)]
pub(crate) mod attack {
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    /// A file root owns on the Mac's Data volume, which also holds the temp
    /// directory, so any user may hard-link it there (`ln` needs no rights
    /// on the file itself). The tests run as an ordinary user.
    const ROOT_FILE: &str = "/private/etc/hosts";

    /// A file's owner, group and permission bits.
    pub(crate) type Stamp = (u32, u32, u32);

    /// Hard-link root's file at `at`, and return its owner, group and mode
    /// as they were.
    pub(crate) fn link_root_file(at: &Path) -> Stamp {
        fs::hard_link(ROOT_FILE, at).unwrap();
        stamp()
    }

    /// Root's file still has the owner, group and mode it had.
    pub(crate) fn assert_root_file_untouched(before: Stamp) {
        assert_eq!(stamp(), before, "{ROOT_FILE} was changed");
    }

    /// `at` is still a name for root's file.
    pub(crate) fn still_links_root_file(at: &Path) -> bool {
        let named = fs::symlink_metadata(at).unwrap();
        let root = fs::metadata(ROOT_FILE).unwrap();
        (named.dev(), named.ino()) == (root.dev(), root.ino())
    }

    fn stamp() -> Stamp {
        let metadata = fs::metadata(ROOT_FILE).unwrap();
        assert_eq!(metadata.uid(), 0, "{ROOT_FILE} is not root's");
        (metadata.uid(), metadata.gid(), metadata.mode())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lights-owner-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn files_this_process_creates_are_its_own() {
        let dir = scratch("whoami");
        let owner = Owner::of(&dir).unwrap();
        assert_eq!(effective_uid(&dir).unwrap(), owner.uid);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "probe left behind");
        // Already the owner's: no chown rights needed.
        let file = create_owned(&dir.join("daemon.lock"), owner, 0o600).unwrap();
        let metadata = file.metadata().unwrap();
        assert!(owner.owns(&metadata));
        assert_eq!(metadata.mode() & 0o777, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_symlink_at_the_name_is_refused_and_not_followed() {
        let dir = scratch("symlink");
        let path = dir.join("daemon.lock");
        let target = dir.join("elsewhere");
        symlink(&target, &path).unwrap();
        let owner = Owner::of(&dir).unwrap();
        let error = create_owned(&path, owner, 0o600).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(!target.exists(), "the symlink was followed");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_hard_link_at_the_name_is_refused_and_never_chowned() {
        let dir = scratch("hardlink");
        let path = dir.join("daemon.lock");
        let before = attack::link_root_file(&path);
        let owner = Owner::of(&dir).unwrap();
        // Opening root's file, or a chown of it, would fail differently.
        let error = create_owned(&path, owner, 0o600).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        attack::assert_root_file_untouched(before);
        assert!(attack::still_links_root_file(&path));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_name_swapped_for_a_symlink_is_not_the_file_opened() {
        let dir = scratch("swap");
        let path = dir.join("daemon.lock");
        fs::write(&path, "").unwrap();
        let opened = File::open(&path).unwrap();
        assert!(same_file(&opened, &path).is_ok());
        fs::remove_file(&path).unwrap();
        symlink(dir.join("elsewhere"), &path).unwrap();
        let error = same_file(&opened, &path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        fs::remove_dir_all(dir).unwrap();
    }
}
