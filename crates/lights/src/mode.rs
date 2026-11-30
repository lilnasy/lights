//! How much of the daemon runs, from `$LIGHTS_HOME/mode`.
//!
//! macOS Local Network privacy lets only the LaunchDaemon reach the bulbs,
//! so the daemon must be testable on the LAN before it takes HomeKit over
//! from Home Assistant:
//!
//! - `standby`: only the control socket.
//! - `drivers`: plus the hub and the WiZ driver. No Tuya driver (Home
//!   Assistant still holds the bulb's single connection), no HomeKit.
//! - `bridge`: everything.
//!
//! With no mode file the daemon is in `standby`: failing safe, it never takes
//! HomeKit over until told to: the cutover is `lights mode bridge`.

use std::fmt;
use std::io;
use std::path::Path;

use lights_core::home::Hardware;

use crate::files;

/// The daemon's mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Only the control socket.
    Standby,
    /// Hub and WiZ driver, no Tuya, no HomeKit.
    Drivers,
    /// Everything.
    Bridge,
}

impl Mode {
    /// Every mode, from least to most.
    pub const ALL: [Self; 3] = [Self::Standby, Self::Drivers, Self::Bridge];

    /// As written in the mode file and on the command line.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Standby => "standby",
            Self::Drivers => "drivers",
            Self::Bridge => "bridge",
        }
    }

    /// Parse a [`name`](Self::name), ignoring surrounding whitespace.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        Self::ALL.into_iter().find(|mode| mode.name() == text)
    }

    /// Every mode name, for messages.
    pub fn names() -> String {
        Self::ALL.map(Self::name).join(", ")
    }

    /// The hub follows driver observations.
    pub fn runs_hub(self) -> bool {
        self != Self::Standby
    }

    /// The WiZ driver runs.
    pub fn drives_wiz(self) -> bool {
        self != Self::Standby
    }

    /// The Tuya driver runs.
    pub fn drives_tuya(self) -> bool {
        self == Self::Bridge
    }

    /// The HAP server and Bonjour run.
    pub fn serves_homekit(self) -> bool {
        self == Self::Bridge
    }

    /// Some driver controls a light with this `hardware` in this mode.
    pub fn drives(self, hardware: &Hardware) -> bool {
        match hardware {
            Hardware::Wiz { .. } => self.drives_wiz(),
            Hardware::Tuya { .. } => self.drives_tuya(),
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The mode the daemon chose, and why it is not the file's, if it is not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chosen {
    /// The mode in effect.
    pub mode: Mode,
    /// Set when the file could not be read or named no mode.
    pub problem: Option<String>,
}

impl Chosen {
    /// What runs without a usable `home.json`: standby, saying why when the
    /// file asked for more.
    pub fn without_home(self) -> Self {
        if self.mode == Mode::Standby {
            return self;
        }
        let why = format!(
            "{} mode needs a usable home.json; running as standby (see the home check)",
            self.mode
        );
        Self {
            mode: Mode::Standby,
            problem: Some(why),
        }
    }
}

/// The mode in `path`. A missing file means `standby`; so does a file that
/// cannot be read or names no mode, with the reason.
pub fn load(path: &Path) -> Chosen {
    choose(std::fs::read_to_string(path), path)
}

fn choose(contents: io::Result<String>, path: &Path) -> Chosen {
    let problem = match contents {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return chosen(Mode::Standby),
        Err(e) => format!("cannot read {}: {e}", path.display()),
        Ok(text) => match Mode::parse(&text) {
            Some(mode) => return chosen(mode),
            None => format!(
                "{} names no mode (want one of {})",
                path.display(),
                Mode::names()
            ),
        },
    };
    Chosen {
        mode: Mode::Standby,
        problem: Some(problem),
    }
}

fn chosen(mode: Mode) -> Chosen {
    Chosen {
        mode,
        problem: None,
    }
}

/// Write `mode` to `path` atomically, mode 0600.
pub fn save(path: &Path, mode: Mode) -> io::Result<()> {
    files::write_private(path, format!("{mode}\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lights_domain::Mac;

    fn from(contents: io::Result<String>) -> Chosen {
        choose(contents, Path::new("/x/mode"))
    }

    #[test]
    fn missing_file_means_standby() {
        let missing = io::Error::from(io::ErrorKind::NotFound);
        assert_eq!(from(Err(missing)), chosen(Mode::Standby));
    }

    #[test]
    fn names_parse_with_whitespace() {
        assert_eq!(from(Ok("drivers\n".into())), chosen(Mode::Drivers));
        assert_eq!(from(Ok(" standby ".into())), chosen(Mode::Standby));
        for mode in Mode::ALL {
            assert_eq!(Mode::parse(mode.name()), Some(mode));
        }
    }

    #[test]
    fn unknown_or_unreadable_falls_back_to_standby() {
        let unknown = from(Ok("everything".into()));
        assert_eq!(unknown.mode, Mode::Standby);
        assert!(unknown.problem.unwrap().contains("names no mode"));
        let denied = from(Err(io::Error::from(io::ErrorKind::PermissionDenied)));
        assert_eq!(denied.mode, Mode::Standby);
        assert!(denied.problem.unwrap().starts_with("cannot read /x/mode"));
    }

    #[test]
    fn what_each_mode_drives() {
        let mac = Mac::from_bytes([2, 0, 0, 0, 0, 1]);
        let wiz = Hardware::Wiz { mac };
        let tuya = Hardware::Tuya {
            device_id: "example0device".into(),
            mac,
        };
        assert!(!Mode::Standby.drives(&wiz));
        assert!(Mode::Drivers.drives(&wiz));
        assert!(!Mode::Drivers.drives(&tuya));
        assert!(Mode::Bridge.drives(&tuya));
        assert!(!Mode::Drivers.serves_homekit() && Mode::Bridge.serves_homekit());
    }

    #[test]
    fn no_home_means_standby() {
        let bridge = chosen(Mode::Bridge).without_home();
        assert_eq!(bridge.mode, Mode::Standby);
        assert!(
            bridge
                .problem
                .unwrap()
                .starts_with("bridge mode needs a usable home.json")
        );
        assert_eq!(chosen(Mode::Standby).without_home(), chosen(Mode::Standby));
    }
}
