//! Who owns what the daemon creates in the state directory.
//!
//! The LaunchDaemon runs as root (macOS Local Network privacy exempts only
//! root, Apple TN3179), but the state directory and the CLI belong to the
//! user. Everything the daemon creates there is handed to the directory's
//! owner. As root it never follows a symlink while doing so: the directory
//! is writable by the user, who must not be able to aim a root `chown` at
//! some other file.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, fchown, lchown};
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

    fn owns(self, metadata: &Metadata) -> bool {
        metadata.uid() == self.uid
    }
}

/// Give `path` itself (a symlink is changed, never its target) to `owner`.
/// Nothing to do when it is missing or already the owner's, so a daemon not
/// running as root never needs the right to `chown`.
pub fn hand_over(path: &Path, owner: Owner) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(metadata) if owner.owns(&metadata) => Ok(()),
        Ok(_) => lchown(path, Some(owner.uid), Some(owner.gid)),
    }
}

/// Give the open `file` to `owner`, but only if `path` still names that
/// same regular file: a symlink swapped in at `path` is refused.
pub fn hand_over_open(file: &File, path: &Path, owner: Owner) -> io::Result<()> {
    if owner.owns(&file.metadata()?) {
        return Ok(());
    }
    same_file(file, path)?;
    fchown(file, Some(owner.uid), Some(owner.gid))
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
    // Unlinking removes a planted symlink itself, never its target.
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
        // Already the owner's, or missing: nothing to do, no chown rights needed.
        let file = dir.join("hap.json");
        fs::write(&file, "{}").unwrap();
        hand_over(&file, owner).unwrap();
        hand_over(&dir.join("missing"), owner).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_swapped_in_symlink_is_never_chowned() {
        let dir = scratch("swap");
        let path = dir.join("daemon.lock");
        fs::write(&path, "").unwrap();
        let opened = File::open(&path).unwrap();
        fs::remove_file(&path).unwrap();
        symlink(dir.join("elsewhere"), &path).unwrap();
        let other = Owner {
            uid: Owner::of(&dir).unwrap().uid + 1,
            gid: 0,
        };
        let error = hand_over_open(&opened, &path, other).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        fs::remove_dir_all(dir).unwrap();
    }
}
