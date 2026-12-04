//! This daemon process: the only one for its state directory, and who it
//! runs as.
//!
//! A second `lights serve` would remove the live daemon's control socket
//! and fight it for the HomeKit port, so each daemon holds an exclusive lock
//! on `daemon.lock` for as long as it runs; the kernel drops the lock when
//! the process exits, however it exits.

use std::fs::{self, File, Metadata, TryLockError};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::ownership::{self, Owner};
use crate::paths::Paths;

/// Owner read/write only.
const PRIVATE: u32 = 0o600;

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

/// Become the only daemon for `paths`, whose directory must already exist
/// (the daemon never creates it: see [`Paths::enter`]), or say who already
/// is.
pub fn claim(paths: &Paths) -> Result<Instance, String> {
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
    Ok(file)
}

/// Open the lock file without following a symlink planted in the user's
/// directory, and without changing the owner of anything that is already
/// there: the user can hard-link a file they do not own, root's binary
/// included, at this name (see [`crate::ownership`]). It is never removed
/// and recreated (a live daemon may hold a lock on it), so either create it
/// with [`ownership::create_owned`], which refuses any existing name and
/// hands the new file to `owner`, or open the existing one read-only (enough
/// to lock) and use it as it is, only if it is a regular file that already
/// belongs to `owner`.
fn open_lock(path: &Path, owner: Owner) -> io::Result<File> {
    refuse_non_file(path)?;
    let file = match ownership::create_owned(path, owner, PRIVATE) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => File::open(path)?,
        other => other?,
    };
    owned_by(&ownership::same_file(&file, path)?, path, owner)?;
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

/// The lock file must already be the state directory owner's. One that
/// belongs to anyone else, root included, may be a link to a file the user
/// has no right to lock; the daemon leaves it alone and refuses to start.
fn owned_by(named: &Metadata, path: &Path, owner: Owner) -> io::Result<()> {
    if owner.owns(named) {
        return Ok(());
    }
    let why = format!(
        "{} belongs to uid {}, not to the state directory's owner (uid {}); \
         remove it and start the daemon again",
        path.display(),
        named.uid(),
        owner.uid
    );
    Err(io::Error::new(io::ErrorKind::PermissionDenied, why))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ownership::attack;
    use std::path::PathBuf;

    /// A state directory that exists, with nothing in it.
    fn state(name: &str) -> (PathBuf, Paths) {
        let dir = std::env::temp_dir().join(format!("lights-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let paths = Paths::resolve(Some(dir.clone().into()), None).unwrap();
        (dir, paths)
    }

    #[test]
    fn a_symlink_lock_is_refused_and_its_target_untouched() {
        let (dir, paths) = state("lock-link");
        let target = dir.join("target");
        std::os::unix::fs::symlink(&target, paths.lock()).unwrap();
        let error = claim(&paths).unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
        assert!(!target.exists(), "the symlink was followed");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_hard_linked_lock_owned_by_root_is_refused_and_never_chowned() {
        // The attack on root's binary: link it at daemon.lock and wait for
        // the root daemon to hand the lock to the user.
        let (dir, paths) = state("lock-hardlink");
        let before = attack::link_root_file(&paths.lock());
        let error = claim(&paths).unwrap_err();
        assert!(error.contains("belongs to uid 0"), "{error}");
        attack::assert_root_file_untouched(before);
        assert!(attack::still_links_root_file(&paths.lock()));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_one_daemon_per_state_directory() {
        let (dir, paths) = state("instance");
        let first = claim(&paths).unwrap();
        // The test runner created the directory, so it owns it, and the
        // lock it created is its own.
        assert_eq!(first.privileges.owner, Owner::of(&dir).unwrap());
        let lock = fs::symlink_metadata(paths.lock()).unwrap();
        assert!(first.privileges.owner.owns(&lock));
        assert_eq!(lock.mode() & 0o777, PRIVATE);
        let second = claim(&paths).unwrap_err();
        assert!(second.contains("another lights daemon"), "{second}");
        drop(first);
        // The existing lock, already the owner's, is used as it is.
        assert!(claim(&paths).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }
}
