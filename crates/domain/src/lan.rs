//! The home network: the only place traffic is accepted from.
//!
//! Every network-facing part of the daemon (the HomeKit listener, the WiZ
//! and Tuya sockets) drops traffic whose peer is outside this network, so
//! the bridge answers only the home network whatever else the host is
//! connected to (a VPN, another interface). This is the one place that
//! policy is described.

use std::net::{IpAddr, Ipv4Addr};

/// An IPv4 home network, `network/prefix`: prefix 8–30, no host bits set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Lan {
    network: Ipv4Addr,
    prefix: u8,
}

impl Lan {
    /// `None` unless `prefix` is 8–30 and `network` has no host bits set.
    pub fn new(network: Ipv4Addr, prefix: u8) -> Option<Self> {
        let lan = Self { network, prefix };
        let valid = (8..=30).contains(&prefix) && lan.network_bits(network) == network;
        valid.then_some(lan)
    }

    /// The network address.
    pub const fn network(self) -> Ipv4Addr {
        self.network
    }

    /// The prefix length.
    pub const fn prefix(self) -> u8 {
        self.prefix
    }

    /// The directed broadcast address.
    pub fn broadcast(self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.network) | !self.mask())
    }

    /// `address` is on this network (IPv4-mapped IPv6 counts as IPv4).
    pub fn contains(self, address: IpAddr) -> bool {
        match address.to_canonical() {
            IpAddr::V4(v4) => self.network_bits(v4) == self.network,
            IpAddr::V6(_) => false,
        }
    }

    /// Every usable host address, network and broadcast excluded, in order.
    pub fn hosts(self) -> impl Iterator<Item = Ipv4Addr> {
        let first = u32::from(self.network) + 1;
        let last = u32::from(self.broadcast()) - 1;
        (first..=last).map(Ipv4Addr::from)
    }

    fn mask(self) -> u32 {
        u32::MAX << (32 - u32::from(self.prefix))
    }

    fn network_bits(self, address: Ipv4Addr) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(address) & self.mask())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lan(a: [u8; 4], prefix: u8) -> Option<Lan> {
        Lan::new(Ipv4Addr::from(a), prefix)
    }

    #[test]
    fn validates_prefix_and_host_bits() {
        assert!(lan([192, 0, 2, 0], 24).is_some());
        assert!(lan([192, 0, 2, 1], 24).is_none());
        assert!(lan([10, 0, 0, 0], 8).is_some());
        assert!(lan([10, 0, 0, 0], 7).is_none());
        assert!(lan([192, 0, 2, 0], 31).is_none());
    }

    #[test]
    fn membership_and_broadcast() {
        let home = lan([192, 0, 2, 0], 24).unwrap();
        assert_eq!(home.broadcast(), Ipv4Addr::new(192, 0, 2, 255));
        assert!(home.contains(IpAddr::from([192, 0, 2, 45])));
        assert!(!home.contains(IpAddr::from([198, 51, 100, 7])));
        assert!(home.contains(IpAddr::V6(Ipv4Addr::new(192, 0, 2, 9).to_ipv6_mapped())));
        assert!(!home.contains(IpAddr::V6("2001:db8::1".parse().unwrap())));
    }

    #[test]
    fn hosts_exclude_network_and_broadcast() {
        let small = lan([192, 0, 2, 0], 30).unwrap();
        let hosts: Vec<Ipv4Addr> = small.hosts().collect();
        assert_eq!(
            hosts,
            [Ipv4Addr::new(192, 0, 2, 1), Ipv4Addr::new(192, 0, 2, 2)]
        );
        assert_eq!(lan([198, 51, 100, 0], 24).unwrap().hosts().count(), 254);
    }
}
