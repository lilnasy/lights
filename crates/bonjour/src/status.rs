//! mDNSResponder's error codes (`kDNSServiceErr_*` in Apple's `dns_sd.h`)
//! as domain errors, and which of them retrying can fix.

use std::fmt;
use std::io;

const SERVICE_NOT_RUNNING: i32 = -65563;
const DEFUNCT_CONNECTION: i32 = -65569;
const POLICY_DENIED: i32 = -65570;
const NAME_CONFLICT: i32 = -65548;
const BAD_PARAM: i32 = -65540;
const BAD_FLAGS: i32 = -65543;
const INVALID: i32 = -65549;

/// Why mDNSResponder refused or dropped a registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DnsSdError {
    /// mDNSResponder is not running, restarted or dropped our connection.
    ServiceNotRunning(i32),
    /// Local Network privacy refused this process.
    PolicyDenied,
    /// Another responder already owns the name (we never auto-rename).
    NameConflict,
    /// The request itself is malformed; retrying cannot help.
    Rejected(i32),
    /// Any other code; retried.
    Other(i32),
}

/// `Ok` for `kDNSServiceErr_NoError`, otherwise the mapped error.
pub(crate) fn check(code: i32) -> Result<(), DnsSdError> {
    match code {
        0 => Ok(()),
        SERVICE_NOT_RUNNING | DEFUNCT_CONNECTION => Err(DnsSdError::ServiceNotRunning(code)),
        POLICY_DENIED => Err(DnsSdError::PolicyDenied),
        NAME_CONFLICT => Err(DnsSdError::NameConflict),
        BAD_PARAM | BAD_FLAGS | INVALID => Err(DnsSdError::Rejected(code)),
        other => Err(DnsSdError::Other(other)),
    }
}

impl DnsSdError {
    /// The same request will fail the same way, so stop instead of retrying.
    pub(crate) fn is_permanent(self) -> bool {
        matches!(self, Self::Rejected(_))
    }
}

impl fmt::Display for DnsSdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServiceNotRunning(code) => {
                write!(f, "mDNSResponder is not running or restarted ({code})")
            }
            Self::PolicyDenied => f.write_str(
                "Local Network privacy denied this process (kDNSServiceErr_PolicyDenied \
                 -65570); the daemon must run as root (a root LaunchDaemon; Apple TN3179 \
                 exempts root, and a LaunchDaemon with UserName was observed blocked)",
            ),
            Self::NameConflict => f.write_str(
                "the name is already taken on the network (kDNSServiceErr_NameConflict -65548)",
            ),
            Self::Rejected(code) => write!(f, "mDNSResponder rejected the request ({code})"),
            Self::Other(code) => write!(f, "mDNSResponder error {code}"),
        }
    }
}

impl std::error::Error for DnsSdError {}

impl From<DnsSdError> for io::Error {
    fn from(err: DnsSdError) -> Self {
        let kind = match err {
            DnsSdError::ServiceNotRunning(_) => io::ErrorKind::NotConnected,
            DnsSdError::PolicyDenied => io::ErrorKind::PermissionDenied,
            DnsSdError::NameConflict => io::ErrorKind::AddrInUse,
            DnsSdError::Rejected(_) => io::ErrorKind::InvalidInput,
            DnsSdError::Other(_) => io::ErrorKind::Other,
        };
        Self::new(kind, err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Codes from Apple's dns_sd.h (mDNSResponder), kDNSServiceErr_*.
    #[test]
    fn codes_map_to_domain_errors() {
        assert_eq!(check(0), Ok(()));
        assert_eq!(check(-65563), Err(DnsSdError::ServiceNotRunning(-65563)));
        assert_eq!(check(-65569), Err(DnsSdError::ServiceNotRunning(-65569)));
        assert_eq!(check(-65570), Err(DnsSdError::PolicyDenied));
        assert_eq!(check(-65548), Err(DnsSdError::NameConflict));
        assert_eq!(check(-65540), Err(DnsSdError::Rejected(-65540)));
        assert_eq!(check(-65543), Err(DnsSdError::Rejected(-65543)));
        assert_eq!(check(-65549), Err(DnsSdError::Rejected(-65549)));
        assert_eq!(check(-65537), Err(DnsSdError::Other(-65537)));
    }

    #[test]
    fn only_malformed_requests_are_permanent() {
        assert!(DnsSdError::Rejected(-65540).is_permanent());
        for retried in [
            DnsSdError::ServiceNotRunning(-65563),
            DnsSdError::PolicyDenied,
            DnsSdError::NameConflict,
            DnsSdError::Other(-65537),
        ] {
            assert!(!retried.is_permanent(), "{retried:?}");
        }
    }

    #[test]
    fn policy_denied_says_what_to_do() {
        let err = io::Error::from(DnsSdError::PolicyDenied);
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        let text = err.to_string();
        assert!(
            text.contains("Local Network") && text.contains("root"),
            "{text}"
        );
    }

    #[test]
    fn io_kinds() {
        let kind = |e: DnsSdError| io::Error::from(e).kind();
        assert_eq!(
            kind(DnsSdError::ServiceNotRunning(-65563)),
            io::ErrorKind::NotConnected
        );
        assert_eq!(kind(DnsSdError::NameConflict), io::ErrorKind::AddrInUse);
        assert_eq!(
            kind(DnsSdError::Rejected(-65540)),
            io::ErrorKind::InvalidInput
        );
    }
}
