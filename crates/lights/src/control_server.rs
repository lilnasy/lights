//! The daemon's side of the control socket: one JSON [`Request`] line in,
//! one JSON [`Response`] line out, then the connection closes.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use lights_core::control::{ChangeSpec, Check, Request, Response};
use lights_core::home::{Home, LightId};
use lights_core::hub::{Hub, HubError};
use lights_domain::Change;
use lights_hap_server::{Stats, Txt};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{Notify, watch};

use crate::change;
use crate::control_socket;
use crate::doctor::{self, Health, Inputs};
use crate::instance::Privileges;
use crate::log;
use crate::mode::{Chosen, Mode};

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

/// Listen on `path`, where only the state directory's owner and root can
/// connect, and answer requests one at a time.
pub async fn serve(path: &Path, context: &Context) -> io::Result<()> {
    let (listener, _bound) = control_socket::bind(path, context.privileges)?;
    log::event("control", format!("listening on {}", path.display()));
    loop {
        let (stream, _) = listener.accept().await?;
        if let Err(e) = answer(stream, context).await {
            log::event("control", format!("request failed: {e}"));
        }
    }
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
