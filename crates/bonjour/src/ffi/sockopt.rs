//! `setsockopt(IP_OPTIONS)`, which socket2 does not expose: the mDNS
//! membership report needs it to carry the Router Alert option.

use std::ffi::{c_int, c_void};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};

/// Darwin `<netinet/in.h>` values.
const IPPROTO_IP: c_int = 0;
const IP_OPTIONS: c_int = 1;

#[link(name = "System")]
unsafe extern "C" {
    // `socklen_t` is `__uint32_t` on Darwin.
    fn setsockopt(
        socket: c_int,
        level: c_int,
        name: c_int,
        value: *const c_void,
        len: u32,
    ) -> c_int;
}

/// Put `options` (raw IPv4 header options, padded to a multiple of 4 bytes)
/// in the header of every packet `socket` sends.
pub(crate) fn set_ip_options(socket: BorrowedFd<'_>, options: &[u8]) -> io::Result<()> {
    let len = u32::try_from(options.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "IP options too long"))?;
    // SAFETY: `socket` is an open descriptor for the whole borrow; the
    // pointer and length describe `options`, which the kernel only copies in
    // during the call.
    let code = unsafe {
        setsockopt(
            socket.as_raw_fd(),
            IPPROTO_IP,
            IP_OPTIONS,
            options.as_ptr().cast(),
            len,
        )
    };
    if code != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
