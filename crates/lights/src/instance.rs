//! This daemon process: the only one for its state directory, and who it
//! runs as.
//!
//! A second `lights serve` would remove the live daemon's control socket
//! and fight it for the HomeKit port, so each daemon holds an exclusive lock
//! on `daemon.lock` for as long as it runs; the kernel drops the lock when
//! the process exits, however it exits.

use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use crate::ownership::{self, Owner};
use crate::paths::Paths;

/// Who the daemon runs as, and who its files belong to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Privileges {
    /// Running as root, which macOS Local Network privacy exempts.
    pub root: bool,
    /// The state directory's owner; everything the daemon creates is theirs.
    pub owner: Owner,
}

/// The held lock (dropping it lets another daemon start) and who holds it.
#[derive(Debug)]
pub struct Instance {
    _lock: File,
    /// Who this daemon runs as.
    pub privileges: Privileges,
}

/// Become the only daemon for `paths`, or say who already is.
pub fn claim(paths: &Paths) -> Result<Instance, String> {
    paths.ensure_dir().map_err(|e| {
        let dir = paths.shown().display();
        format!("cannot create the state directory {dir}: {e}")
    })?;
    let privileges = privileges(paths)?;
    let lock = lock(paths, privileges.owner)?;
    Ok(Instance {
        _lock: lock,
        privileges,
    })
}

fn privileges(paths: &Paths) -> Result<Privileges, String> {
    let dir = paths.dir();
    let shown = paths.shown().display();
    let unknown = |e: io::Error| format!("cannot tell who runs the daemon in {shown}: {e}");
    Ok(Privileges {
        root: ownership::effective_uid(dir).map_err(unknown)? == 0,
        owner: Owner::of(dir).map_err(unknown)?,
    })
}

fn lock(paths: &Paths, owner: Owner) -> Result<File, String> {
    let path = paths.lock();
    let failed = |what: &str, e: io::Error| format!("cannot {what} {}: {e}", path.display());
    let file = open_lock(&path, owner).map_err(|e| failed("open", e))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(format!(
                "another lights daemon is already running for {} (it holds daemon.lock); \
                 use `lights restart` to restart it",
                paths.shown().display()
            ));
        }
        Err(TryLockError::Error(e)) => return Err(failed("lock", e)),
    }
    ownership::hand_over_open(&file, &path, owner).map_err(|e| failed("hand over", e))?;
    Ok(file)
}

/// Open the lock file without following a symlink planted in the user's
/// directory. It is never removed and recreated (a live daemon may hold a
/// lock on it), so: create it with `create_new`, which refuses any existing
/// name, symlinks included; or open the existing one read-only (enough to
/// lock) and accept it only if it is a regular file owned by `owner` or root.
fn open_lock(path: &Path, owner: Owner) -> io::Result<File> {
    refuse_non_file(path)?;
    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path);
    let file = match created {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => File::open(path)?,
        other => other?,
    };
    trusted(&ownership::same_file(&file, path)?, path, owner)?;
    Ok(file)
}

/// Refuse a symlink (or anything else) at `path` before opening it at all.
fn refuse_non_file(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|existing| !existing.is_file()) {
        let why = format!("{} is not a regular file", path.display());
        return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
    }
    Ok(())
}

/// Only the state directory's owner or root may have made the lock file.
fn trusted(named: &Metadata, path: &Path, owner: Owner) -> io::Result<()> {
    if named.uid() == owner.uid || named.uid() == 0 {
        return Ok(());
    }
    let why = format!(
        "{} belongs to uid {}, neither the state directory's owner nor root",
        path.display(),
        named.uid()
    );
    Err(io::Error::new(io::ErrorKind::PermissionDenied, why))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_symlink_lock_is_refused_and_its_target_untouched() {
        let dir = std::env::temp_dir().join(format!("lights-lock-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let paths = Paths::resolve(Some(dir.clone().into()), None).unwrap();
        paths.ensure_dir().unwrap();
        let target = dir.join("target");
        std::os::unix::fs::symlink(&target, paths.lock()).unwrap();
        let error = claim(&paths).unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
        assert!(!target.exists(), "the symlink was followed");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_one_daemon_per_state_directory() {
        let dir = std::env::temp_dir().join(format!("lights-instance-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths::resolve(Some(dir.clone().into()), None).unwrap();
        let first = claim(&paths).unwrap();
        // The test runner created the directory, so it owns it.
        assert_eq!(first.privileges.owner, Owner::of(&dir).unwrap());
        let second = claim(&paths).unwrap_err();
        assert!(second.contains("another lights daemon"), "{second}");
        drop(first);
        assert!(claim(&paths).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
