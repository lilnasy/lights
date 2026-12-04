//! `lights`: the daemon (`lights serve`) and the agent-facing CLI.
//!
//! - [`cli`] parses arguments; [`commands`] carries them out.
//! - [`daemon`] wires the drivers, hub, HomeKit server, Bonjour and the
//!   [`control_server`] together; [`client`] is the CLI's end of that socket.
//! - [`import`] carries the bridge identity over from Home Assistant.

mod bridge;
mod change;
mod cli;
mod client;
mod commands;
mod control_server;
mod control_socket;
mod daemon;
mod doctor;
mod events;
#[cfg(test)]
mod example;
mod files;
mod hex;
mod import;
mod instance;
mod log;
mod mode;
mod neighbours;
mod ownership;
mod paths;
mod render;
mod secrets;
mod supervise;
mod wiring;

use std::ffi::OsString;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Result<Vec<String>, OsString> = std::env::args_os()
        .skip(1)
        .map(OsString::into_string)
        .collect();
    let parsed = args
        .map_err(|_| cli::Usage("arguments must be UTF-8".into()))
        .and_then(|args| cli::parse(&args));
    match parsed {
        Ok(invocation) => commands::run(invocation),
        Err(cli::Usage(message)) => commands::usage_error(&message),
    }
}
