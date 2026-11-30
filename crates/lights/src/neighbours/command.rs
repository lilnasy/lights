//! This Mac's neighbour table through `/usr/sbin/arp`: absolute path, no
//! shell, an empty environment, and arguments built only from validated
//! types. Each run is killed after [`TIMEOUT`].

use std::io;
use std::net::Ipv4Addr;
use std::process::{Output, Stdio};
use std::time::Duration;

use lights_domain::Mac;
use tokio::process::Command;

use super::Table;
use super::arp::{self, Entry};

/// Where macOS keeps `arp`. Never looked up in `PATH`.
const PROGRAM: &str = "/usr/sbin/arp";

/// Longest one `arp` run may take; it answers from the kernel at once.
const TIMEOUT: Duration = Duration::from_secs(5);

/// This Mac's real table. Reading it needs nothing; changing it needs root.
pub struct Arp;

impl Table for Arp {
    /// `arp -n` exits 1 when there is no entry, so its exit status says
    /// nothing: only its output is read.
    async fn entry(&self, ip: Ipv4Addr) -> io::Result<Entry> {
        let output = run(&["-n", &ip.to_string()]).await?;
        let text = String::from_utf8_lossy(&output.stdout);
        arp::parse(&text, ip).ok_or_else(|| {
            let why = format!("unrecognised arp -n output: {:?}", text.trim());
            io::Error::new(io::ErrorKind::InvalidData, why)
        })
    }

    /// Delete first, ignoring failure (there may be nothing to delete),
    /// then set a `temp` entry: it expires like a learned one, so a bulb
    /// that later answers for itself takes over again.
    async fn install(&self, ip: Ipv4Addr, mac: Mac) -> io::Result<()> {
        let ip = ip.to_string();
        let _ = run(&["-d", &ip]).await;
        let set = ["-s", &ip, &mac.to_string(), "temp"];
        succeeded(&set, run(&set).await?)
    }
}

/// `arp <args>` to completion, or an error after [`TIMEOUT`].
async fn run(args: &[&str]) -> io::Result<Output> {
    let mut command = Command::new(PROGRAM);
    command
        .args(args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    tokio::time::timeout(TIMEOUT, command.output())
        .await
        .map_err(|_| {
            let why = format!("arp {} took over {}s", args.join(" "), TIMEOUT.as_secs());
            io::Error::new(io::ErrorKind::TimedOut, why)
        })?
}

/// `Ok` when `arp <args>` exited 0, else what it said on stderr.
fn succeeded(args: &[&str], output: Output) -> io::Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!(
        "arp {} failed ({}): {}",
        args.join(" "),
        output.status,
        said.trim()
    )))
}
