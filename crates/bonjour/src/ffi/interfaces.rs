//! The Mac's IPv4 addresses with their interfaces and netmasks
//! (`getifaddrs`), so the host record can follow the DHCP lease and is
//! published only on the interface that holds it — never on a VPN interface.

use std::ffi::{CStr, c_char, c_int, c_uint};
use std::io;
use std::net::Ipv4Addr;
use std::ptr;

use crate::endpoint::InterfaceAddress;

/// `AF_INET` on Darwin.
const AF_INET: u8 = 2;
/// `IFF_UP`.
const IFF_UP: c_uint = 0x1;
/// In a `sockaddr_in`, the address starts after len, family and port.
const SIN_ADDR_OFFSET: usize = 4;

/// Prefix of Darwin's `struct ifaddrs`; only ever read through a pointer.
#[repr(C)]
struct IfAddrs {
    ifa_next: *const IfAddrs,
    ifa_name: *const c_char,
    ifa_flags: c_uint,
    ifa_addr: *const SockAddr,
    ifa_netmask: *const SockAddr,
}

/// Prefix of Darwin's `struct sockaddr`.
#[repr(C)]
struct SockAddr {
    sa_len: u8,
    sa_family: u8,
}

#[link(name = "System")]
unsafe extern "C" {
    fn getifaddrs(list: *mut *mut IfAddrs) -> c_int;
    fn freeifaddrs(list: *mut IfAddrs);
    fn if_nametoindex(name: *const c_char) -> c_uint;
}

/// Every IPv4 address on an interface that is up, in the OS's order.
pub(crate) fn ipv4_addresses() -> io::Result<Vec<InterfaceAddress>> {
    let mut list: *mut IfAddrs = ptr::null_mut();
    // SAFETY: `list` is a valid out-pointer.
    if unsafe { getifaddrs(&mut list) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut found = Vec::new();
    let mut cursor: *const IfAddrs = list;
    // SAFETY: getifaddrs returns a NULL-terminated list that stays valid
    // until the freeifaddrs below.
    while let Some(entry) = unsafe { cursor.as_ref() } {
        found.extend(describe(entry));
        cursor = entry.ifa_next;
    }
    // SAFETY: `list` came from a successful getifaddrs and is freed once,
    // after its last use.
    unsafe { freeifaddrs(list) };
    Ok(found)
}

/// The entry as an [`InterfaceAddress`], if it is IPv4 on an interface that
/// is up and has an index.
fn describe(entry: &IfAddrs) -> Option<InterfaceAddress> {
    if entry.ifa_flags & IFF_UP == 0 {
        return None;
    }
    // SAFETY: `ifa_addr` is null or points to a sockaddr owned by the list.
    let addr = unsafe { entry.ifa_addr.as_ref() }?;
    if addr.sa_family != AF_INET {
        return None;
    }
    // The netmask's family is often left unset; it belongs to this address.
    // SAFETY: as for `ifa_addr`.
    let mask = unsafe { entry.ifa_netmask.as_ref() }.map_or(0, |mask| u32::from(octets(mask)));
    // SAFETY: `ifa_name` is a NUL-terminated string owned by the list.
    let (name, index) = unsafe {
        (
            CStr::from_ptr(entry.ifa_name),
            if_nametoindex(entry.ifa_name),
        )
    };
    (index != 0).then(|| InterfaceAddress {
        interface: name.to_string_lossy().into_owned(),
        index,
        address: octets(addr),
        prefix_len: u8::try_from(mask.leading_ones()).unwrap_or(32),
    })
}

/// The IPv4 address in a `sockaddr_in`, reading only the bytes its `sa_len`
/// covers: Darwin shortens netmask sockaddrs, and anything past `sa_len` is
/// uninitialised. Missing bytes are zero.
fn octets(sockaddr: &SockAddr) -> Ipv4Addr {
    let present = usize::from(sockaddr.sa_len).saturating_sub(SIN_ADDR_OFFSET);
    let base = ptr::from_ref(sockaddr).cast::<u8>();
    let mut octets = [0u8; 4];
    for (offset, octet) in (SIN_ADDR_OFFSET..).zip(octets.iter_mut().take(present)) {
        // SAFETY: `offset < sa_len`, so the byte is inside the sockaddr the
        // list owns, and initialised.
        *octet = unsafe { base.add(offset).read() };
    }
    Ipv4Addr::from(octets)
}
