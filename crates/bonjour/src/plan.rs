//! A [`Service`] checked once and converted into the C strings dns_sd takes,
//! so a bad name is an error up front rather than a retry loop.

use std::ffi::{CStr, CString};
use std::io;

use lights_domain::Lan;

use crate::{HostPin, Service};

/// A DNS label (the instance name) is at most 63 bytes (RFC 1035 §2.3.4).
const MAX_LABEL: usize = 63;

/// What to register, validated.
#[derive(Debug)]
pub(crate) struct Plan {
    label: String,
    instance: CString,
    service_type: CString,
    port: u16,
    host: Option<HostPlan>,
}

/// The host record to publish, validated.
#[derive(Debug)]
pub(crate) struct HostPlan {
    name: CString,
    lan: Lan,
}

impl Plan {
    /// Validate `service`: non-empty names without NUL bytes, an instance name
    /// that fits one DNS label, and a non-zero port.
    pub(crate) fn new(service: &Service) -> io::Result<Self> {
        if service.instance.len() > MAX_LABEL {
            return Err(invalid("instance name is longer than 63 bytes"));
        }
        if service.port == 0 {
            return Err(invalid("port 0 cannot be advertised"));
        }
        Ok(Self {
            label: format!("{}.{}", service.instance, service.service_type),
            instance: c_text(&service.instance, "instance name")?,
            service_type: c_text(&service.service_type, "service type")?,
            port: service.port,
            host: service.host.as_ref().map(HostPlan::new).transpose()?,
        })
    }

    /// `instance.type`, for log lines.
    pub(crate) fn label(&self) -> &str {
        &self.label
    }

    /// The instance name.
    pub(crate) fn instance(&self) -> &CStr {
        &self.instance
    }

    /// The service type, e.g. `_hap._tcp`.
    pub(crate) fn service_type(&self) -> &CStr {
        &self.service_type
    }

    /// The TCP port, in host byte order.
    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// The pinned host record, if any.
    pub(crate) fn host(&self) -> Option<&HostPlan> {
        self.host.as_ref()
    }
}

impl HostPlan {
    fn new(pin: &HostPin) -> io::Result<Self> {
        Ok(Self {
            name: c_text(&pin.hostname, "host name")?,
            lan: pin.lan,
        })
    }

    /// The fully qualified host name.
    pub(crate) fn name(&self) -> &CStr {
        &self.name
    }

    /// The LAN the host name resolves into.
    pub(crate) fn lan(&self) -> Lan {
        self.lan
    }
}

fn c_text(text: &str, what: &str) -> io::Result<CString> {
    if text.is_empty() {
        return Err(invalid(&format!("{what} is empty")));
    }
    CString::new(text).map_err(|_| invalid(&format!("{what} contains a NUL byte")))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_owned())
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn lan() -> Lan {
        Lan::new(Ipv4Addr::new(192, 0, 2, 0), 24).unwrap()
    }

    fn service() -> Service {
        Service {
            instance: "lights test".into(),
            service_type: "_lightstest._tcp".into(),
            port: 51826,
            host: Some(HostPin {
                hostname: "lightstest.local.".into(),
                lan: lan(),
            }),
        }
    }

    #[test]
    fn converts_a_valid_service() {
        let plan = Plan::new(&service()).unwrap();
        assert_eq!(plan.label(), "lights test._lightstest._tcp");
        assert_eq!(plan.instance(), c"lights test");
        assert_eq!(plan.service_type(), c"_lightstest._tcp");
        assert_eq!(plan.port(), 51826);
        let host = plan.host().unwrap();
        assert_eq!(host.name(), c"lightstest.local.");
        assert_eq!(host.lan(), lan());
    }

    #[test]
    fn rejects_bad_input() {
        let cases = [
            Service {
                instance: "x".repeat(64),
                ..service()
            },
            Service {
                instance: String::new(),
                ..service()
            },
            Service {
                service_type: "_a\0._tcp".into(),
                ..service()
            },
            Service {
                port: 0,
                ..service()
            },
            Service {
                host: Some(HostPin {
                    hostname: String::new(),
                    lan: lan(),
                }),
                ..service()
            },
        ];
        for case in cases {
            let err = Plan::new(&case).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{case:?}");
        }
    }

    #[test]
    fn instance_may_fill_one_label() {
        let fits = Service {
            instance: "x".repeat(63),
            ..service()
        };
        assert!(Plan::new(&fits).is_ok());
    }
}
