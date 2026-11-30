//! Carry out a parsed command: print to stdout, errors to stderr, and pick
//! the exit code (0 ok, 1 error, 2 usage).

use std::io::{self, Write};
use std::net::{IpAddr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

use lights_core::control::{Request, Response};
use lights_core::home::CATEGORY;
use lights_hap_pairing::Store;

use crate::cli::{self, Command, Invocation};
use crate::paths::Paths;
use crate::{client, daemon, import, render};

mod init;
mod lights;
mod mode;

/// WiZ bulbs answer `getPilot` on this UDP port.
const WIZ_PORT: u16 = 38899;
/// A bulb that has not answered by now is not going to.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Exit code for a usage error.
const USAGE: u8 = 2;

/// Run `invocation` and return the process exit code.
pub fn run(invocation: Invocation) -> ExitCode {
    let Invocation { command, json } = invocation;
    // Help works even without a home directory.
    if command == Command::Help {
        return help(Paths::from_env());
    }
    match Paths::from_env() {
        Ok(paths) => dispatch(command, &paths, json),
        Err(message) => fail(json, message),
    }
}

/// `lights help`, listing the home's lights if they can be found.
fn help(paths: Result<Paths, String>) -> ExitCode {
    let known = paths.and_then(|paths| lights::known(&paths));
    print(&cli::help(&lights::listing(known)))
}

fn dispatch(command: Command, paths: &Paths, json: bool) -> ExitCode {
    match command {
        Command::Help => help(Ok(paths.clone())),
        Command::Serve => daemon::main(paths),
        Command::Daemon(request) => ask(paths, &request, json),
        Command::PairingCode => pairing_code(paths, json),
        Command::WizProbe(ip) => wiz_probe(ip, json),
        Command::ImportHa {
            homekit_state,
            config_entries,
            force,
        } => {
            let sources = import::Sources {
                homekit_state: &homekit_state,
                config_entries: &config_entries,
            };
            import_ha(sources, paths, force, json)
        }
        Command::Mode(wanted) => mode::run(paths, wanted, json),
        Command::Init { force } => init::run(paths, force, json),
    }
}

/// Report a usage error and exit 2.
pub fn usage_error(message: &str) -> ExitCode {
    write_line(
        &mut io::stderr(),
        &format!("error: {message}\nrun `lights help` for usage"),
    );
    ExitCode::from(USAGE)
}

fn ask(paths: &Paths, request: &Request, json: bool) -> ExitCode {
    if let Request::Set { light, .. } = request
        && let Some(message) = lights::unknown(lights::known(paths), light)
    {
        return usage_error(&message);
    }
    let response = client::ask(&paths.socket(), request);
    let rendered = render::response(&response);
    if json {
        write_line(
            &mut io::stdout(),
            &serde_json::to_string(&response).unwrap_or_default(),
        );
    } else if matches!(response, Response::Error { .. }) {
        write_line(&mut io::stderr(), &rendered.text);
    } else {
        write_line(&mut io::stdout(), &rendered.text);
    }
    exit(rendered.failed)
}

fn pairing_code(paths: &Paths, json: bool) -> ExitCode {
    let path = paths.hap();
    match Store::load(&path) {
        Ok(store) => print(&pairing_text(&store, json)),
        Err(e) => fail(json, format!("cannot read {}: {e}", path.display())),
    }
}

/// The setup code and QR payload; pair-setup only works while unpaired.
fn pairing_text(store: &Store, json: bool) -> String {
    let identity = &store.identity;
    let uri = identity.setup_uri(CATEGORY);
    if json {
        return serde_json::json!({
            "setup_code": identity.setup_code,
            "setup_uri": uri,
            "device_id": identity.device_id,
            "pairings": store.pairings.len(),
        })
        .to_string();
    }
    let paired = match store.pairings.len() {
        0 => "no: Apple Home can add the bridge with this code".to_owned(),
        n => format!("yes, {n} controller(s): pair-setup is refused while paired"),
    };
    format!(
        "setup code  {}\nsetup uri   {uri}\nbridge id   {}\npaired      {paired}",
        identity.setup_code, identity.device_id
    )
}

fn wiz_probe(ip: IpAddr, json: bool) -> ExitCode {
    let runtime = match daemon::runtime() {
        Ok(runtime) => runtime,
        Err(e) => return fail(json, format!("cannot start the async runtime: {e}")),
    };
    let bulb = SocketAddr::new(ip, WIZ_PORT);
    // The timer must be created inside the runtime.
    let reply = runtime
        .block_on(async { tokio::time::timeout(PROBE_TIMEOUT, lights_wiz::get_pilot(bulb)).await });
    match reply {
        Ok(Ok(pilot)) => print(&render::pilot(&pilot, json)),
        Ok(Err(e)) => fail(json, format!("{bulb} did not answer getPilot: {e}")),
        Err(_) => fail(
            json,
            format!("{bulb} did not answer within {}s", PROBE_TIMEOUT.as_secs()),
        ),
    }
}

/// The summary is text even under `--json`; only an error is a response object.
fn import_ha(sources: import::Sources<'_>, paths: &Paths, force: bool, json: bool) -> ExitCode {
    match import::run(sources, paths, force) {
        Ok(summary) => print(&summary),
        Err(message) => fail(json, message),
    }
}

/// Print an error (as a response object under `--json`) and exit 1.
fn fail(json: bool, message: String) -> ExitCode {
    if json {
        let error = Response::Error { message };
        write_line(
            &mut io::stdout(),
            &serde_json::to_string(&error).unwrap_or_default(),
        );
    } else {
        write_line(&mut io::stderr(), &format!("error: {message}"));
    }
    ExitCode::FAILURE
}

fn print(text: &str) -> ExitCode {
    write_line(&mut io::stdout(), text);
    ExitCode::SUCCESS
}

fn exit(failed: bool) -> ExitCode {
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// A closed stdout (e.g. `| head`) is not worth a panic or an error.
fn write_line(stream: &mut impl Write, text: &str) {
    let _ = writeln!(stream, "{text}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use lights_hap_pairing::{Identity, Pairing};

    fn store(pairings: Vec<Pairing>) -> Store {
        Store {
            identity: Identity::from_seed(
                "AA:BB:CC:DD:EE:FF".into(),
                [3; 32],
                "123-45-678".into(),
                "AB12".into(),
            ),
            pairings,
            config_number: 1,
            config_hash: String::new(),
        }
    }

    #[test]
    fn pairing_text_shows_code_and_paired_state() {
        let text = pairing_text(&store(Vec::new()), false);
        assert!(
            text.starts_with("setup code  123-45-678\nsetup uri   "),
            "{text}"
        );
        assert!(text.ends_with("paired      no: Apple Home can add the bridge with this code"));
        let paired = store(vec![Pairing {
            id: "X".into(),
            public_key: [0; 32],
            admin: true,
        }]);
        let json: serde_json::Value = serde_json::from_str(&pairing_text(&paired, true)).unwrap();
        assert_eq!(json["setup_code"], "123-45-678");
        assert_eq!(json["pairings"], 1);
    }
}
