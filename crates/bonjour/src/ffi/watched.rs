//! A dns_sd operation whose reply socket tokio's reactor watches.

use std::ffi::c_int;
use std::io;
use std::os::fd::{AsRawFd, RawFd};

use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

use super::dns_sd::{Handle, Reply};
use crate::status::DnsSdError;

/// Darwin `<sys/fcntl.h>` values.
const F_GETFL: c_int = 3;
const F_SETFL: c_int = 4;
const O_NONBLOCK: c_int = 0x0004;

#[link(name = "System")]
unsafe extern "C" {
    // Variadic, as in C: on Apple arm64 variadic arguments go on the stack.
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
}

/// An operation plus tokio's registration of its socket. The fields are
/// private so the two are only ever dropped together, socket first.
pub(crate) struct Watched<T> {
    // Declared before `op`: tokio deregisters the fd while it is still open.
    socket: AsyncFd<Socket>,
    op: T,
}

impl<T: AsRef<Handle> + AsMut<Handle>> Watched<T> {
    /// Make `op`'s socket non-blocking and register it with the current
    /// tokio runtime. Call once `op`'s setup calls are done: they may read
    /// their answers from this socket and expect it to block. (Later
    /// `DNSServiceUpdateRecord` calls get their answer on a separate socket.)
    pub(crate) fn new(op: T) -> io::Result<Self> {
        let fd = op.as_ref().socket();
        set_nonblocking(fd)?;
        // SAFETY: the fd is `op`'s socket, open until `op` is dropped; `op`
        // is dropped after `socket` (field order) and never separately (private
        // fields); `Socket::as_raw_fd` always returns that same fd.
        let socket = unsafe { AsyncFd::register_with_interest(Socket(fd), Interest::READABLE) }?;
        Ok(Self { socket, op })
    }

    /// The operation.
    pub(crate) fn op(&self) -> &T {
        &self.op
    }

    /// Wait until tokio reports the socket readable. The report may be
    /// spurious; [`Watched::process`] copes with that.
    pub(crate) async fn readable(&mut self) -> io::Result<()> {
        let mut ready = self.socket.readable().await?;
        // Cleared before `process` drains the socket, so a reply arriving
        // after the drain raises readiness again; if nothing was there,
        // clearing is exactly right too.
        ready.clear_ready();
        Ok(())
    }

    /// Handle whatever mDNSResponder sent. Never blocks: on an empty
    /// (non-blocking) socket dns_sd reads nothing, returns NoError, and the
    /// reply is unchanged.
    pub(crate) fn process(&mut self) -> Result<Reply, DnsSdError> {
        self.op.as_mut().process()
    }
}

/// Set `O_NONBLOCK`, so a spurious wake-up cannot block the runtime thread
/// inside `DNSServiceProcessResult` (dns_sd maps EWOULDBLOCK to NoError).
fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: F_GETFL takes no argument and only reads `fd`'s status flags;
    // `fd` is the live ref's socket, and a bad fd just returns -1.
    let flags = unsafe { fcntl(fd, F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: F_SETFL takes one int, passed variadically as fcntl expects;
    // it only changes the status flags of the same live fd.
    if unsafe { fcntl(fd, F_SETFL, flags | O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A socket owned (and closed) by a dns_sd ref.
struct Socket(RawFd);

impl AsRawFd for Socket {
    fn as_raw_fd(&self) -> RawFd {
        self.0
    }
}
