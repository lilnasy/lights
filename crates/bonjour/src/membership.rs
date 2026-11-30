//! Keep this Mac subscribed to mDNS where its host name is pinned: send the
//! kernel's own IGMP join report for 224.0.0.251 from the pinned address, at
//! once on a new address or interface and then every 60 s.
//!
//! Some Wi-Fi access points forward multicast to a station only while they
//! remember its IGMP membership, and can forget it; with no querier on the
//! LAN, macOS never reports again. Best-effort: a failure is logged when it
//! starts and when it ends, and never ends or delays a registration.

use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::time::{self, Instant};

use crate::endpoint::InterfaceAddress;
use crate::log;
use crate::plan::Plan;

/// How often the report is repeated.
const PERIOD: Duration = Duration::from_secs(60);

/// IGMPv3 Membership Report (RFC 3376 §4.2) with one group record,
/// CHANGE_TO_EXCLUDE with no sources (that is, accept every source), for
/// group 224.0.0.251. The bytes are the macOS 27 kernel's own report,
/// captured on Wi-Fi after a rejoin, 2026-11-30.
const MDNS_REPORT: [u8; 16] = [
    0x22, 0x00, 0xf9, 0x02, 0x00, 0x00, 0x00, 0x01, 0x04, 0x00, 0x00, 0x00, 0xe0, 0x00, 0x00, 0xfb,
];

// The IP header the kernel sends its own report with (RFC 3376 §4, and the
// same capture): protocol IGMP, to all IGMPv3 routers, TTL 1 so it never
// leaves the link, TOS 0xc0 (Internetwork Control), and the Router Alert
// option (RFC 2113) so routers and snooping switches look inside.
const IPPROTO_IGMP: i32 = 2;
const ALL_V3_ROUTERS: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 22);
const TTL: u32 = 1;
const TOS: u32 = 0xc0;
const ROUTER_ALERT: [u8; 4] = [0x94, 0x04, 0x00, 0x00];

/// Where reports come from, when the next is due, and whether the last one
/// failed. Kept across registrations, so registering again at the same
/// address keeps the rhythm.
#[derive(Debug, Default)]
pub(crate) struct Keepalive {
    origin: Option<InterfaceAddress>,
    due: Option<Instant>,
    failing: bool,
}

impl Keepalive {
    /// Report from `at` from now on, saying so when it is a new address or
    /// interface.
    pub(crate) fn follow(&mut self, at: &InterfaceAddress, plan: &Plan) {
        if self.moved(at, Instant::now()) {
            log::line(format_args!(
                "{}: keeping this Mac subscribed to Bonjour on {} (every {}s)",
                plan.label(),
                at.interface,
                PERIOD.as_secs()
            ));
        }
    }

    /// Resolves when a report is due; never, before [`Keepalive::follow`].
    pub(crate) async fn due(&self) {
        match self.due {
            Some(due) => time::sleep_until(due).await,
            None => std::future::pending().await,
        }
    }

    /// Send the report now, logging only when reports start failing or
    /// recover.
    #[cfg(target_os = "macos")]
    pub(crate) fn report(&mut self, plan: &Plan) {
        let Some(from) = self.origin.clone() else {
            return;
        };
        let sent = raw::send(from.address);
        if !self.attempted(sent.is_ok(), Instant::now()) {
            return;
        }
        match sent {
            Ok(()) => log::line(format_args!(
                "{}: keeping this Mac subscribed to Bonjour on {} again",
                plan.label(),
                from.interface
            )),
            Err(error) => log::line(format_args!(
                "{}: could not keep this Mac subscribed to Bonjour on {} ({error}); \
                 still trying every {}s",
                plan.label(),
                from.interface,
                PERIOD.as_secs()
            )),
        }
    }

    /// Report from `at` from `now` on. A new address or interface is due at
    /// once and starts with a clean record; the same one keeps its rhythm.
    /// Returns whether it is new.
    fn moved(&mut self, at: &InterfaceAddress, now: Instant) -> bool {
        if self
            .origin
            .as_ref()
            .is_some_and(|origin| origin.same_place(at))
        {
            return false;
        }
        *self = Self {
            origin: Some(at.clone()),
            due: Some(now),
            failing: false,
        };
        true
    }

    /// A report was attempted at `now`: the next is due a period later
    /// whatever the outcome. Returns whether the outcome differs from the
    /// last one's, the only change worth a log line.
    fn attempted(&mut self, ok: bool, now: Instant) -> bool {
        // Overflow would need a monotonic clock centuries old; then stop.
        self.due = now.checked_add(PERIOD);
        let changed = ok == self.failing;
        self.failing = !ok;
        changed
    }
}

/// The raw IGMP socket the report goes out on.
#[cfg(target_os = "macos")]
mod raw {
    use std::io;
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::os::fd::AsFd;

    use socket2::{Domain, Protocol, Socket, Type};

    use super::{ALL_V3_ROUTERS, IPPROTO_IGMP, MDNS_REPORT, ROUTER_ALERT, TOS, TTL};
    use crate::ffi;

    /// Send the report once from `from`, to all IGMPv3 routers on its link.
    pub(super) fn send(from: Ipv4Addr) -> io::Result<()> {
        let socket = Socket::new(Domain::IPV4, Type::RAW, Some(Protocol::from(IPPROTO_IGMP)))
            .map_err(|e| {
                io::Error::other(format!("opening a raw IGMP socket (needs root): {e}"))
            })?;
        configure(&socket, from)
            .map_err(|e| io::Error::other(format!("setting socket options: {e}")))?;
        // Binding sets the source address (the kernel would take the
        // interface's first, maybe an alias) and stops the socket being
        // handed IGMP traffic it never reads.
        socket
            .bind(&SocketAddrV4::new(from, 0).into())
            .map_err(|e| io::Error::other(format!("binding to {from}: {e}")))?;
        socket
            .send_to(&MDNS_REPORT, &SocketAddrV4::new(ALL_V3_ROUTERS, 0).into())
            .map_err(|e| io::Error::other(format!("sending to {ALL_V3_ROUTERS}: {e}")))?;
        Ok(())
    }

    /// The kernel builds each packet's IP header (no `IP_HDRINCL`); these
    /// make it the one its own report gets, out of `from`'s interface and not
    /// looped back. Non-blocking, as the event loop's thread must not block.
    fn configure(socket: &Socket, from: Ipv4Addr) -> io::Result<()> {
        socket.set_nonblocking(true)?;
        socket.set_multicast_if_v4(&from)?;
        socket.set_multicast_ttl_v4(TTL)?;
        socket.set_multicast_loop_v4(false)?;
        socket.set_tos_v4(TOS)?;
        ffi::set_ip_options(socket.as_fd(), &ROUTER_ALERT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(interface: &str, index: u32, address: &str, prefix_len: u8) -> InterfaceAddress {
        InterfaceAddress {
            interface: interface.into(),
            index,
            address: address.parse().unwrap(),
            prefix_len,
        }
    }

    fn lease() -> InterfaceAddress {
        at("en1", 5, "192.0.2.37", 24)
    }

    /// With a correct Internet checksum (RFC 1071) the message's
    /// ones'-complement sum is 0xffff, that arithmetic's zero.
    #[test]
    fn report_checksum_is_valid() {
        let mut sum: u32 = MDNS_REPORT
            .chunks(2)
            .map(|word| u32::from(u16::from_be_bytes([word[0], word[1]])))
            .sum();
        while sum > 0xffff {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        assert_eq!(sum, 0xffff);
    }

    #[test]
    fn due_at_once_from_a_new_place_then_every_period() {
        let start = Instant::now();
        let mut keepalive = Keepalive::default();
        assert_eq!(keepalive.due, None);
        assert!(keepalive.moved(&lease(), start));
        assert_eq!(keepalive.due, Some(start));
        keepalive.attempted(true, start);
        assert_eq!(keepalive.due, Some(start + PERIOD));
        // A failure waits the usual period too.
        keepalive.attempted(false, start + PERIOD);
        assert_eq!(keepalive.due, Some(start + PERIOD * 2));
    }

    #[test]
    fn the_same_place_keeps_the_rhythm_and_a_new_one_restarts_it() {
        let start = Instant::now();
        let mut keepalive = Keepalive::default();
        keepalive.moved(&lease(), start);
        keepalive.attempted(true, start);

        // Registering again at the same address and interface; a wider
        // netmask is the same place.
        let again = start + Duration::from_secs(5);
        assert!(!keepalive.moved(&at("en1", 5, "192.0.2.37", 16), again));
        assert_eq!(keepalive.due, Some(start + PERIOD));

        let new_lease = start + Duration::from_secs(10);
        assert!(keepalive.moved(&at("en1", 5, "192.0.2.61", 24), new_lease));
        assert_eq!(keepalive.due, Some(new_lease));

        let ethernet = start + Duration::from_secs(20);
        assert!(keepalive.moved(&at("en0", 4, "192.0.2.61", 24), ethernet));
        assert_eq!(keepalive.due, Some(ethernet));
    }

    #[test]
    fn logs_only_when_reports_start_failing_or_recover() {
        let now = Instant::now();
        let mut keepalive = Keepalive::default();
        keepalive.moved(&lease(), now);
        let logged = [true, false, false, true, true, false].map(|ok| keepalive.attempted(ok, now));
        assert_eq!(logged, [false, true, false, true, false, true]);

        // A new place starts clean: its first success is no recovery.
        keepalive.moved(&at("en1", 5, "192.0.2.61", 24), now);
        assert!(!keepalive.attempted(true, now));
    }
}
