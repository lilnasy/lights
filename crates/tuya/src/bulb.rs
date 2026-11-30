//! One bulb's life: wait until its broadcast says where it is, hold a
//! session there (heartbeats, queries, wants, status pushes) and report what
//! it sees, including which want is settled; on any failure back off and
//! reconnect to wherever the bulb now is.

use std::net::{IpAddr, SocketAddr};
use std::time::{SystemTime, UNIX_EPOCH};

use lights_domain::{DriverEnd, KelvinRange, Observation, WANT_TTL, Wanted};
use tokio::sync::watch;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at, sleep_until};

use crate::TuyaBulb;
use crate::connection::{Connection, LinkError};
use crate::crypto::Key;
use crate::delivery::{Delivery, Overdue};
use crate::dps::{self, Dps};
use crate::frame::Frame;
use crate::health::{Backoff, HEARTBEAT, Health, QUERY, SILENCE_LIMIT};
use crate::message::{Reply, Request};

/// Where the discovery listener last saw a bulb.
pub(crate) type Sightings = watch::Receiver<Option<IpAddr>>;

/// The driver for one bulb.
pub(crate) struct BulbTask {
    device_id: String,
    local_key: Key,
    range: KelvinRange,
    port: u16,
    end: DriverEnd,
    sightings: Sightings,
    delivery: Delivery,
    dps: Dps,
    health: Health,
    backoff: Backoff,
    last_seen: Option<SystemTime>,
    note: Option<String>,
}

/// How a session ended.
enum Ended {
    /// The hub dropped its end: stop driving the bulb.
    HubGone,
    /// The bulb broadcast a new address: reconnect there now.
    Moved,
    /// Anything else: back off, then reconnect.
    Failed(String),
}

/// A timed duty of a session.
enum Tick {
    Heartbeat,
    Query,
    /// A sent want's confirmation is due.
    Confirm,
}

/// What woke a session up.
enum Event {
    Frame(Result<Frame, LinkError>),
    Tick(Tick),
    Wanted(Option<Wanted>),
    Seen,
    Silent,
}

/// What woke an idle (disconnected) bulb up.
enum Idle {
    Wanted(Option<Wanted>),
    Seen,
    Wake,
}

/// Timers of one session.
struct Session {
    ip: IpAddr,
    heartbeat: Interval,
    query: Interval,
    silent_after: Instant,
}

impl BulbTask {
    /// A driver for `bulb`, connecting to `port` wherever `sightings` says.
    pub(crate) fn new(bulb: TuyaBulb, end: DriverEnd, sightings: Sightings, port: u16) -> Self {
        // A want the channel does not flag as new was current before this
        // run started (a restart): it must not be replayed.
        let inherited = match end.want.has_changed() {
            Ok(false) => *end.want.borrow(),
            _ => None,
        };
        let delivery = Delivery::resume(end.observed.borrow().settled, inherited);
        Self {
            local_key: Key::new(bulb.local_key),
            device_id: bulb.device_id,
            range: bulb.kelvin,
            port,
            end,
            sightings,
            delivery,
            dps: Dps::default(),
            health: Health::default(),
            backoff: Backoff::default(),
            last_seen: None,
            note: None,
        }
    }

    /// Drives the bulb until the hub drops its end.
    pub(crate) async fn run(mut self) {
        let (mut retry_at, mut failed_at) = (None, None);
        while self.idle(retry_at, failed_at).await {
            let Some(ip) = self.current_ip() else {
                continue;
            };
            match self.session(ip).await {
                Ended::HubGone => return,
                Ended::Moved => (retry_at, failed_at) = (None, None),
                Ended::Failed(why) => {
                    self.note = Some(why);
                    let now = Instant::now();
                    retry_at = Some(now + self.backoff.next_delay(now));
                    failed_at = Some(ip);
                }
            }
        }
    }

    /// Waits while disconnected until the bulb's address is known and either
    /// differs from `failed_at` or `retry_at` has passed. Meanwhile takes
    /// wants and settles them once stale. `false`: the hub is gone.
    async fn idle(&mut self, retry_at: Option<Instant>, failed_at: Option<IpAddr>) -> bool {
        let mut tick = every(HEARTBEAT);
        loop {
            self.expire();
            self.publish();
            if self.may_connect(retry_at, failed_at) {
                return true;
            }
            let wake = earliest(retry_at, self.want_expiry());
            let event = self.next_idle(wake, &mut tick).await;
            if !self.on_idle(event) {
                return false;
            }
        }
    }

    /// The address is known, and it is new or the retry is due.
    fn may_connect(&self, retry_at: Option<Instant>, failed_at: Option<IpAddr>) -> bool {
        let due = retry_at.is_none_or(|at| Instant::now() >= at);
        self.current_ip()
            .is_some_and(|ip| due || Some(ip) != failed_at)
    }

    /// `false`: the hub is gone.
    fn on_idle(&mut self, event: Idle) -> bool {
        match event {
            Idle::Wanted(None) => return false,
            Idle::Wanted(Some(wanted)) => self.delivery.want(wanted),
            Idle::Seen => self.saw_broadcast(),
            Idle::Wake => {}
        }
        true
    }

    async fn next_idle(&mut self, wake: Option<Instant>, tick: &mut Interval) -> Idle {
        tokio::select! {
            wanted = self.end.next_wanted() => Idle::Wanted(wanted),
            Ok(()) = self.sightings.changed() => Idle::Seen,
            _ = tick.tick() => Idle::Wake,
            () = wake_at(wake) => Idle::Wake,
        }
    }

    /// When the open, unsent want goes stale, on the monotonic clock.
    fn want_expiry(&self) -> Option<Instant> {
        let left = self.delivery.expiry()?.duration_since(SystemTime::now());
        Some(Instant::now() + left.unwrap_or_default())
    }

    /// Connects to `ip` and serves the session until it ends.
    async fn session(&mut self, ip: IpAddr) -> Ended {
        let address = SocketAddr::new(ip, self.port);
        let result = match Connection::open(address, &self.local_key).await {
            Ok(mut connection) => self.serve(&mut connection, ip).await,
            Err(error) => Err(error),
        };
        self.delivery.disconnected();
        result.unwrap_or_else(|error| Ended::Failed(format!("{address}: {error}")))
    }

    async fn serve(&mut self, connection: &mut Connection, ip: IpAddr) -> Result<Ended, LinkError> {
        self.backoff.connected(Instant::now());
        self.note = None;
        self.heard();
        connection.send(&Request::Query).await?;
        self.deliver(connection).await?;
        let mut session = Session {
            ip,
            heartbeat: every(HEARTBEAT),
            query: every(QUERY),
            silent_after: Instant::now() + SILENCE_LIMIT,
        };
        loop {
            let event = self.next_event(connection, &mut session).await;
            if let Some(ended) = self.handle(event, connection, &mut session).await? {
                return Ok(ended);
            }
        }
    }

    async fn next_event(&mut self, connection: &mut Connection, session: &mut Session) -> Event {
        tokio::select! {
            frame = connection.receive() => Event::Frame(frame),
            _ = session.heartbeat.tick() => Event::Tick(Tick::Heartbeat),
            _ = session.query.tick() => Event::Tick(Tick::Query),
            () = wake_at(self.delivery.deadline()) => Event::Tick(Tick::Confirm),
            wanted = self.end.next_wanted() => Event::Wanted(wanted),
            Ok(()) = self.sightings.changed() => Event::Seen,
            () = sleep_until(session.silent_after) => Event::Silent,
        }
    }

    async fn handle(
        &mut self,
        event: Event,
        connection: &mut Connection,
        session: &mut Session,
    ) -> Result<Option<Ended>, LinkError> {
        match event {
            Event::Frame(frame) => {
                self.received(&frame?);
                session.silent_after = Instant::now() + SILENCE_LIMIT;
            }
            Event::Tick(tick) => self.tick(tick, connection).await?,
            Event::Wanted(wanted) => return self.wanted(wanted, connection).await,
            Event::Seen => return Ok(self.seen_while_connected(session.ip)),
            Event::Silent => return Err(LinkError::Silent),
        }
        Ok(None)
    }

    async fn tick(&mut self, tick: Tick, connection: &mut Connection) -> Result<(), LinkError> {
        let request = match tick {
            Tick::Heartbeat => Request::Heartbeat {
                device_id: &self.device_id,
            },
            Tick::Query => Request::Query,
            Tick::Confirm if self.requery_needed() => Request::Query,
            Tick::Confirm => return Ok(()),
        };
        connection.send(&request).await
    }

    /// Acts on a due confirmation: `true` asks the bulb again; a want still
    /// unconfirmed after that is abandoned, so the hub shows the real state.
    fn requery_needed(&mut self) -> bool {
        match self.delivery.overdue(Instant::now()) {
            Overdue::No => false,
            Overdue::Requery => true,
            Overdue::Abandoned(generation) => {
                self.note = Some(format!(
                    "abandoned want #{generation}: the bulb never reported it"
                ));
                self.publish();
                false
            }
        }
    }

    /// Takes a new want and sends it; `HubGone` once the hub has dropped its end.
    async fn wanted(
        &mut self,
        wanted: Option<Wanted>,
        connection: &mut Connection,
    ) -> Result<Option<Ended>, LinkError> {
        let Some(wanted) = wanted else {
            return Ok(Some(Ended::HubGone));
        };
        self.delivery.want(wanted);
        self.deliver(connection).await?;
        Ok(None)
    }

    fn seen_while_connected(&mut self, ip: IpAddr) -> Option<Ended> {
        self.saw_broadcast();
        self.publish();
        self.current_ip()
            .filter(|now| *now != ip)
            .map(|_| Ended::Moved)
    }

    /// Writes the open want if it is unsent and still fresh. Writing does not
    /// settle it: only the bulb's report does (see `delivery`).
    async fn deliver(&mut self, connection: &mut Connection) -> Result<(), LinkError> {
        self.expire();
        if let Some(state) = self.delivery.unsent() {
            let dps = dps::command(&state, self.range);
            let unix_time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs());
            let control = Request::Control {
                dps: &dps,
                unix_time,
            };
            connection.send(&control).await?;
            self.delivery.sent(Instant::now());
        }
        self.publish();
        Ok(())
    }

    /// Settles the open want as abandoned if it went stale before being sent.
    fn expire(&mut self) {
        if let Some(generation) = self.delivery.expire(SystemTime::now()) {
            self.note = Some(format!(
                "abandoned want #{generation}: not delivered within {} s",
                WANT_TTL.as_secs()
            ));
        }
    }

    fn received(&mut self, frame: &Frame) {
        if let Some(report) = Reply::parse(&frame.payload).dps() {
            self.dps.merge(&report);
            let (dps, range) = (&self.dps, self.range);
            if self
                .delivery
                .reported(|state| dps.matches(state, range))
                .is_some()
            {
                self.note = None;
            }
        }
        self.heard();
    }

    fn saw_broadcast(&mut self) {
        self.health.heard_broadcast(Instant::now());
        self.last_seen = Some(SystemTime::now());
    }

    fn heard(&mut self) {
        self.health.heard_frame(Instant::now());
        self.last_seen = Some(SystemTime::now());
        self.publish();
    }

    fn current_ip(&self) -> Option<IpAddr> {
        *self.sightings.borrow()
    }

    /// Publishes what is known, waking the hub only on a change.
    fn publish(&self) {
        let next = Observation {
            online: self.health.online(Instant::now()),
            state: self.dps.state(self.range),
            settled: self.delivery.settled(),
            address: self.current_ip(),
            last_seen: self.last_seen,
            note: self.note.clone().or_else(|| {
                let waiting = "waiting for the bulb's discovery broadcast on UDP 6667";
                self.current_ip().is_none().then(|| waiting.to_owned())
            }),
        };
        self.end.observed.send_if_modified(|current| {
            let changed = *current != next;
            if changed {
                *current = next;
            }
            changed
        });
    }
}

fn every(period: std::time::Duration) -> Interval {
    let mut interval = interval_at(Instant::now() + period, period);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    interval
}

/// Sleeps until `at`, or forever.
async fn wake_at(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn earliest(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}
