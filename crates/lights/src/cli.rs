//! Command-line parsing: arguments → [`Invocation`], or a usage error (exit 2).

use std::net::IpAddr;
use std::path::PathBuf;
use std::str::FromStr;

use lights_core::control::{ChangeSpec, Request};
use lights_core::home::LightId;

use crate::change;
use crate::mode::Mode;

/// What the user asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Print usage.
    Help,
    /// Run the daemon.
    Serve,
    /// Send one request to the daemon and print its response.
    Daemon(Request),
    /// Print the HomeKit setup code and QR payload.
    PairingCode,
    /// Ask one WiZ bulb for its state directly.
    WizProbe(IpAddr),
    /// Build `hap.json` and `secrets.json` from Home Assistant's files.
    ImportHa {
        /// A copy of the HomeKit integration's state file.
        homekit_state: PathBuf,
        /// A copy of `.storage/core.config_entries`.
        config_entries: PathBuf,
        /// Overwrite existing state.
        force: bool,
    },
    /// Print the daemon's mode, or write a new one and restart the daemon.
    Mode(Option<Mode>),
    /// Create a fresh bridge identity in `hap.json` (nothing to import).
    Init {
        /// Replace an existing identity.
        force: bool,
    },
}

/// A parsed command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    /// The command.
    pub command: Command,
    /// Print raw JSON instead of text.
    pub json: bool,
}

/// A usage error, printed with a pointer to `lights help`; exit code 2.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Usage(pub String);

fn usage(message: impl Into<String>) -> Usage {
    Usage(message.into())
}

/// `lights help`, listing `lights` (the home's slugs, or why they are unknown).
pub fn help(lights: &str) -> String {
    format!(
        "lights: the HomeKit bridge for the home's lights, and its control CLI.

usage:
  lights status                 every light: power, brightness, colour, address
  lights set <light> [on|off] [<n>%] [<k>K] [hue=<deg>] [sat=<pct>]
                                change one light, e.g. lights set reading-lamp on 40% 2700K
  lights doctor                 health checks (exit 1 if any fails)
  lights restart                the daemon exits; launchd starts it again
  lights mode [standby|drivers|bridge]
                                print the daemon's mode, or set it and restart the daemon:
                                standby = control socket only; drivers = plus hub and WiZ
                                (no Tuya, no HomeKit); bridge = everything.
                                No mode set means standby
  lights init [--force]         create a fresh bridge identity (hap.json) and print its
                                setup code, when there is nothing to import
  lights pairing-code           HomeKit setup code and QR payload (reads hap.json)
  lights wiz-probe <ip>         ask one WiZ bulb for its state, bypassing the daemon
  lights import-ha --homekit-state <file> --config-entries <file> [--force]
                                build hap.json and secrets.json from copies of Home
                                Assistant's HomeKit state file and core.config_entries
                                (Tuya keys for the Tuya lights in home.json)
  lights serve                  run the daemon (launchd does this)
  lights help                   this text

options:
  --json   one JSON object on stdout: the daemon's response for status, set, doctor and
           restart; also pairing-code and wiz-probe; failures print an error response

lights:  {lights}
ranges:  brightness 1-100%, white 1000-10000K (clamped to the bulb), hue 0-359, sat 0-100
state:   $LIGHTS_HOME, else ~/Library/Application Support/lights (home.json, mode,
         hap.json, secrets.json)
exit:    0 ok, 1 error, 2 usage"
    )
}

/// Parse the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Invocation, Usage> {
    let split = split(args)?;
    let command = command(&split)?;
    options_apply(&split, &command)?;
    Ok(Invocation {
        command,
        json: split.json,
    })
}

/// `--force` and the file options belong to particular commands.
fn options_apply(split: &Split<'_>, command: &Command) -> Result<(), Usage> {
    let importing = matches!(command, Command::ImportHa { .. });
    if !split.files.is_empty() && !importing {
        return Err(usage(
            "--homekit-state and --config-entries only apply to import-ha",
        ));
    }
    if split.force && !importing && !matches!(command, Command::Init { .. }) {
        return Err(usage("--force only applies to import-ha and init"));
    }
    Ok(())
}

/// Options may appear anywhere; everything else is a word.
#[derive(Default)]
struct Split<'a> {
    words: Vec<&'a str>,
    json: bool,
    force: bool,
    /// `(option, file)` for options that name a file.
    files: Vec<(&'a str, &'a str)>,
}

/// Options followed by a file name.
const FILE_OPTIONS: [&str; 2] = ["--homekit-state", "--config-entries"];

fn split(args: &[String]) -> Result<Split<'_>, Usage> {
    let mut split = Split::default();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if FILE_OPTIONS.contains(&arg) {
            let file = args
                .next()
                .ok_or_else(|| usage(format!("{arg} needs a file")))?;
            split.files.push((arg, file));
        } else {
            split.take(arg)?;
        }
    }
    Ok(split)
}

impl<'a> Split<'a> {
    /// One flag or word.
    fn take(&mut self, arg: &'a str) -> Result<(), Usage> {
        match arg {
            "--json" => self.json = true,
            "--force" => self.force = true,
            "--help" | "-h" => self.words.insert(0, "help"),
            flag if flag.starts_with('-') => return Err(usage(format!("unknown option {flag}"))),
            word => self.words.push(word),
        }
        Ok(())
    }
}

fn command(split: &Split<'_>) -> Result<Command, Usage> {
    let Some((name, rest)) = split.words.split_first() else {
        return Ok(Command::Help);
    };
    match *name {
        "set" => set(rest),
        "mode" => mode(rest),
        "wiz-probe" => one_argument(name, rest)
            .and_then(|ip| {
                ip.parse()
                    .map_err(|_| usage(format!("not an IP address: {ip}")))
            })
            .map(Command::WizProbe),
        "import-ha" => import_ha(rest, split),
        _ => no_arguments(name, rest, split.force),
    }
}

/// `import-ha --homekit-state <file> --config-entries <file> [--force]`.
fn import_ha(rest: &[&str], split: &Split<'_>) -> Result<Command, Usage> {
    if let Some(extra) = rest.first() {
        return Err(usage(format!("import-ha takes options, not {extra}")));
    }
    let file = |option: &str| {
        let named = split.files.iter().rev().find(|(given, _)| *given == option);
        named
            .map(|(_, file)| PathBuf::from(file))
            .ok_or_else(|| usage(format!("import-ha needs {option} <file>")))
    };
    Ok(Command::ImportHa {
        homekit_state: file("--homekit-state")?,
        config_entries: file("--config-entries")?,
        force: split.force,
    })
}

/// `mode [standby|drivers|bridge]`.
fn mode(rest: &[&str]) -> Result<Command, Usage> {
    match rest {
        [] => Ok(Command::Mode(None)),
        [name] => Mode::parse(name)
            .map(|mode| Command::Mode(Some(mode)))
            .ok_or_else(|| usage(format!("unknown mode {name}; valid: {}", Mode::names()))),
        _ => Err(usage("mode takes at most one argument")),
    }
}

/// A command without arguments; `help` ignores any (`lights set --help`).
fn no_arguments(name: &str, rest: &[&str], force: bool) -> Result<Command, Usage> {
    let command = simple(name, force).ok_or_else(|| usage(format!("unknown command {name}")))?;
    match rest.first() {
        Some(extra) if command != Command::Help => {
            Err(usage(format!("{name} takes no arguments (got {extra})")))
        }
        _ => Ok(command),
    }
}

fn simple(name: &str, force: bool) -> Option<Command> {
    Some(match name {
        "help" => Command::Help,
        "serve" => Command::Serve,
        "status" => Command::Daemon(Request::Status),
        "doctor" => Command::Daemon(Request::Doctor),
        "restart" => Command::Daemon(Request::Restart),
        "pairing-code" => Command::PairingCode,
        "init" => Command::Init { force },
        _ => return None,
    })
}

fn one_argument<'a>(name: &str, rest: &[&'a str]) -> Result<&'a str, Usage> {
    match rest {
        [only] => Ok(only),
        _ => Err(usage(format!("{name} takes exactly one argument"))),
    }
}

/// `set <light> [on|off] [<n>%] [<k>K] [hue=<deg>] [sat=<pct>]`. Whether
/// the light exists is the home's business, checked before sending.
fn set(rest: &[&str]) -> Result<Command, Usage> {
    let (slug, settings) = rest
        .split_first()
        .ok_or_else(|| usage("set needs a light (see lights status)"))?;
    let light = LightId::new(slug).ok_or_else(|| {
        usage(format!(
            "{slug} is not a light name (lowercase letters, digits and dashes)"
        ))
    })?;
    let mut spec = ChangeSpec::default();
    for setting in settings {
        apply(&mut spec, setting)?;
    }
    change::validate(&spec).map_err(Usage)?;
    Ok(Command::Daemon(Request::Set {
        light: light.as_str().to_owned(),
        change: spec,
    }))
}

fn apply(spec: &mut ChangeSpec, setting: &str) -> Result<(), Usage> {
    match setting {
        "on" => once(&mut spec.on, true, setting),
        "off" => once(&mut spec.on, false, setting),
        _ => apply_number(spec, setting),
    }
}

fn apply_number(spec: &mut ChangeSpec, setting: &str) -> Result<(), Usage> {
    if let Some(hue) = setting.strip_prefix("hue=") {
        return once(&mut spec.hue, number(hue, setting)?, setting);
    }
    if let Some(sat) = setting.strip_prefix("sat=") {
        let sat = sat.strip_suffix('%').unwrap_or(sat);
        return once(&mut spec.saturation, number(sat, setting)?, setting);
    }
    if let Some(percent) = setting.strip_suffix('%') {
        return once(&mut spec.brightness, number(percent, setting)?, setting);
    }
    if let Some(kelvin) = setting.strip_suffix(['K', 'k']) {
        return once(&mut spec.kelvin, number(kelvin, setting)?, setting);
    }
    Err(usage(format!(
        "don't understand {setting}: use on, off, <n>%, <k>K, hue=<deg>, sat=<pct>"
    )))
}

fn number<T: FromStr>(digits: &str, setting: &str) -> Result<T, Usage> {
    digits
        .parse()
        .map_err(|_| usage(format!("{setting} is not a whole number in range")))
}

fn once<T>(slot: &mut Option<T>, value: T, setting: &str) -> Result<(), Usage> {
    if slot.is_some() {
        return Err(usage(format!("{setting} repeats a setting already given")));
    }
    *slot = Some(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_line(line: &str) -> Result<Invocation, Usage> {
        let args: Vec<String> = line.split_whitespace().map(String::from).collect();
        parse(&args)
    }

    fn command_of(line: &str) -> Command {
        parse_line(line).unwrap().command
    }

    #[test]
    fn plain_commands() {
        assert_eq!(command_of(""), Command::Help);
        assert_eq!(command_of("--help"), Command::Help);
        assert_eq!(command_of("serve"), Command::Serve);
        assert_eq!(command_of("status"), Command::Daemon(Request::Status));
        assert_eq!(command_of("restart"), Command::Daemon(Request::Restart));
        assert_eq!(command_of("pairing-code"), Command::PairingCode);
        assert!(parse_line("doctor --json").unwrap().json);
        assert!(!parse_line("doctor").unwrap().json);
    }

    #[test]
    fn set_reads_every_setting() {
        let expected = Request::Set {
            light: "desk-lamp".into(),
            change: ChangeSpec {
                on: Some(true),
                brightness: Some(40),
                kelvin: Some(2700),
                hue: Some(30),
                saturation: Some(50),
            },
        };
        let line = "set desk-lamp on 40% 2700K hue=30 sat=50%";
        assert_eq!(command_of(line), Command::Daemon(expected));
        let off = command_of("set --json hall-light off");
        let Command::Daemon(Request::Set { change, .. }) = off else {
            panic!("{off:?}");
        };
        assert_eq!(change.on, Some(false));
    }

    #[test]
    fn set_usage_errors() {
        let malformed = parse_line("set Desk_Lamp on").unwrap_err();
        assert!(malformed.0.contains("not a light name"), "{malformed:?}");
        for line in [
            "set",
            "set desk-lamp",
            "set desk-lamp 0%",
            "set desk-lamp 300%",
            "set desk-lamp hue=360",
            "set desk-lamp on off",
            "set desk-lamp bright",
            "set desk-lamp 50%x",
        ] {
            assert!(parse_line(line).is_err(), "{line}");
        }
    }

    #[test]
    fn other_usage_errors() {
        for line in [
            "frobnicate",
            "status now",
            "status --force",
            "status --verbose",
            "wiz-probe",
            "wiz-probe not-an-ip",
            "import-ha /tmp/ha",
            "import-ha --homekit-state",
            "import-ha --homekit-state a.state",
            "status --config-entries entries.json",
        ] {
            assert!(parse_line(line).is_err(), "{line}");
        }
    }

    #[test]
    fn init_takes_only_force() {
        assert_eq!(command_of("init"), Command::Init { force: false });
        assert_eq!(command_of("init --force"), Command::Init { force: true });
        assert!(parse_line("init now").is_err());
        assert!(parse_line("init --homekit-state a.state").is_err());
    }

    #[test]
    fn mode_reads_or_sets() {
        assert_eq!(command_of("mode"), Command::Mode(None));
        assert_eq!(
            command_of("mode drivers"),
            Command::Mode(Some(Mode::Drivers))
        );
        let unknown = parse_line("mode turbo").unwrap_err();
        assert!(
            unknown.0.contains("standby, drivers, bridge"),
            "{unknown:?}"
        );
        assert!(parse_line("mode bridge standby").is_err());
    }

    #[test]
    fn probe_and_import_arguments() {
        assert_eq!(
            command_of("wiz-probe 192.0.2.20"),
            Command::WizProbe([192, 0, 2, 20].into())
        );
        let line = "import-ha --config-entries ha/core.config_entries --force \
                    --homekit-state ha/homekit.state";
        assert_eq!(
            command_of(line),
            Command::ImportHa {
                homekit_state: "ha/homekit.state".into(),
                config_entries: "ha/core.config_entries".into(),
                force: true
            }
        );
    }
}
