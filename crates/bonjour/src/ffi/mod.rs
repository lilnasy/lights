//! The libSystem calls this crate needs — `dns_sd`, the interface address
//! list, one socket option — and tokio's fd registration, wrapped so the
//! rest of the crate is safe.
//!
//! The only module in the workspace allowed `unsafe`; every block says why it
//! is sound. Each wrapper owns its `DNSServiceRef`: dropping it deallocates
//! the ref, which closes its socket and withdraws what it registered.
#![allow(unsafe_code)]

mod dns_sd;
mod interfaces;
mod sockopt;
mod watched;

pub(crate) use dns_sd::{Handle, HostRecord, Reply, ServiceRecord};
pub(crate) use interfaces::ipv4_addresses;
pub(crate) use sockopt::set_ip_options;
pub(crate) use watched::Watched;
