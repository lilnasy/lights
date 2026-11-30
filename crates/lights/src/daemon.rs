//! `lights serve`: wire every subsystem together and run until SIGTERM,
//! SIGINT or a restart request, then exit 0 (launchd starts it again).
//!
//! The home comes from `home.json`. Without a usable one the daemon runs as
//! standby (control socket only), so `lights doctor` can say what is wrong
//! instead of launchd restarting a daemon that cannot start.
//!
//! Each subsystem runs under [`supervise`]: a failure is logged and retried
//! with backoff, never fatal. Everything runs on one thread; nothing here
//! needs more.

mod drivers;

use std::future::Future;
use std::io;
use std::process::ExitCode;
use std::sync::Arc;

use lights_core::home::Home;
use lights_core::hub::Hub;
use lights_hap_server::{Stats, Txt};
use tokio::runtime::Runtime;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Mutex, Notify, mpsc, watch};

use crate::bridge::{HomeKitSide, NOTIFICATION_BUFFER};
use crate::control_server::{self, Context};
use crate::doctor::{Health, Probe};
use crate::events;
use crate::instance::{self, Privileges};
use crate::log;
use crate::mode::{self, Chosen};
use crate::neighbours;
use crate::paths::Paths;
use crate::supervise::supervise;
use crate::wiring;
use drivers::Drivers;

/// A single-threaded runtime with I/O and timers.
pub fn runtime() -> io::Result<Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

/// Run the daemon until it is told to stop. Exits 1 at once if another
/// daemon already runs for the same state directory.
pub fn main(paths: &Paths) -> ExitCode {
    let paths = match paths.enter() {
        Ok(entered) => entered,
        Err(e) => {
            let dir = paths.shown().display();
            log::event(
                "daemon",
                format!("cannot use the state directory {dir}: {e}"),
            );
            return ExitCode::FAILURE;
        }
    };
    let paths = &paths;
    let instance = match instance::claim(paths) {
        Ok(instance) => instance,
        Err(message) => {
            log::event("daemon", message);
            return ExitCode::FAILURE;
        }
    };
    match runtime() {
        Ok(runtime) => {
            runtime.block_on(run(paths, instance.privileges));
            ExitCode::SUCCESS
        }
        Err(e) => {
            log::event("daemon", format!("cannot start the async runtime: {e}"));
            ExitCode::FAILURE
        }
    }
}

/// The senders the HomeKit side publishes through; doctor reads the other ends.
struct Senders {
    health: watch::Sender<Health>,
    txt: watch::Sender<Txt>,
    stats: watch::Sender<Stats>,
}

async fn run(paths: &Paths, privileges: Privileges) {
    let chosen = start(paths, privileges);
    let (health, health_rx) = watch::channel(Health::default());
    let (txt, txt_rx) = watch::channel(Txt::new());
    let (stats, stats_rx) = watch::channel(Stats::default());
    let home = load_home(paths, &health);
    let mut control = Context {
        privileges,
        mode: chosen,
        hub: None,
        health: health_rx,
        stats: stats_rx,
        txt: txt_rx,
        restart: Notify::new(),
    };
    let reason = match home {
        Some(home) => {
            let senders = Senders { health, txt, stats };
            with_home(paths, home, senders, &mut control).await
        }
        None => {
            control.mode = control.mode.without_home();
            log::event("daemon", format!("running as {}", control.mode.mode));
            control_only(paths, &control).await
        }
    };
    // Leaving `select!` dropped the control server, which removed its socket.
    log::event("daemon", format!("exiting: {reason}"));
}

/// Log the start (warning when not root) and pick the mode.
fn start(paths: &Paths, privileges: Privileges) -> Chosen {
    let version = env!("CARGO_PKG_VERSION");
    let dir = paths.shown().display();
    log::event(
        "daemon",
        format!("lights {version} starting; state in {dir}"),
    );
    if !privileges.root {
        log::event(
            "daemon",
            "not running as root: macOS Local Network privacy will drop LAN traffic",
        );
    }
    let chosen = mode::load(&paths.mode());
    if let Some(problem) = &chosen.problem {
        log::event("daemon", format!("{problem}; falling back to standby"));
    }
    log::event("daemon", format!("mode {}", chosen.mode));
    chosen
}

/// `home.json`, or `None` with the exact error logged and kept for doctor.
fn load_home(paths: &Paths, health: &watch::Sender<Health>) -> Option<Arc<Home>> {
    let path = paths.home();
    let (home, probe) = match Home::load(&path) {
        Ok(home) => {
            let detail = format!("{} lights from {}", home.lights().len(), path.display());
            (Some(Arc::new(home)), Probe::up(detail))
        }
        Err(e) => (None, Probe::down(e.to_string())),
    };
    log::event("daemon", format!("home: {}", probe.detail));
    health.send_modify(|health| health.home = probe);
    home
}

/// Everything the mode includes, for the lights in `home`.
async fn with_home(
    paths: &Paths,
    home: Arc<Home>,
    senders: Senders,
    control: &mut Context,
) -> &'static str {
    let wiring = wiring::wire(&home);
    wiring::mark_undriven(&wiring, control.mode.mode);
    let (notify, notifications) = mpsc::channel(NOTIFICATION_BUFFER);
    let hub = Hub::new(Arc::clone(&home), wiring.hub, notify);
    control.hub = Some(Arc::clone(&hub));
    let homekit = HomeKitSide {
        store_path: paths.hap(),
        hub: Arc::clone(&hub),
        notifications: Mutex::new(notifications),
        txt: senders.txt,
        stats: senders.stats,
        health: senders.health,
    };
    let drivers = Drivers {
        paths,
        lan: home.bridge().lan(),
        wiz: &wiring.wiz,
        tuya: &wiring.tuya,
        neighbours: &wiring.neighbours,
    };
    let control = &*control;
    tokio::select! {
        () = subsystems(&drivers, &homekit, control, &hub) => "every subsystem ended",
        reason = shutdown(&control.restart) => reason,
    }
}

/// No home: only the control socket, so doctor can say why.
async fn control_only(paths: &Paths, control: &Context) -> &'static str {
    let socket = paths.socket();
    let socket = socket.as_path();
    tokio::select! {
        () = supervise("control", || control_server::serve(socket, control)) => "control ended",
        reason = shutdown(&control.restart) => reason,
    }
}

async fn subsystems(
    drivers: &Drivers<'_>,
    homekit: &HomeKitSide,
    control: &Context,
    hub: &Arc<Hub>,
) {
    let mode = control.mode.mode;
    let socket = drivers.paths.socket();
    let socket = socket.as_path();
    tokio::join!(
        when(
            mode.runs_hub(),
            supervise("hub", || drivers::hub(Arc::clone(hub)))
        ),
        when(
            mode.drives_wiz(),
            supervise("wiz", || drivers::wiz(drivers))
        ),
        when(
            mode.drives_tuya() && !drivers.tuya.is_empty(),
            supervise("tuya", || drivers::tuya(drivers))
        ),
        when(
            mode.serves_homekit(),
            supervise("homekit", || homekit.serve_once())
        ),
        when(
            mode.serves_homekit(),
            homekit.keep_store_owned(control.privileges.owner)
        ),
        when(
            mode.serves_homekit(),
            supervise("bonjour", || homekit.advertise_once())
        ),
        when(
            mode.runs_hub() && control.privileges.root,
            neighbours::repair(drivers.neighbours, drivers.lan)
        ),
        supervise("control", || control_server::serve(socket, control)),
        events::watch(hub, control.stats.clone(), control.txt.clone()),
    );
}

/// Run `subsystem` only when the mode includes it.
async fn when(included: bool, subsystem: impl Future<Output = ()>) {
    if included {
        subsystem.await;
    }
}

async fn shutdown(restart: &Notify) -> &'static str {
    tokio::select! {
        () = signalled(SignalKind::terminate()) => "SIGTERM",
        () = signalled(SignalKind::interrupt()) => "SIGINT",
        () = restart.notified() => "restart requested",
    }
}

/// Completes when `kind` arrives; never, if it cannot be watched.
async fn signalled(kind: SignalKind) {
    match signal(kind) {
        Ok(mut stream) => {
            stream.recv().await;
        }
        Err(e) => {
            log::event("daemon", format!("cannot watch signal {kind:?}: {e}"));
            std::future::pending::<()>().await;
        }
    }
}
