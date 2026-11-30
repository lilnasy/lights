//! The seam between this server and `lights-hap-pairing`.
//!
//! The router talks to a [`Pairer`] and the transport to a [`Framing`], so
//! the HTTP, routing, JSON and event layers run in tests over a plaintext
//! framing with a fake pairer. Production wires in [`Handshake`] and
//! [`Cipher`] through [`Hooks::production`].

use std::io;
use std::path::PathBuf;

use lights_hap_pairing::{
    BadFrame, Cipher, Controller, Handshake, PairingsReply, SetupReply, Store, pairings,
};

use crate::connection::Limits;

/// Frame codec of a verified session.
pub(crate) trait Framing: Send {
    /// Frame (and encrypt) outgoing bytes.
    fn seal(&mut self, plaintext: &[u8]) -> Vec<u8>;
    /// Remove every complete frame at the front of `buffer` and return its
    /// plaintext; `Ok(None)` until a frame is complete.
    fn open(&mut self, buffer: &mut Vec<u8>) -> Result<Option<Vec<u8>>, BadFrame>;
}

impl Framing for Cipher {
    fn seal(&mut self, plaintext: &[u8]) -> Vec<u8> {
        Cipher::seal(self, plaintext)
    }

    fn open(&mut self, buffer: &mut Vec<u8>) -> Result<Option<Vec<u8>>, BadFrame> {
        Cipher::open(self, buffer)
    }
}

/// A finished pair-verify: the connection's framing and who verified.
pub(crate) struct Upgrade {
    /// Framing for everything after the M4 response.
    pub framing: Box<dyn Framing>,
    /// The verified controller.
    pub controller: Controller,
}

/// Result of one `/pair-verify` step.
pub(crate) struct VerifyStep {
    /// TLV8 response body, sent with the connection's current framing.
    pub response: Vec<u8>,
    /// Set when verification finished.
    pub upgrade: Option<Upgrade>,
}

/// One connection's pairing protocol.
pub(crate) trait Pairer: Send {
    /// One `/pair-setup` step.
    fn setup(&mut self, store: &mut Store, body: &[u8]) -> SetupReply;
    /// One `/pair-verify` step.
    fn verify(&mut self, store: &Store, body: &[u8]) -> VerifyStep;
    /// A `/pairings` request from a verified `controller`.
    fn pairings(
        &mut self,
        store: &mut Store,
        controller: &Controller,
        body: &[u8],
    ) -> PairingsReply;
}

impl Pairer for Handshake {
    fn setup(&mut self, store: &mut Store, body: &[u8]) -> SetupReply {
        self.pair_setup(store, body)
    }

    fn verify(&mut self, store: &Store, body: &[u8]) -> VerifyStep {
        let reply = self.pair_verify(store, body);
        VerifyStep {
            response: reply.response,
            upgrade: reply.verified.map(|verified| Upgrade {
                framing: Box::new(verified.cipher),
                controller: verified.controller,
            }),
        }
    }

    fn pairings(
        &mut self,
        store: &mut Store,
        controller: &Controller,
        body: &[u8],
    ) -> PairingsReply {
        pairings(store, controller, body)
    }
}

/// Makes each new connection's [`Pairer`].
pub(crate) type NewPairer = Box<dyn Fn() -> Box<dyn Pairer> + Send + Sync>;
/// Saves the store after a change.
pub(crate) type Persist = Box<dyn Fn(&Store) -> io::Result<()> + Send + Sync>;

/// What the server depends on beyond its inputs: pairing, persistence and
/// connection timing (all replaced in tests).
pub(crate) struct Hooks {
    /// Per-connection pairing protocol.
    pub new_pairer: NewPairer,
    /// Store persistence.
    pub persist: Persist,
    /// Connection deadlines.
    pub limits: Limits,
}

impl Hooks {
    /// `lights-hap-pairing`, saving to `store_path`.
    pub(crate) fn production(store_path: PathBuf) -> Self {
        Self {
            new_pairer: Box::new(|| Box::new(Handshake::default())),
            persist: Box::new(move |store| store.save(&store_path)),
            limits: Limits::default(),
        }
    }
}
