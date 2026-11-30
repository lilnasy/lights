//! The daemon's side of the control socket: one JSON [`Request`] line in,
//! one JSON [`Response`] line out, then the connection closes.

use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use lights_core::control::{ChangeSpec, Check, Request, Response};
use lights_core::home::{Home, LightId};
use lights_core::hub::{Hub, HubError};
use lights_domain::Change;
use lights_hap_server::{Stats, Txt};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Notify, watch};

use crate::change;
use crate::doctor::{self, Health, Inputs};
use crate::instance::Privileges;
use crate::log;
use crate::mode::{Chosen, Mode};
use crate::ownership;

/// Longest request line accepted; real ones are under 200 bytes.
const MAX_REQUEST: u64 = 4096;
/// A client that sends nothing for this long is dropped.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// What requests are answered from.
pub struct Context {
    /// Who the daemon runs as and who owns its files.
    pub privileges: Privileges,
    /// The mode the daemon runs in.
    pub mode: Chosen,
    /// Light state; `None` when `home.json` is unusable (the daemon then
    /// runs as standby and doctor's `home` check says why).
    pub hub: Option<Arc<Hub>>,
    /// Subsystem states.
    pub health: watch::Receiver<Health>,
    /// HAP server counters.
    pub stats: watch::Receiver<Stats>,
    /// The TXT record the server publishes.
    pub txt: watch::Receiver<Txt>,
    /// Signalled after a restart request has been answered.
    pub restart: Notify,
}

/// Listen on `path` (mode 0600) and answer requests one at a time.
pub async fn serve(path: &Path, context: &Context) -> io::Result<()> {
    let (listener, _bound) = bind(path, context.privileges)?;
    log::event("control", format!("listening on {}", path.display()));
    loop {
        let (stream, _) = listener.accept().await?;
        if let Err(e) = answer(stream, context).await {
            log::event("control", format!("request failed: {e}"));
        }
    }
}

/// A socket file this process bound. Removed when the server stops (the
/// daemon exiting drops it), so the CLI sees "not running" afterwards; a
/// process that never bound the socket never removes it.
struct Bound<'a>(&'a Path);

impl Drop for Bound<'_> {
    fn drop(&mut self) {
        // Nothing useful to do if it is already gone.
        let _ = fs::remove_file(self.0);
    }
}

/// Bind `path` for `privileges.owner` so that only that user and root can
/// connect (connecting needs write permission on the socket).
///
/// As the user, set mode 0600. As root, never change a mode by path in the
/// user's directory: `chmod` follows a symlink swapped in after `bind`, and
/// std has no `lchmod`. The creation mode (launchd's umask) must already
/// deny group and others write; the bind is refused if it does not.
fn bind(path: &Path, privileges: Privileges) -> io::Result<(UnixListener, Bound<'_>)> {
    remove_stale(path)?;
    let listener = UnixListener::bind(path)?;
    let bound = Bound(path);
    if privileges.root {
        refuse_shared(path)?;
    } else {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    ownership::hand_over(path, privileges.owner)?;
    Ok((listener, bound))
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

async fn answer(stream: UnixStream, context: &Context) -> io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut line = String::new();
    let mut reader = BufReader::new(reader.take(MAX_REQUEST));
    tokio::time::timeout(READ_TIMEOUT, reader.read_line(&mut line))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no request line in time"))??;
    let (response, restart) = respond(&line, context);
    let mut reply = serde_json::to_vec(&response)?;
    reply.push(b'\n');
    writer.write_all(&reply).await?;
    writer.shutdown().await?;
    if restart {
        context.restart.notify_one();
    }
    Ok(())
}

/// The response to one request line, and whether the daemon should now exit.
fn respond(line: &str, context: &Context) -> (Response, bool) {
    let request = match serde_json::from_str::<Request>(line.trim()) {
        Ok(request) => request,
        Err(e) => return (error(format!("bad request: {e}")), false),
    };
    log::event(
        "control",
        serde_json::to_string(&request).unwrap_or_default(),
    );
    match request {
        Request::Status => (status(context, None), false),
        Request::Set { light, change } => (set(context, &light, &change), false),
        Request::Doctor => (
            Response::Doctor {
                checks: checks(context),
            },
            false,
        ),
        Request::Restart => (Response::Done, true),
    }
}

/// Every light, or only `only`, with the daemon's mode.
fn status(context: &Context, only: Option<&str>) -> Response {
    let Some(hub) = &context.hub else {
        return no_home(context);
    };
    Response::Status {
        mode: Some(context.mode.mode.name().to_owned()),
        lights: hub
            .reports()
            .into_iter()
            .filter(|report| only.is_none_or(|slug| report.light == slug))
            .collect(),
    }
}

/// Without a home there are no lights: say why instead.
fn no_home(context: &Context) -> Response {
    let why = context.health.borrow().home.detail.clone();
    error(format!("no usable home.json: {why} (see lights doctor)"))
}

/// Validate and apply a change; answers with the light's new report.
fn set(context: &Context, slug: &str, spec: &ChangeSpec) -> Response {
    let Some(hub) = &context.hub else {
        return no_home(context);
    };
    let (light, change) = match validate(hub.home(), context.mode.mode, slug, spec) {
        Ok(valid) => valid,
        Err(message) => return error(message),
    };
    match hub.apply(&light, &change, None) {
        Ok(_) => status(context, Some(slug)),
        Err(HubError::Offline) => error(offline(hub, &light)),
        Err(HubError::Unknown) => error(format!("{slug} has no driver in this daemon")),
    }
}

/// A light of `home`, driven in `mode`, and a change within range.
fn validate(
    home: &Home,
    mode: Mode,
    slug: &str,
    spec: &ChangeSpec,
) -> Result<(LightId, Change), String> {
    let fixture = change::light(home, slug)?;
    if !mode.drives(fixture.hardware()) {
        return Err(format!(
            "{slug} is not driven in {mode} mode (see lights mode)"
        ));
    }
    Ok((fixture.id().clone(), change::validate(spec)?))
}

fn offline(hub: &Hub, light: &LightId) -> String {
    let note = hub
        .reports()
        .into_iter()
        .find(|report| report.light == light.as_str())
        .and_then(|report| report.note)
        .map(|note| format!(": {note}"))
        .unwrap_or_default();
    format!("{light} is offline{note}")
}

fn checks(context: &Context) -> Vec<Check> {
    let health = context.health.borrow().clone();
    let stats = context.stats.borrow().clone();
    let txt = context.txt.borrow().clone();
    let hub = context.hub.as_deref();
    let lights = hub.map(Hub::reports).unwrap_or_default();
    doctor::checks(&Inputs {
        mode: &context.mode,
        root: context.privileges.root,
        health: &health,
        stats: &stats,
        txt: &txt,
        home: hub.map(Hub::home),
        lights: &lights,
        now: SystemTime::now(),
    })
}

fn error(message: impl Into<String>) -> Response {
    Response::Error {
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::Probe;
    use crate::ownership::Owner;
    use tokio::sync::mpsc;

    fn context(mode: Mode) -> Context {
        let (notify, _) = mpsc::channel(1);
        Context {
            privileges: Privileges {
                root: false,
                owner: Owner { uid: 0, gid: 0 },
            },
            mode: Chosen {
                mode,
                problem: None,
            },
            hub: Some(Hub::new(crate::example::home(), Vec::new(), notify)),
            health: watch::channel(Health::default()).1,
            stats: watch::channel(Stats::default()).1,
            txt: watch::channel(Txt::new()).1,
            restart: Notify::new(),
        }
    }

    fn message(response: Response) -> String {
        match response {
            Response::Error { message } => message,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    const ON: ChangeSpec = ChangeSpec {
        on: Some(true),
        brightness: None,
        kelvin: None,
        hue: None,
        saturation: None,
    };

    #[test]
    fn set_validates_before_touching_the_hub() {
        let context = context(Mode::Bridge);
        let unknown = message(set(&context, "attic", &ON));
        assert_eq!(
            unknown,
            "unknown light attic; valid: reading-lamp, desk-lamp, hall-light"
        );
        let dark = ChangeSpec {
            brightness: Some(0),
            ..ChangeSpec::default()
        };
        assert!(message(set(&context, "desk-lamp", &dark)).starts_with("brightness"));
    }

    #[test]
    fn without_a_home_status_and_set_say_why() {
        let mut context = context(Mode::Standby);
        context.hub = None;
        let (health, receiver) = watch::channel(Health::default());
        health.send_modify(|health| health.home = Probe::down("home.json: no lights"));
        context.health = receiver;
        let why = "no usable home.json: home.json: no lights (see lights doctor)";
        assert_eq!(message(status(&context, None)), why);
        assert_eq!(message(set(&context, "desk-lamp", &ON)), why);
        let Response::Doctor { checks } = respond(r#"{"request":"doctor"}"#, &context).0 else {
            panic!("expected doctor");
        };
        assert!(checks.iter().any(|check| check.name == "home" && !check.ok));
    }

    #[test]
    fn set_refuses_lights_the_mode_does_not_drive() {
        let drivers = context(Mode::Drivers);
        assert_eq!(
            message(set(&drivers, "hall-light", &ON)),
            "hall-light is not driven in drivers mode (see lights mode)"
        );
        let standby = context(Mode::Standby);
        assert!(message(set(&standby, "desk-lamp", &ON)).contains("standby mode"));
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
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("lights-sock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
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

    #[test]
    fn requests_are_parsed_and_restart_is_flagged() {
        let context = context(Mode::Drivers);
        let (response, restart) = respond("{\"request\":\"restart\"}\n", &context);
        assert_eq!((response, restart), (Response::Done, true));
        let (response, restart) = respond("{\"request\":\"status\"}", &context);
        let Response::Status { mode, .. } = response else {
            panic!("expected status, got {response:?}");
        };
        assert_eq!(mode.as_deref(), Some("drivers"));
        assert!(!restart);
        assert!(message(respond("hello", &context).0).starts_with("bad request"));
    }
}
