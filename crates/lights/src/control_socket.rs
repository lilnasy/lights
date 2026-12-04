//! The control socket's file: where it is bound, who can connect to it, and
//! its removal when the server stops.
//!
//! Connecting to a Unix socket needs write permission on the socket file,
//! so the state directory's owner must own it, with a mode that keeps
//! everyone else out. A daemon running as that owner binds `control.sock`
//! in the state directory and is done. A root daemon cannot: its socket is
//! born root's, and giving it away there would mean a `chown` by name in a
//! directory the user controls, which the user can aim at another file (see
//! [`crate::ownership`]). So root binds the socket in [`RUNTIME_DIR`], where
//! nobody else can change a name, gives it to the owner there, and leaves a
//! symlink to it at `control.sock` for the CLI to follow. In the state
//! directory root only removes and creates that one name: it changes no
//! owner and no mode there, and never connects through a name the user may
//! have planted.

use std::fs::{self, DirBuilder, Metadata};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt, lchown, symlink};
use std::path::{Path, PathBuf};

use tokio::net::UnixListener;

use crate::files;
use crate::instance::Privileges;
use crate::ownership::Owner;

/// Where a root daemon binds its control sockets. Its parent, `/var/run`,
/// belongs to root and only root and the system's `daemon` group can write
/// to it, so once this directory is root's, nobody else can replace a name
/// in it.
const RUNTIME_DIR: &str = "/var/run/lights";

/// The socket this process bound, and the link to it if it made one. Both
/// are removed when the server stops (the daemon exiting drops this), so the
/// CLI sees "not running" afterwards; a process that never bound the socket
/// never removes it.
pub struct Bound {
    socket: PathBuf,
    link: Option<PathBuf>,
}

impl Drop for Bound {
    fn drop(&mut self) {
        // Nothing useful to do if they are already gone. Removing a name
        // never follows it, whatever the user has put there.
        if let Some(link) = &self.link {
            let _ = fs::remove_file(link);
        }
        let _ = fs::remove_file(&self.socket);
    }
}

/// Bind the socket the CLI reaches at `path` (`control.sock` in the state
/// directory) so that only `privileges.owner` and root can connect.
pub fn bind(path: &Path, privileges: Privileges) -> io::Result<(UnixListener, Bound)> {
    // Root serving someone else's state directory.
    if privileges.root && privileges.owner.uid != 0 {
        let runtime = Path::new(RUNTIME_DIR);
        prepare_runtime(runtime)?;
        return bind_linked(path, runtime, privileges.owner);
    }
    bind_here(path, privileges.root)
}

/// Bind at `path` itself, as the state directory's owner: the socket is
/// theirs from the start.
///
/// As the user, set mode 0600. As root, in a directory of root's, rely on
/// the creation mode instead: launchd's umask (077) must already deny group
/// and others write, and the bind is refused if it does not.
fn bind_here(path: &Path, root: bool) -> io::Result<(UnixListener, Bound)> {
    remove_stale(path)?;
    let listener = UnixListener::bind(path)?;
    let bound = Bound {
        socket: path.to_owned(),
        link: None,
    };
    if root {
        refuse_shared(path)?;
    } else {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok((listener, bound))
}

/// As root for `owner`: bind in `runtime`, make the socket `owner`'s, mode
/// 0600, there, and link `path` to it.
fn bind_linked(path: &Path, runtime: &Path, owner: Owner) -> io::Result<(UnixListener, Bound)> {
    let socket = runtime.join(socket_name(&fs::metadata(files::directory(path))?));
    remove_stale_link(path)?;
    remove_stale(&socket)?;
    let listener = UnixListener::bind(&socket)?;
    let mut bound = Bound {
        socket: socket.clone(),
        link: None,
    };
    // By name, which is safe only because nobody but root can change the
    // names in `runtime`.
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    lchown(&socket, Some(owner.uid), Some(owner.gid))?;
    symlink(&socket, path)?;
    bound.link = Some(path.to_owned());
    Ok((listener, bound))
}

/// One socket per state directory, as there is one daemon per state
/// directory: named after the directory's device and inode.
fn socket_name(state: &Metadata) -> String {
    format!("{}-{}.sock", state.dev(), state.ino())
}

/// Create `dir` if it is missing, check that it is root's, and let others
/// search it (the daemon's umask took that away), since the CLI reaches its
/// socket through it. Changing the mode by name is safe in `/var/run`.
fn prepare_runtime(dir: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o755).create(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    root_owned(&fs::symlink_metadata(dir)?, dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755))
}

/// `dir` must be a directory of root's itself, not a symlink to one: anyone
/// else who owned it could swap the names in it.
fn root_owned(metadata: &Metadata, dir: &Path) -> io::Result<()> {
    if metadata.is_dir() && metadata.uid() == 0 {
        return Ok(());
    }
    let why = format!("{} is not a directory owned by root", dir.display());
    Err(io::Error::new(io::ErrorKind::PermissionDenied, why))
}

/// Fails when group or others could write to (so connect to) `path`.
fn refuse_shared(path: &Path) -> io::Result<()> {
    let mode = fs::symlink_metadata(path)?.mode();
    if others_can_connect(mode) {
        let why = format!(
            "{} was created mode {:o}; set Umask 077 for the daemon",
            path.display(),
            mode & 0o777
        );
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
    }
    Ok(())
}

/// Connecting to a Unix socket needs write permission on it.
fn others_can_connect(mode: u32) -> bool {
    mode & 0o022 != 0
}

/// Remove a socket left by a previous run, but never a live one or a file
/// that is not a socket.
fn remove_stale(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    if !metadata.file_type().is_socket() {
        let why = format!("{} exists and is not a socket", path.display());
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, why));
    }
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        let why = format!("another daemon is answering on {}", path.display());
        return Err(io::Error::new(io::ErrorKind::AddrInUse, why));
    }
    fs::remove_file(path)
}

/// Clear the state directory's `path` for the link. A link or a socket
/// there is left from an earlier run, since this process holds the state
/// directory's lock, so it is removed without connecting through it (the
/// user may have aimed it anywhere). Anything else is refused.
fn remove_stale_link(path: &Path) -> io::Result<()> {
    let kind = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?.file_type(),
    };
    if !(kind.is_symlink() || kind.is_socket()) {
        let why = format!("{} exists and is not a socket or link", path.display());
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, why));
    }
    fs::remove_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ownership::attack;
    use std::os::unix::net::UnixStream;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lights-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_owner_write_keeps_others_out() {
        assert!(!others_can_connect(0o140_755));
        assert!(!others_can_connect(0o140_700));
        assert!(others_can_connect(0o140_775));
        assert!(others_can_connect(0o140_757));
    }

    #[tokio::test]
    async fn only_the_binder_removes_the_socket() {
        let dir = scratch("sock");
        let path = dir.join("control.sock");
        let user = Privileges {
            root: false,
            owner: Owner::of(&dir).unwrap(),
        };
        let (listener, bound) = bind(&path, user).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        drop((listener, bound));
        assert!(!path.exists());
        fs::write(&path, "not a socket").unwrap();
        assert!(bind(&path, user).is_err());
        assert!(
            path.exists(),
            "a file this process did not bind was removed"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn root_binds_elsewhere_and_links_the_state_directory_to_it() {
        // A scratch directory stands in for /var/run/lights: the steps are
        // root's, minus the check that the directory is root's. Its name is
        // short because a socket's path must fit in 104 bytes.
        let (state, runtime) = (scratch("state"), scratch("run"));
        let path = state.join("control.sock");
        let owner = Owner::of(&state).unwrap();
        let (listener, bound) = bind_linked(&path, &runtime, owner).unwrap();
        let socket = fs::read_link(&path).unwrap();
        assert_eq!(socket.parent(), Some(runtime.as_path()));
        let metadata = fs::symlink_metadata(&socket).unwrap();
        assert!(metadata.file_type().is_socket());
        assert!(owner.owns(&metadata));
        assert_eq!(metadata.mode() & 0o777, 0o600);
        UnixStream::connect(&path).unwrap();
        drop((listener, bound));
        assert!(!path.exists() && !socket.exists());
        fs::remove_dir_all(state).unwrap();
        fs::remove_dir_all(runtime).unwrap();
    }

    #[tokio::test]
    async fn a_hard_link_at_the_socket_name_is_never_chowned() {
        let (state, runtime) = (scratch("state2"), scratch("run2"));
        let path = state.join("control.sock");
        let owner = Owner::of(&state).unwrap();
        // Planted before the daemon starts: refused and left alone.
        let before = attack::link_root_file(&path);
        assert!(bind_linked(&path, &runtime, owner).is_err());
        attack::assert_root_file_untouched(before);
        assert!(attack::still_links_root_file(&path));
        // Swapped in while the daemon runs: at exit only the name goes.
        fs::remove_file(&path).unwrap();
        let served = bind_linked(&path, &runtime, owner).unwrap();
        fs::remove_file(&path).unwrap();
        attack::link_root_file(&path);
        drop(served);
        attack::assert_root_file_untouched(before);
        assert!(!path.exists());
        fs::remove_dir_all(state).unwrap();
        fs::remove_dir_all(runtime).unwrap();
    }

    #[test]
    fn the_runtime_directory_must_be_roots_own() {
        let root = Path::new("/");
        let accepted = root_owned(&fs::symlink_metadata(root).unwrap(), root);
        assert!(accepted.is_ok());
        // The test does not run as root.
        let mine = scratch("run3");
        let refused = root_owned(&fs::symlink_metadata(&mine).unwrap(), &mine);
        let error = refused.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let link = mine.join("link");
        symlink(root, &link).unwrap();
        let refused = root_owned(&fs::symlink_metadata(&link).unwrap(), &link);
        assert!(refused.is_err());
        fs::remove_dir_all(mine).unwrap();
    }
}
