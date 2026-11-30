//! `dns_sd` (in libSystem): register a service, a host record, update TXT.

use std::cell::Cell;
use std::ffi::{c_char, c_int, c_void};
use std::os::fd::RawFd;
use std::ptr::{self, NonNull};

use crate::endpoint::InterfaceAddress;
use crate::plan::{HostPlan, Plan};
use crate::status::{self, DnsSdError};
use crate::txt::TxtRecord;

/// `DNSServiceRef`: one connection to mDNSResponder.
type ServiceRef = *mut c_void;
/// `DNSRecordRef`: a record registered on a connection, freed with it.
type RecordRef = *mut c_void;
/// `DNSServiceRegisterReply`.
type RegisterReply =
    extern "C" fn(ServiceRef, u32, i32, *const c_char, *const c_char, *const c_char, *mut c_void);
/// `DNSServiceRegisterRecordReply`.
type RecordReply = extern "C" fn(ServiceRef, RecordRef, u32, i32, *mut c_void);

/// `kDNSServiceFlagsAdd`: in a register reply, the service is live.
const FLAG_ADD: u32 = 0x2;
/// `kDNSServiceFlagsNoAutoRename`: a name clash is an error, not a rename.
const FLAG_NO_AUTO_RENAME: u32 = 0x8;
/// `kDNSServiceFlagsUnique`: probe for the host name; a clash is reported.
const FLAG_UNIQUE: u32 = 0x20;
const RR_TYPE_A: u16 = 1;
const RR_CLASS_IN: u16 = 1;
/// An A record's rdata is the 4-byte address.
const A_RDATA_LEN: u16 = 4;
/// RFC 6762 §10: host records carry a 120 s TTL.
const HOST_TTL: u32 = 120;

#[link(name = "System")]
unsafe extern "C" {
    fn DNSServiceCreateConnection(sd: *mut ServiceRef) -> i32;
    fn DNSServiceRegisterRecord(
        sd: ServiceRef,
        record: *mut RecordRef,
        flags: u32,
        interface: u32,
        fullname: *const c_char,
        rrtype: u16,
        rrclass: u16,
        rdlen: u16,
        rdata: *const c_void,
        ttl: u32,
        callback: RecordReply,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceRegister(
        sd: *mut ServiceRef,
        flags: u32,
        interface: u32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        host: *const c_char,
        port_be: u16,
        txt_len: u16,
        txt: *const c_void,
        callback: RegisterReply,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceUpdateRecord(
        sd: ServiceRef,
        record: RecordRef,
        flags: u32,
        rdlen: u16,
        rdata: *const c_void,
        ttl: u32,
    ) -> i32;
    fn DNSServiceRefSockFD(sd: ServiceRef) -> c_int;
    fn DNSServiceProcessResult(sd: ServiceRef) -> i32;
    fn DNSServiceRefDeallocate(sd: ServiceRef);
}

/// What mDNSResponder last reported for an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// Nothing yet (still probing).
    Waiting,
    /// Live on the network.
    Registered,
    /// mDNSResponder removed a registration it had confirmed.
    Withdrawn,
    /// mDNSResponder reported a failure.
    Failed(DnsSdError),
}

/// An owned `DNSServiceRef` and the reply cell its callbacks write to.
pub(crate) struct Handle {
    raw: ServiceRef,
    reply: NonNull<Cell<Reply>>,
}

// SAFETY: a DNSServiceRef has no thread affinity; dns_sd only requires that
// calls on one ref never overlap. `Handle` is not `Sync` (it holds raw
// pointers), so it is used from one thread at a time.
unsafe impl Send for Handle {}

impl Handle {
    /// No ref yet; the reply cell is heap-allocated so its address is stable
    /// for the callbacks however the `Handle` moves.
    fn new() -> Self {
        let reply = Box::leak(Box::new(Cell::new(Reply::Waiting)));
        Self {
            raw: ptr::null_mut(),
            reply: NonNull::from(reply),
        }
    }

    fn context(&self) -> *mut c_void {
        self.reply.as_ptr().cast()
    }

    /// Keep the ref a constructor wrote, or forget it if the call failed.
    fn adopt(mut self, code: i32) -> Result<Self, DnsSdError> {
        if let Err(err) = status::check(code) {
            // dns_sd leaves no ref on failure; never deallocate whatever is there.
            self.raw = ptr::null_mut();
            return Err(err);
        }
        Ok(self)
    }

    /// The socket mDNSResponder replies on; it stays open until `drop`.
    pub(super) fn socket(&self) -> RawFd {
        // SAFETY: `raw` is a live ref (`HostRecord`/`ServiceRecord` only exist
        // after `adopt` succeeded).
        unsafe { DNSServiceRefSockFD(self.raw) }
    }

    /// Read mDNSResponder's replies, run the callbacks, return the latest
    /// reply. An error means the connection itself is gone. On a
    /// non-blocking socket with nothing waiting, dns_sd returns NoError at
    /// once and the reply is unchanged.
    pub(super) fn process(&mut self) -> Result<Reply, DnsSdError> {
        // SAFETY: `raw` is live; the callbacks it runs only write to
        // `self.reply`, which outlives the ref.
        status::check(unsafe { DNSServiceProcessResult(self.raw) })?;
        // SAFETY: `reply` is the live allocation from `new`, freed only in
        // `drop`; `Cell` permits the shared access the callbacks also use.
        Ok(unsafe { self.reply.as_ref() }.get())
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `raw` came from a successful dns_sd call and is
            // deallocated exactly once, here.
            unsafe { DNSServiceRefDeallocate(self.raw) };
        }
        // SAFETY: `reply` came from `Box::leak` in `new`; the ref is gone, so
        // no callback can reach it any more.
        drop(unsafe { Box::from_raw(self.reply.as_ptr()) });
    }
}

/// A unique A record (host name → IPv4 address) on its own connection.
pub(crate) struct HostRecord(Handle);

impl HostRecord {
    /// Publish `host` → `at.address`, on `at`'s interface only.
    pub(crate) fn publish(host: &HostPlan, at: &InterfaceAddress) -> Result<Self, DnsSdError> {
        let mut handle = Handle::new();
        // SAFETY: `handle.raw` is a valid out-pointer.
        let code = unsafe { DNSServiceCreateConnection(&mut handle.raw) };
        let handle = handle.adopt(code)?;
        let rdata = at.address.octets();
        let mut record: RecordRef = ptr::null_mut();
        // SAFETY: `handle.raw` is a live connection; the name and rdata are
        // valid for the call (dns_sd copies them); the record ref is owned by
        // the connection; the context cell outlives the connection.
        let code = unsafe {
            DNSServiceRegisterRecord(
                handle.raw,
                &mut record,
                FLAG_UNIQUE,
                at.index,
                host.name().as_ptr(),
                RR_TYPE_A,
                RR_CLASS_IN,
                A_RDATA_LEN,
                rdata.as_ptr().cast(),
                HOST_TTL,
                on_record,
                handle.context(),
            )
        };
        status::check(code)?;
        Ok(Self(handle))
    }
}

/// A registered service instance.
pub(crate) struct ServiceRecord(Handle);

impl ServiceRecord {
    /// Register `plan` with `txt` on interface `interface` (0 = all),
    /// pointing at the plan's pinned host name if it has one.
    pub(crate) fn register(
        plan: &Plan,
        interface: u32,
        txt: &TxtRecord,
    ) -> Result<Self, DnsSdError> {
        let mut handle = Handle::new();
        let context = handle.context();
        let host = plan.host().map_or(ptr::null(), |host| host.name().as_ptr());
        // SAFETY: `handle.raw` is a valid out-pointer; every string and the
        // TXT bytes are valid for the call (dns_sd copies them into its
        // request); the context cell outlives the ref.
        let code = unsafe {
            DNSServiceRegister(
                &mut handle.raw,
                FLAG_NO_AUTO_RENAME,
                interface,
                plan.instance().as_ptr(),
                plan.service_type().as_ptr(),
                ptr::null(),
                host,
                plan.port().to_be(),
                txt.size(),
                txt.as_bytes().as_ptr().cast(),
                on_register,
                context,
            )
        };
        handle.adopt(code).map(Self)
    }

    /// Replace the service's TXT record.
    pub(crate) fn update_txt(&self, txt: &TxtRecord) -> Result<(), DnsSdError> {
        // SAFETY: the ref is live; a null record ref selects the service's own
        // TXT record; the bytes are valid for the call.
        let code = unsafe {
            DNSServiceUpdateRecord(
                self.0.raw,
                ptr::null_mut(),
                0,
                txt.size(),
                txt.as_bytes().as_ptr().cast(),
                0,
            )
        };
        status::check(code)
    }
}

impl AsRef<Handle> for HostRecord {
    fn as_ref(&self) -> &Handle {
        &self.0
    }
}

impl AsRef<Handle> for ServiceRecord {
    fn as_ref(&self) -> &Handle {
        &self.0
    }
}

impl AsMut<Handle> for HostRecord {
    fn as_mut(&mut self) -> &mut Handle {
        &mut self.0
    }
}

impl AsMut<Handle> for ServiceRecord {
    fn as_mut(&mut self) -> &mut Handle {
        &mut self.0
    }
}

extern "C" fn on_register(
    _: ServiceRef,
    flags: u32,
    code: i32,
    _: *const c_char,
    _: *const c_char,
    _: *const c_char,
    context: *mut c_void,
) {
    let reply = match status::check(code) {
        Err(err) => Reply::Failed(err),
        Ok(()) if flags & FLAG_ADD != 0 => Reply::Registered,
        Ok(()) => Reply::Withdrawn,
    };
    store(context, reply);
}

extern "C" fn on_record(_: ServiceRef, _: RecordRef, _: u32, code: i32, context: *mut c_void) {
    store(
        context,
        status::check(code).map_or_else(Reply::Failed, |()| Reply::Registered),
    );
}

/// Record a callback's reply; the first failure sticks.
fn store(context: *mut c_void, reply: Reply) {
    // SAFETY: `context` is the reply cell of the `Handle` whose ref is being
    // processed on this thread; it outlives the ref.
    let Some(cell) = (unsafe { context.cast::<Cell<Reply>>().as_ref() }) else {
        return;
    };
    if !matches!(cell.get(), Reply::Failed(_)) {
        cell.set(reply);
    }
}
