//! `lights mode [standby|drivers|bridge]`: show the mode file, or write it
//! and restart a running daemon into the new mode.

use std::process::ExitCode;

use lights_core::control::{Request, Response};

use super::{fail, print};
use crate::client::{self, Failure};
use crate::mode::{self, Chosen, Mode};
use crate::paths::Paths;

/// Show the mode, or switch to `wanted`.
pub fn run(paths: &Paths, wanted: Option<Mode>, json: bool) -> ExitCode {
    match wanted {
        None => show(paths, json),
        Some(mode) => match switch(paths, mode) {
            Ok(daemon) => print(&switched(mode, daemon, json)),
            Err(message) => fail(json, message),
        },
    }
}

/// The mode the daemon uses at its next start. An unusable file is an
/// error: the daemon would fall back to standby.
fn show(paths: &Paths, json: bool) -> ExitCode {
    match mode::load(&paths.mode()) {
        Chosen {
            mode,
            problem: None,
        } => print(&shown(mode, json)),
        Chosen {
            problem: Some(problem),
            ..
        } => fail(json, format!("{problem}; the daemon falls back to standby")),
    }
}

fn shown(mode: Mode, json: bool) -> String {
    if json {
        serde_json::json!({ "mode": mode.name() }).to_string()
    } else {
        format!("mode: {mode}")
    }
}

/// What happened to the daemon after the mode file was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Daemon {
    /// It answered and is exiting; launchd starts it in the new mode.
    Restarting,
    /// None is running; the mode applies at its next start.
    NotRunning,
}

/// Write the mode file, then ask a running daemon to restart.
fn switch(paths: &Paths, mode: Mode) -> Result<Daemon, String> {
    let path = paths.mode();
    paths
        .ensure_dir()
        .and_then(|()| mode::save(&path, mode))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    match client::try_ask(&paths.socket(), &Request::Restart) {
        Ok(Response::Done) => Ok(Daemon::Restarting),
        Err(Failure::NotRunning(_)) => Ok(Daemon::NotRunning),
        Ok(Response::Error { message }) | Err(Failure::Failed(message)) => Err(format!(
            "mode {mode} written, but the daemon did not restart: {message}"
        )),
        Ok(other) => Err(format!(
            "mode {mode} written, but the daemon answered {other:?} to restart"
        )),
    }
}

fn switched(mode: Mode, daemon: Daemon, json: bool) -> String {
    let (state, text) = match daemon {
        Daemon::Restarting => (
            "restarting",
            "the daemon is restarting into it (launchd starts it again)",
        ),
        Daemon::NotRunning => (
            "not running",
            "no daemon is running; it applies at next start",
        ),
    };
    if json {
        serde_json::json!({ "mode": mode.name(), "daemon": state }).to_string()
    } else {
        format!("mode {mode} written; {text}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A fresh state directory that does not exist yet.
    fn fresh_home(name: &str) -> Paths {
        let dir = std::env::temp_dir().join(format!("lights-mode-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Paths::resolve(Some(dir.into()), None).unwrap()
    }

    #[test]
    fn switching_without_a_daemon_writes_the_file() {
        let paths = fresh_home("switch");
        assert_eq!(switch(&paths, Mode::Drivers), Ok(Daemon::NotRunning));
        assert_eq!(fs::read_to_string(paths.mode()).unwrap(), "drivers\n");
        assert_eq!(mode::load(&paths.mode()).mode, Mode::Drivers);
        let text = switched(Mode::Drivers, Daemon::NotRunning, false);
        assert_eq!(
            text,
            "mode drivers written; no daemon is running; it applies at next start"
        );
        let _ = fs::remove_dir_all(paths.dir());
    }

    #[test]
    fn switching_keeps_the_file_private() {
        use std::os::unix::fs::PermissionsExt;
        let paths = fresh_home("private");
        switch(&paths, Mode::Standby).unwrap();
        let mode = fs::metadata(paths.mode()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = fs::remove_dir_all(paths.dir());
    }

    #[test]
    fn json_shapes() {
        let parse = |text: String| serde_json::from_str::<serde_json::Value>(&text).unwrap();
        assert_eq!(
            parse(shown(Mode::Bridge, true)),
            serde_json::json!({"mode": "bridge"})
        );
        assert_eq!(
            parse(switched(Mode::Bridge, Daemon::Restarting, true)),
            serde_json::json!({"mode": "bridge", "daemon": "restarting"})
        );
    }
}
