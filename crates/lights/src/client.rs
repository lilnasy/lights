//! The CLI's side of the control socket: one request line out, one response
//! line back. Transport failures become [`Response::Error`] so `--json`
//! output is always a response object.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use lights_core::control::{Request, Response};

/// Doctor probes the network, so allow it a few seconds.
const TIMEOUT: Duration = Duration::from_secs(15);

/// Why no response came back.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// Nothing is listening on the socket.
    NotRunning(String),
    /// Something else went wrong.
    Failed(String),
}

impl Failure {
    /// One line for a human or an agent.
    pub fn message(self) -> String {
        match self {
            Self::NotRunning(message) | Self::Failed(message) => message,
        }
    }
}

/// Ask the daemon listening on `socket`; failures become error responses.
pub fn ask(socket: &Path, request: &Request) -> Response {
    try_ask(socket, request).unwrap_or_else(|failure| Response::Error {
        message: failure.message(),
    })
}

/// Ask the daemon listening on `socket`.
pub fn try_ask(socket: &Path, request: &Request) -> Result<Response, Failure> {
    let stream = UnixStream::connect(socket).map_err(|e| unreachable(socket, &e))?;
    let mut line = serde_json::to_string(request).map_err(|e| Failure::Failed(e.to_string()))?;
    line.push('\n');
    let reply =
        send(&stream, &line).map_err(|e| Failure::Failed(format!("control socket: {e}")))?;
    serde_json::from_str(&reply)
        .map_err(|e| Failure::Failed(format!("unreadable reply from the daemon: {e}")))
}

/// No socket file, or a stale one nobody listens on, means no daemon.
fn unreachable(socket: &Path, error: &io::Error) -> Failure {
    let message = format!(
        "cannot reach the daemon at {} ({error}); is local.lights running?",
        socket.display()
    );
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => Failure::NotRunning(message),
        _ => Failure::Failed(message),
    }
}

/// Write one line, read one line back.
fn send(stream: &UnixStream, line: &str) -> io::Result<String> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    let mut writer = stream;
    writer.write_all(line.as_bytes())?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_socket_means_no_daemon() {
        let socket = Path::new("/nonexistent/lights/control.sock");
        let failure = try_ask(socket, &Request::Status).unwrap_err();
        assert!(matches!(failure, Failure::NotRunning(_)), "{failure:?}");
        let Response::Error { message } = ask(socket, &Request::Status) else {
            panic!("expected an error response");
        };
        assert!(message.contains("/nonexistent/lights/control.sock"));
    }
}
