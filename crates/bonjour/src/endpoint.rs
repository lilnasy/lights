//! Which of the Mac's IPv4 addresses a pinned host name resolves to, and
//! whether a later look at the interfaces changes that choice.

use std::net::Ipv4Addr;

use lights_domain::Lan;

/// One IPv4 address on an interface that is up, as the OS lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InterfaceAddress {
    /// Interface name, e.g. `en0`.
    pub(crate) interface: String,
    /// Interface index, as dns_sd takes it.
    pub(crate) index: u32,
    /// The address.
    pub(crate) address: Ipv4Addr,
    /// Its netmask length: 24 for a DHCP lease on a /24, 32 for an alias.
    pub(crate) prefix_len: u8,
}

impl InterfaceAddress {
    /// The same address on the same interface, whatever the netmask: nothing
    /// to republish, and the same place to send from.
    pub(crate) fn same_place(&self, other: &Self) -> bool {
        self.address == other.address && self.index == other.index
    }
}

/// The address to publish for `lan`: one on it, preferring an address whose
/// netmask length is the LAN's prefix (the DHCP lease) over e.g. a /32 alias;
/// among equals, the first listed.
pub(crate) fn choose(addresses: &[InterfaceAddress], lan: Lan) -> Option<InterfaceAddress> {
    let inside = || {
        addresses
            .iter()
            .filter(move |entry| lan.contains(entry.address.into()))
    };
    inside()
        .find(|entry| entry.prefix_len == lan.prefix())
        .or_else(|| inside().next())
        .cloned()
}

/// What a periodic look at the interfaces means for the address in use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Recheck {
    /// Same address on the same interface: nothing to do.
    Unchanged,
    /// A different address or interface should be published now.
    Moved(InterfaceAddress),
    /// No address on the LAN any more.
    Gone,
}

/// Compare the address in use with the one [`choose`] picks now.
pub(crate) fn recheck(current: &InterfaceAddress, now: Option<InterfaceAddress>) -> Recheck {
    match now {
        None => Recheck::Gone,
        Some(now) if now.same_place(current) => Recheck::Unchanged,
        Some(now) => Recheck::Moved(now),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(interface: &str, index: u32, address: &str, prefix_len: u8) -> InterfaceAddress {
        InterfaceAddress {
            interface: interface.into(),
            index,
            address: address.parse().unwrap(),
            prefix_len,
        }
    }

    fn lan() -> Lan {
        Lan::new(Ipv4Addr::new(192, 0, 2, 0), 24).unwrap()
    }

    /// A Mac with a /32 alias listed before its DHCP lease on en0, plus
    /// loopback and a VPN interface.
    fn typical_mac() -> Vec<InterfaceAddress> {
        vec![
            entry("lo0", 1, "127.0.0.1", 8),
            entry("en0", 4, "192.0.2.2", 32),
            entry("en0", 4, "192.0.2.37", 24),
            entry("utun3", 9, "198.51.100.6", 32),
        ]
    }

    #[test]
    fn prefers_the_dhcp_lease_over_a_32_alias() {
        assert_eq!(
            choose(&typical_mac(), lan()),
            Some(entry("en0", 4, "192.0.2.37", 24))
        );
    }

    #[test]
    fn falls_back_to_any_address_inside() {
        let alias_only = vec![entry("en0", 4, "192.0.2.2", 32)];
        assert_eq!(choose(&alias_only, lan()), alias_only.first().cloned());
    }

    #[test]
    fn nothing_inside_is_none() {
        let elsewhere = vec![
            entry("lo0", 1, "127.0.0.1", 8),
            entry("utun3", 9, "198.51.100.6", 32),
        ];
        assert_eq!(choose(&elsewhere, lan()), None);
        assert_eq!(choose(&[], lan()), None);
    }

    #[test]
    fn ties_go_to_the_first_listed() {
        let two = vec![
            entry("en0", 4, "192.0.2.37", 24),
            entry("en7", 11, "192.0.2.60", 24),
        ];
        assert_eq!(choose(&two, lan()), two.first().cloned());
    }

    #[test]
    fn recheck_detects_changes() {
        let current = entry("en0", 4, "192.0.2.37", 24);
        assert_eq!(recheck(&current, Some(current.clone())), Recheck::Unchanged);
        let wider = entry("en0", 4, "192.0.2.37", 16);
        assert_eq!(recheck(&current, Some(wider)), Recheck::Unchanged);
        let new_lease = entry("en0", 4, "192.0.2.61", 24);
        assert_eq!(
            recheck(&current, Some(new_lease.clone())),
            Recheck::Moved(new_lease)
        );
        let elsewhere = entry("en7", 11, "192.0.2.37", 24);
        assert_eq!(
            recheck(&current, Some(elsewhere.clone())),
            Recheck::Moved(elsewhere)
        );
        assert_eq!(recheck(&current, None), Recheck::Gone);
    }
}
