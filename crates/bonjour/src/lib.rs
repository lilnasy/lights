//! Bonjour advertisement through macOS's own mDNSResponder.
//!
//! Spec: `docs/research/bonjour.md`. A thin FFI to `dns_sd` (in libSystem,
//! so no SDK or framework is needed to link). The only `unsafe` code in the
//! workspace lives in this crate's `ffi` module. On other platforms
//! [`advertise`] validates its input, then logs and waits forever.
//!
//! PUBLIC CONTRACT (other crates depend on it; changes need the orchestrator):
//! [`Service`], [`HostPin`] (whose `lan` is a [`lights_domain::Lan`]),
//! [`Txt`], [`advertise`].

use std::io;

use lights_domain::Lan;
use tokio::sync::watch;

// Pure parts, unit-tested everywhere but only driven by the macOS event loop.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "used by the macOS event loop only")
)]
mod backoff;
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "used by the macOS event loop only")
)]
mod endpoint;
mod log;
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "used by the macOS event loop only")
)]
mod membership;
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "used by the macOS event loop only")
)]
mod plan;
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "used by the macOS event loop only")
)]
mod status;
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "used by the macOS event loop only")
)]
mod txt;

#[cfg(target_os = "macos")]
mod ffi;
#[cfg(target_os = "macos")]
mod mac;

/// TXT record key/value pairs, in order.
pub type Txt = Vec<(String, String)>;

/// A service to advertise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    /// Instance name, e.g. `Example Bridge`.
    pub instance: String,
    /// Service type, e.g. `_hap._tcp`.
    pub service_type: String,
    /// TCP port.
    pub port: u16,
    /// Publish this host name for the Mac's address on the LAN and point the
    /// service at it, instead of the Mac's own name (which would carry every
    /// address it has: VPN interfaces, IPv6, aliases).
    pub host: Option<HostPin>,
}

/// A host name to publish alongside the service. It resolves (A record,
/// IPv4 only) to the Mac's current address on `lan`, re-checked every 30 s
/// and republished when the address or its interface changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPin {
    /// Fully qualified, e.g. `example-bridge.local.`.
    pub hostname: String,
    /// The home network, e.g. `192.0.2.0/24`. If the Mac has several
    /// addresses on it, one whose netmask matches the LAN's prefix (the DHCP
    /// lease) wins over others such as a /32 alias.
    pub lan: Lan,
}

/// Advertise `service` until an unrecoverable error, republishing the TXT
/// record whenever `txt` changes and re-registering if mDNSResponder restarts.
///
/// Unrecoverable means the input itself is invalid (a name with a NUL byte,
/// a TXT entry over 255 bytes, a request mDNSResponder calls malformed).
/// Everything else — mDNSResponder restarting, a name conflict, Local Network
/// privacy refusing us, no address on the pinned LAN yet — is logged and
/// retried with capped backoff. If the `txt` sender is dropped, the last TXT
/// stays published.
pub async fn advertise(service: Service, txt: watch::Receiver<Txt>) -> io::Result<()> {
    let plan = plan::Plan::new(&service)?;
    txt::TxtRecord::encode(&txt.borrow())?;
    platform(plan, txt).await
}

#[cfg(target_os = "macos")]
async fn platform(plan: plan::Plan, txt: watch::Receiver<Txt>) -> io::Result<()> {
    mac::advertise(plan, txt).await
}

#[cfg(not(target_os = "macos"))]
async fn platform(plan: plan::Plan, txt: watch::Receiver<Txt>) -> io::Result<()> {
    log::line(format_args!(
        "{}: not advertised, Bonjour registration needs macOS",
        plan.label()
    ));
    let _keep = txt;
    std::future::pending().await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> Service {
        Service {
            instance: "lights test".into(),
            service_type: "_lightstest._tcp".into(),
            port: 9,
            host: None,
        }
    }

    #[tokio::test]
    async fn invalid_txt_is_an_immediate_error() {
        let (_tx, rx) = watch::channel(vec![("k".repeat(300), String::new())]);
        let err = advertise(service(), rx).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn invalid_service_is_an_immediate_error() {
        let (_tx, rx) = watch::channel(Txt::new());
        let bad = Service {
            instance: "nul\0".into(),
            ..service()
        };
        let err = advertise(bad, rx).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn elsewhere_it_waits_forever() {
        use std::time::Duration;

        let (_tx, rx) = watch::channel(vec![("a".into(), "b".into())]);
        let waited =
            tokio::time::timeout(Duration::from_millis(50), advertise(service(), rx)).await;
        assert!(waited.is_err(), "advertise returned instead of waiting");
    }
}
