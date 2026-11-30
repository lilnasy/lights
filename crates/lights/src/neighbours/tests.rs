//! When a light is a candidate, and what a check does with the entry it
//! finds, against a fake table: nothing here runs `arp` or touches the
//! host's table.

use std::cell::{Cell, RefCell};

use super::*;
use crate::example;

const MAC: Mac = Mac::from_bytes([2, 0, 0, 0, 0, 2]);
const OTHER: Mac = Mac::from_bytes([2, 0, 0, 0, 0, 9]);
const IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 68);
const MINUTE: Duration = Duration::from_secs(60);

fn lan() -> Lan {
    example::home().bridge().lan()
}

/// Offline at `address`, last heard from `ago` before `now`.
fn offline(address: IpAddr, now: SystemTime, ago: Duration) -> Observation {
    Observation {
        online: false,
        address: Some(address),
        last_seen: Some(now - ago),
        note: Some("not answering".into()),
        ..Observation::default()
    }
}

#[test]
fn an_offline_light_heard_on_the_lan_within_five_minutes_is_a_candidate() {
    let now = SystemTime::now();
    let recent = offline(IP.into(), now, MINUTE);
    assert_eq!(candidate(&recent, lan(), now), Some(IP));
    let mapped = offline(IpAddr::V6(IP.to_ipv6_mapped()), now, MINUTE);
    assert_eq!(candidate(&mapped, lan(), now), Some(IP));
    let edge = offline(IP.into(), now, RECENT);
    assert_eq!(candidate(&edge, lan(), now), Some(IP));
    let future = offline(IP.into(), now, Duration::ZERO);
    assert_eq!(candidate(&future, lan(), now - MINUTE), Some(IP));
}

/// Its address may belong to another device by now.
#[test]
fn a_light_last_heard_six_minutes_ago_is_not_a_candidate() {
    let now = SystemTime::now();
    let six_minutes = offline(IP.into(), now, 6 * MINUTE);
    assert_eq!(candidate(&six_minutes, lan(), now), None);
}

#[test]
fn everything_else_is_left_alone() {
    let now = SystemTime::now();
    let online = Observation {
        online: true,
        ..offline(IP.into(), now, MINUTE)
    };
    let never_seen = Observation {
        last_seen: None,
        ..offline(IP.into(), now, MINUTE)
    };
    let nowhere = Observation {
        address: None,
        ..offline(IP.into(), now, MINUTE)
    };
    let outside = offline(IpAddr::from([198, 51, 100, 7]), now, MINUTE);
    let v6 = offline("2001:db8::7".parse().unwrap(), now, MINUTE);
    let network = offline(IpAddr::from([192, 0, 2, 0]), now, MINUTE);
    let broadcast = offline(IpAddr::from([192, 0, 2, 255]), now, MINUTE);
    for observation in [online, never_seen, nowhere, outside, v6, network, broadcast] {
        assert_eq!(candidate(&observation, lan(), now), None, "{observation:?}");
    }
}

/// A table that answers with `entry` (`None`: unreadable) and records
/// every lookup and install.
#[derive(Default)]
struct Fake {
    entry: Cell<Option<Entry>>,
    install_fails: Cell<bool>,
    lookups: Cell<usize>,
    installs: RefCell<Vec<(Ipv4Addr, Mac)>>,
}

impl Fake {
    fn answering(entry: Entry) -> Self {
        let fake = Self::default();
        fake.entry.set(Some(entry));
        fake
    }
}

impl Table for Fake {
    async fn entry(&self, _ip: Ipv4Addr) -> io::Result<Entry> {
        self.lookups.set(self.lookups.get() + 1);
        self.entry
            .get()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unrecognised"))
    }

    async fn install(&self, ip: Ipv4Addr, mac: Mac) -> io::Result<()> {
        self.installs.borrow_mut().push((ip, mac));
        if self.install_fails.get() {
            return Err(io::Error::other("arp -s failed: not permitted"));
        }
        Ok(())
    }
}

/// `desk-lamp`, offline at [`IP`] and heard from there a minute ago.
fn watched() -> (watch::Sender<Observation>, Watched) {
    let observation = offline(IP.into(), SystemTime::now(), MINUTE);
    let (sender, observed) = watch::channel(observation);
    let watched = Watched {
        light: LightId::new("desk-lamp").unwrap(),
        mac: MAC,
        observed,
    };
    (sender, watched)
}

/// One check of `light` against `table`, not rate-limited.
async fn line(light: &Watched, table: &Fake) -> Option<String> {
    check(table, light, lan(), &mut None).await
}

#[tokio::test]
async fn a_missing_or_unresolved_entry_is_set_and_a_matching_one_left_alone() {
    let (_sender, watched) = watched();
    for entry in [Entry::Absent, Entry::Incomplete] {
        let table = Fake::answering(entry);
        assert_eq!(
            line(&watched, &table).await.as_deref(),
            Some("set this Mac's hardware-address entry for 192.0.2.68")
        );
        assert_eq!(*table.installs.borrow(), [(IP, MAC)]);
    }
    let matching = Fake::answering(Entry::Complete(MAC));
    assert_eq!(line(&watched, &matching).await, None);
    assert!(matching.installs.borrow().is_empty());
}

#[tokio::test]
async fn another_devices_entry_is_never_replaced() {
    let (_sender, watched) = watched();
    let table = Fake::answering(Entry::Complete(OTHER));
    assert_eq!(
        line(&watched, &table).await.as_deref(),
        Some(
            "192.0.2.68 is held by 02:00:00:00:00:09, not 02:00:00:00:00:02; \
             left this Mac's entry alone"
        )
    );
    assert!(table.installs.borrow().is_empty());
}

#[tokio::test]
async fn failures_are_logged_and_change_nothing() {
    let (_sender, watched) = watched();
    let unreadable = Fake::default();
    let failed = line(&watched, &unreadable).await.unwrap();
    assert!(failed.contains("for 192.0.2.68: unrecognised"), "{failed}");
    assert!(unreadable.installs.borrow().is_empty());
    let refused = Fake::answering(Entry::Incomplete);
    refused.install_fails.set(true);
    let failed = line(&watched, &refused).await.unwrap();
    assert!(failed.contains("not permitted"), "{failed}");
}

#[tokio::test]
async fn each_light_is_read_at_most_once_a_minute() {
    let (_sender, light) = watched();
    let table = Fake::answering(Entry::Incomplete);
    let mut last = None;
    assert!(check(&table, &light, lan(), &mut last).await.is_some());
    assert_eq!(check(&table, &light, lan(), &mut last).await, None);
    assert_eq!(table.lookups.get(), 1);
    last = Instant::now().checked_sub(ATTEMPT_GAP);
    assert!(check(&table, &light, lan(), &mut last).await.is_some());
    assert_eq!(table.lookups.get(), 2);
}

#[tokio::test]
async fn an_online_light_is_not_looked_up() {
    let (sender, watched) = watched();
    sender.send_modify(|observation| observation.online = true);
    let table = Fake::answering(Entry::Incomplete);
    assert_eq!(line(&watched, &table).await, None);
    assert_eq!(table.lookups.get(), 0);
}
