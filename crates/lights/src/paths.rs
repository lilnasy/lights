//! Where the daemon keeps its state: `~/Library/Application Support/lights`,
//! or `$LIGHTS_HOME` when set (for tests and trial runs).

use std::ffi::OsString;
use std::fs::{self, DirBuilder, Metadata};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

/// The state directory and the files in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    dir: PathBuf,
    /// The directory as people know it, for messages; differs from `dir`
    /// once [`Paths::enter`] has made `dir` relative.
    shown: PathBuf,
}

impl Paths {
    /// From the process environment.
    pub fn from_env() -> Result<Self, String> {
        Self::resolve(std::env::var_os("LIGHTS_HOME"), std::env::var_os("HOME"))
    }

    /// `lights_home` if set and non-empty, else the Mac location under `home`.
    pub fn resolve(lights_home: Option<OsString>, home: Option<OsString>) -> Result<Self, String> {
        if let Some(dir) = lights_home.filter(|dir| !dir.is_empty()) {
            return Ok(Self::at(dir.into()));
        }
        let home = home
            .filter(|home| !home.is_empty())
            .ok_or("neither LIGHTS_HOME nor HOME is set")?;
        Ok(Self::at(
            Path::new(&home).join("Library/Application Support/lights"),
        ))
    }

    fn at(dir: PathBuf) -> Self {
        Self {
            shown: dir.clone(),
            dir,
        }
    }

    /// For the daemon: change into the state directory, then name its files
    /// relative to it. The directory is in the user's home, where the user
    /// can swap any part of its path for a symlink at any time; the working
    /// directory stays the one entered, so a later swap cannot send root's
    /// reads and writes elsewhere. It must belong to whoever owns `$HOME`
    /// (when set), so a symlink planted before the daemon starts cannot
    /// either.
    ///
    /// It must also exist already. The daemon never creates it: as root it
    /// would create a directory wherever such a symlink pointed before the
    /// owner check could refuse, and a directory root creates is root's, so
    /// it would fail that check anyway. The CLI creates it, as the user.
    pub fn enter(&self) -> io::Result<Self> {
        std::env::set_current_dir(&self.dir).map_err(not_entered)?;
        if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
            owned_like(&fs::metadata(".")?, &fs::metadata(home)?)?;
        }
        Ok(Self {
            dir: PathBuf::from("."),
            shown: self.shown.clone(),
        })
    }

    /// The state directory, for file operations.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The state directory as people know it, for messages.
    pub fn shown(&self) -> &Path {
        &self.shown
    }

    /// The home: the bridge and its lights (shape: `deploy/home.example.json`).
    pub fn home(&self) -> PathBuf {
        self.dir.join("home.json")
    }

    /// The HomeKit store: identity, pairings, `c#`.
    pub fn hap(&self) -> PathBuf {
        self.dir.join("hap.json")
    }

    /// Driver secrets (Tuya local keys).
    pub fn secrets(&self) -> PathBuf {
        self.dir.join("secrets.json")
    }

    /// Which subsystems the daemon runs (see `mode.rs`).
    pub fn mode(&self) -> PathBuf {
        self.dir.join("mode")
    }

    /// Held exclusively by the running daemon.
    pub fn lock(&self) -> PathBuf {
        self.dir.join("daemon.lock")
    }

    /// The control socket the CLI talks to.
    pub fn socket(&self) -> PathBuf {
        self.dir.join("control.sock")
    }

    /// Create the state directory (owner-only) if it does not exist. For the
    /// CLI, which runs as the directory's owner; never the daemon (see
    /// [`Paths::enter`]).
    pub fn ensure_dir(&self) -> io::Result<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
    }
}

/// A missing state directory gets a hint at what creates it.
fn not_entered(error: io::Error) -> io::Error {
    if error.kind() != io::ErrorKind::NotFound {
        return error;
    }
    let why = "it does not exist (lights init, lights import-ha or lights mode creates it)";
    io::Error::new(io::ErrorKind::NotFound, why)
}

/// `dir` must belong to `home`'s owner.
fn owned_like(dir: &Metadata, home: &Metadata) -> io::Result<()> {
    if dir.uid() == home.uid() {
        return Ok(());
    }
    let why = format!(
        "it belongs to uid {}, not to uid {} (the owner of $HOME)",
        dir.uid(),
        home.uid()
    );
    Err(io::Error::new(io::ErrorKind::PermissionDenied, why))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lights_home_wins() {
        let paths = Paths::resolve(Some("/tmp/x".into()), Some("/Users/a".into())).unwrap();
        assert_eq!(paths.socket(), PathBuf::from("/tmp/x/control.sock"));
    }

    #[test]
    fn defaults_to_application_support() {
        let paths = Paths::resolve(Some("".into()), Some("/Users/a".into())).unwrap();
        assert_eq!(
            paths.hap(),
            PathBuf::from("/Users/a/Library/Application Support/lights/hap.json")
        );
        assert!(Paths::resolve(None, None).is_err());
    }

    #[test]
    fn the_state_directory_must_be_the_home_owners() {
        let dir = std::env::temp_dir().join(format!("lights-paths-owner-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mine = fs::metadata(&dir).unwrap();
        assert!(owned_like(&mine, &mine).is_ok());
        // The test does not run as root, and root owns `/`.
        let roots = fs::metadata("/").unwrap();
        let error = owned_like(&roots, &mine).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_state_directory_says_what_creates_it() {
        let missing = not_entered(io::Error::from(io::ErrorKind::NotFound));
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert!(missing.to_string().contains("lights init"), "{missing}");
        let other = not_entered(io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(other.kind(), io::ErrorKind::PermissionDenied);
    }
}
