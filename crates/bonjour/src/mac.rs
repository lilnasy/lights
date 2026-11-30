//! The macOS event loop: register through mDNSResponder, republish TXT
//! changes, follow the pinned host's address and keep the Mac's mDNS
//! membership fresh there, and register again (after backoff, if it failed)
//! when anything moves or fails.

use std::convert::Infallible;
use std::io;
use std::time::Duration;

use lights_domain::Lan;
use tokio::sync::watch;
use tokio::time::{self, Instant, Interval, MissedTickBehavior};

use crate::Txt;
use crate::backoff::Backoff;
use crate::endpoint::{self, InterfaceAddress, Recheck};
use crate::ffi::{self, HostRecord, Reply, ServiceRecord, Watched};
use crate::log;
use crate::membership::Keepalive;
use crate::plan::{HostPlan, Plan};
use crate::status::DnsSdError;
use crate::txt::{TxtError, TxtRecord};

/// `kDNSServiceInterfaceIndexAny`.
const ANY_INTERFACE: u32 = 0;
/// How often the pinned host's address is looked up again.
const RECHECK: Duration = Duration::from_secs(30);

/// Register `plan` until a permanent failure; see [`crate::advertise`].
pub(crate) async fn advertise(plan: Plan, txt: watch::Receiver<Txt>) -> io::Result<()> {
    let mut txt = TxtWatch {
        rx: txt,
        open: true,
    };
    let mut backoff = Backoff::new();
    let mut keepalive = Keepalive::default();
    loop {
        let Err(ended) = session(&plan, &mut txt, &mut backoff, &mut keepalive).await;
        let error = match ended {
            Ended::Fatal(error) => return Err(error),
            Ended::Moved => continue,
            Ended::Retry(error) => error,
        };
        let delay = backoff.next_delay();
        log::line(format_args!(
            "{}: {error}; registering again in {}s",
            plan.label(),
            delay.as_secs()
        ));
        time::sleep(delay).await;
    }
}

/// One registration, from first call to whatever ends it. The keepalive's
/// reports ride along and never end it.
async fn session(
    plan: &Plan,
    txt: &mut TxtWatch,
    backoff: &mut Backoff,
    keepalive: &mut Keepalive,
) -> Result<Infallible, Ended> {
    let mut session = Session::open(plan, txt.current()?)?;
    if let Some(host) = &session.host {
        keepalive.follow(&host.at, plan);
    }
    loop {
        tokio::select! {
            reply = serve(&mut session.service) => session.on_service(reply?, plan, backoff)?,
            event = host_event(session.host.as_mut()) => session.on_host(event?, plan)?,
            () = txt.changed() => session.republish(txt.current()?)?,
            () = keepalive.due() => keepalive.report(plan),
        }
    }
}

/// Why a session ended.
enum Ended {
    /// Retrying cannot help.
    Fatal(io::Error),
    /// Tear down, wait, register again.
    Retry(io::Error),
    /// The pinned host's address moved: register again at once.
    Moved,
}

impl From<DnsSdError> for Ended {
    fn from(err: DnsSdError) -> Self {
        if err.is_permanent() {
            Self::Fatal(err.into())
        } else {
            Self::Retry(err.into())
        }
    }
}

impl From<io::Error> for Ended {
    fn from(err: io::Error) -> Self {
        Self::Retry(err)
    }
}

impl From<TxtError> for Ended {
    fn from(err: TxtError) -> Self {
        Self::Fatal(err.into())
    }
}

/// The live registration: the service and, if pinned, its host record.
struct Session {
    // Declared first so the service is withdrawn before its host record.
    service: Watched<ServiceRecord>,
    host: Option<PinnedHost>,
    txt: TxtRecord,
    announced: bool,
}

/// The pinned host's A record, where it points, and when to look again.
struct PinnedHost {
    record: Watched<HostRecord>,
    at: InterfaceAddress,
    recheck: Interval,
}

/// Something on the pinned host's side needs handling.
enum HostEvent {
    /// mDNSResponder replied about the A record.
    Reply(Reply),
    /// Time to look at the interfaces again.
    Recheck,
}

impl Session {
    fn open(plan: &Plan, txt: TxtRecord) -> Result<Self, Ended> {
        let host = plan.host().map(PinnedHost::publish).transpose()?;
        let interface = host.as_ref().map_or(ANY_INTERFACE, |host| host.at.index);
        let service = Watched::new(ServiceRecord::register(plan, interface, &txt)?)?;
        Ok(Self {
            service,
            host,
            txt,
            announced: false,
        })
    }

    /// End the session on a failed reply; log once when it goes live.
    fn on_service(
        &mut self,
        reply: Reply,
        plan: &Plan,
        backoff: &mut Backoff,
    ) -> Result<(), Ended> {
        if live(reply)? && !self.announced {
            self.announced = true;
            backoff.reset();
            self.announce(plan);
        }
        Ok(())
    }

    fn announce(&self, plan: &Plan) {
        match (plan.host(), &self.host) {
            (Some(pin), Some(host)) => log::line(format_args!(
                "{}: registered at {} -> {} on {}",
                plan.label(),
                pin.name().to_string_lossy(),
                host.at.address,
                host.at.interface
            )),
            _ => log::line(format_args!("{}: registered", plan.label())),
        }
    }

    fn on_host(&self, event: HostEvent, plan: &Plan) -> Result<(), Ended> {
        match event {
            HostEvent::Reply(reply) => {
                live(reply)?;
                Ok(())
            }
            HostEvent::Recheck => self.recheck(plan),
        }
    }

    /// End the session if the pinned host's address moved or is gone.
    fn recheck(&self, plan: &Plan) -> Result<(), Ended> {
        let (Some(pin), Some(host)) = (plan.host(), &self.host) else {
            return Ok(());
        };
        let now = endpoint::choose(&ffi::ipv4_addresses()?, pin.lan());
        match endpoint::recheck(&host.at, now) {
            Recheck::Unchanged => Ok(()),
            Recheck::Moved(now) => {
                log::line(format_args!(
                    "{}: {} now {} on {}",
                    plan.label(),
                    pin.name().to_string_lossy(),
                    now.address,
                    now.interface
                ));
                Err(Ended::Moved)
            }
            Recheck::Gone => Err(no_address(pin.lan())),
        }
    }

    fn republish(&mut self, txt: TxtRecord) -> Result<(), Ended> {
        if txt != self.txt {
            self.service.op().update_txt(&txt)?;
            self.txt = txt;
        }
        Ok(())
    }
}

impl PinnedHost {
    /// Publish `pin` at the Mac's current address on its LAN.
    fn publish(pin: &HostPlan) -> Result<Self, Ended> {
        let at = endpoint::choose(&ffi::ipv4_addresses()?, pin.lan())
            .ok_or_else(|| no_address(pin.lan()))?;
        let record = Watched::new(HostRecord::publish(pin, &at)?)?;
        let mut recheck = time::interval_at(Instant::now() + RECHECK, RECHECK);
        recheck.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Ok(Self {
            record,
            at,
            recheck,
        })
    }
}

fn no_address(lan: Lan) -> Ended {
    Ended::Retry(io::Error::new(
        io::ErrorKind::AddrNotAvailable,
        format!("no address in {}/{} yet", lan.network(), lan.prefix()),
    ))
}

/// `Ok(true)` once live, `Ok(false)` while probing, `Err` when it is gone.
fn live(reply: Reply) -> Result<bool, Ended> {
    match reply {
        Reply::Waiting => Ok(false),
        Reply::Registered => Ok(true),
        Reply::Withdrawn => Err(Ended::Retry(io::Error::other(
            "mDNSResponder withdrew the registration",
        ))),
        Reply::Failed(err) => Err(err.into()),
    }
}

/// Wait for mDNSResponder to write, handle it, return the latest reply.
async fn serve<T>(watched: &mut Watched<T>) -> Result<Reply, Ended>
where
    T: AsRef<ffi::Handle> + AsMut<ffi::Handle>,
{
    watched.readable().await?;
    Ok(watched.process()?)
}

/// The next reply or re-check for the pinned host; never, without one.
async fn host_event(host: Option<&mut PinnedHost>) -> Result<HostEvent, Ended> {
    let Some(host) = host else {
        return std::future::pending().await;
    };
    tokio::select! {
        reply = serve(&mut host.record) => Ok(HostEvent::Reply(reply?)),
        _ = host.recheck.tick() => Ok(HostEvent::Recheck),
    }
}

/// The TXT channel; once its sender is gone the last value stays published.
struct TxtWatch {
    rx: watch::Receiver<Txt>,
    open: bool,
}

impl TxtWatch {
    /// The latest TXT, encoded and marked seen.
    fn current(&mut self) -> Result<TxtRecord, TxtError> {
        TxtRecord::encode(&self.rx.borrow_and_update())
    }

    /// Resolves when a new TXT is sent; never, once the sender is dropped.
    async fn changed(&mut self) {
        if self.open && self.rx.changed().await.is_ok() {
            return;
        }
        self.open = false;
        std::future::pending().await
    }
}
