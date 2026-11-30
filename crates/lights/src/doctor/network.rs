//! The Mac's place on the home LAN, probed without sending a packet: a UDP
//! `connect` only asks the kernel for a route, and the socket's local
//! address is then the Mac's address on that route.

use std::io;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};

use lights_core::control::Check;
use lights_core::home::{Bridge, Lan};

/// The bridge publishes its host name for whatever address the Mac has on
/// the home LAN now; it must have one.
pub fn lan_address(bridge: &Bridge) -> Check {
    let lan = bridge.lan();
    lan_address_check(address_toward(lan), lan, bridge.hostname())
}

/// The kernel has a route into the home LAN (bulbs and controllers are there).
pub fn lan_route(lan: Lan) -> Check {
    let (ok, detail) = match address_toward(lan) {
        Ok(local) => (true, format!("{} reachable from {local}", describe(lan))),
        Err(e) => (false, format!("no route to {}: {e}", describe(lan))),
    };
    Check {
        name: "lan-route".into(),
        ok,
        detail,
    }
}

/// The Mac's address on its route to the first host address of `lan`.
fn address_toward(lan: Lan) -> io::Result<IpAddr> {
    let network = u32::from(lan.network());
    let host = Ipv4Addr::from(network.checked_add(1).unwrap_or(network));
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.connect((host, 9))?;
    Ok(socket.local_addr()?.ip())
}

fn lan_address_check(found: io::Result<IpAddr>, lan: Lan, hostname: &str) -> Check {
    let (ok, detail) = match found {
        Ok(ip) if lan.contains(ip) => (
            true,
            format!("this Mac is {ip} on the LAN (advertised as {hostname})"),
        ),
        Ok(ip) => (
            false,
            format!("this Mac reaches {} from {ip}, outside it", describe(lan)),
        ),
        Err(e) => (false, format!("no route to {}: {e}", describe(lan))),
    };
    Check {
        name: "lan-address".into(),
        ok,
        detail,
    }
}

/// `192.0.2.0/24`.
pub fn describe(lan: Lan) -> String {
    format!("{}/{}", lan.network(), lan.prefix())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::example;

    #[test]
    fn lan_address_detail() {
        let home = example::home();
        let bridge = home.bridge();
        let check = |found| lan_address_check(found, bridge.lan(), bridge.hostname());
        let on_lan = check(Ok(IpAddr::from([192, 0, 2, 37])));
        assert_eq!(on_lan.name, "lan-address");
        assert!(on_lan.ok);
        assert_eq!(
            on_lan.detail,
            format!(
                "this Mac is 192.0.2.37 on the LAN (advertised as {})",
                bridge.hostname()
            )
        );
        let elsewhere = check(Ok(IpAddr::from([198, 51, 100, 7])));
        assert!(!elsewhere.ok);
        assert_eq!(
            elsewhere.detail,
            "this Mac reaches 192.0.2.0/24 from 198.51.100.7, outside it"
        );
        let none = check(Err(io::Error::from(io::ErrorKind::NetworkUnreachable)));
        assert!(!none.ok);
        assert!(none.detail.starts_with("no route to 192.0.2.0/24"));
    }
}
