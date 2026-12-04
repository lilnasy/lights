//! HomeKit Accessory Protocol pairing, accessory side.
//!
//! Spec: `docs/research/hap.md` (and pyhap's `hap_handler.py` for behaviour
//! Apple controllers rely on). Covers the bridge's long-term identity, the
//! stored controller pairings, the three pairing endpoints (`/pair-setup`,
//! `/pair-verify`, `/pairings`) and the encrypted frame cipher that a
//! successful pair-verify installs on a connection.
//!
//! Transport-free: every function takes request bytes and returns response
//! bytes. `lights-hap-server` owns sockets and HTTP.
//!
//! PUBLIC CONTRACT (other crates depend on it; changes need the orchestrator):
//! [`Identity`], [`Pairing`], [`Store`] (its `save` writes a fresh file,
//! made with `create_new`, and gives it to the owner of the directory it is
//! saved in through its own descriptor, before the rename, when that owner
//! is not the process's), [`Handshake`], [`SetupReply`], [`VerifyReply`],
//! [`Verified`], [`Controller`], [`Cipher`], [`BadFrame`], [`pairings`],
//! [`PairingsReply`], [`TlvError`], [`refusal`].

use std::fmt;
use std::io;
use std::path::Path;

mod cipher;
mod crypto;
mod encoding;
mod identity;
mod ids;
mod pairings;
mod setup;
mod srp;
mod store;
mod tlv8;
mod verify;

#[cfg(test)]
mod e2e_tests;
#[cfg(test)]
mod testing;

/// The bridge's long-term identity. Losing it means re-pairing every home.
#[derive(Clone)]
pub struct Identity {
    /// Pairing identifier and Bonjour `id`, exactly as served: `1A:2B:3C:4D:5E:6F`.
    pub device_id: String,
    /// Ed25519 secret seed (LTSK). Never log it.
    seed: [u8; 32],
    /// Setup code for pair-setup, `XXX-XX-XXX`.
    pub setup_code: String,
    /// Four-character setup id, used for the Bonjour `sh` hash and the QR URI.
    pub setup_id: String,
}

/// Prints the device id only.
impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

impl Identity {
    /// An existing identity, e.g. imported from Home Assistant.
    pub fn from_seed(
        device_id: String,
        seed: [u8; 32],
        setup_code: String,
        setup_id: String,
    ) -> Self {
        Self {
            device_id,
            seed,
            setup_code,
            setup_id,
        }
    }

    /// A fresh random identity (new device id, key, setup code and setup id).
    pub fn generate() -> io::Result<Self> {
        identity::generate()
    }

    /// The Ed25519 public key (LTPK).
    pub fn public_key(&self) -> [u8; 32] {
        identity::public_key(&self.seed)
    }

    /// Bonjour TXT `sh`: base64 of the first 4 bytes of SHA-512(setup id ‖ device id).
    pub fn setup_hash(&self) -> String {
        identity::setup_hash(self)
    }

    /// `X-HM://...` setup payload for a QR code, for `category` (2 = bridge).
    pub fn setup_uri(&self, category: u8) -> String {
        identity::setup_uri(self, category)
    }
}

/// A paired controller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pairing {
    /// The controller's pairing identifier exactly as it sent it
    /// (Apple sends a 36-byte uppercase UUID string).
    pub id: String,
    /// Its Ed25519 long-term public key.
    pub public_key: [u8; 32],
    /// Admins may add and remove pairings.
    pub admin: bool,
}

/// Everything that must survive restarts. Saved as JSON, mode 0600.
#[derive(Clone, Debug)]
pub struct Store {
    /// The bridge identity.
    pub identity: Identity,
    /// Paired controllers. Empty means unpaired (Bonjour `sf=1`).
    pub pairings: Vec<Pairing>,
    /// Bonjour `c#`; bumped whenever the accessory database changes.
    pub config_number: u32,
    /// Hash of the accessory database `config_number` was last bumped for.
    pub config_hash: String,
}

impl Store {
    /// Read a store written by [`Store::save`].
    pub fn load(path: &Path) -> io::Result<Self> {
        store::load(path)
    }

    /// Write atomically (temp file + rename), mode 0600, owned by the owner
    /// of the directory it is saved in. The temp file is always new
    /// (`create_new`); when the directory's owner is not this process (root
    /// saving in a user's directory), the new file is handed over through
    /// its own descriptor before the rename. The owner of an existing file,
    /// or of anything at either name, is never changed.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        store::save(self, path)
    }

    /// At least one controller is paired.
    pub fn is_paired(&self) -> bool {
        !self.pairings.is_empty()
    }
}

/// Per-connection pairing state (pair-setup and pair-verify are multi-step).
#[derive(Debug, Default)]
pub struct Handshake {
    setup: setup::Setup,
    verify: verify::Verify,
}

/// Result of one `/pair-setup` step.
#[derive(Debug)]
pub struct SetupReply {
    /// TLV8 response body.
    pub response: Vec<u8>,
    /// A new controller was paired and `store` changed: save it, update Bonjour.
    pub paired: bool,
}

/// Result of one `/pair-verify` step.
#[derive(Debug)]
pub struct VerifyReply {
    /// TLV8 response body, sent in plaintext.
    pub response: Vec<u8>,
    /// Set after the final step succeeds: encrypt everything after `response`.
    pub verified: Option<Verified>,
}

/// A verified controller session.
#[derive(Debug)]
pub struct Verified {
    /// The connection's frame cipher from now on.
    pub cipher: Cipher,
    /// Which controller verified.
    pub controller: Controller,
}

/// The controller on a verified connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Controller {
    /// Its pairing identifier, exactly as stored in [`Store::pairings`].
    pub id: String,
    /// Whether that pairing is an admin.
    pub admin: bool,
}

impl Handshake {
    /// Handle one `/pair-setup` request. Refuses (kTLVError_Unavailable)
    /// when `store` is already paired.
    pub fn pair_setup(&mut self, store: &mut Store, body: &[u8]) -> SetupReply {
        setup::step(&mut self.setup, store, body, &setup::fresh_secrets)
    }

    /// Handle one `/pair-verify` request.
    pub fn pair_verify(&mut self, store: &Store, body: &[u8]) -> VerifyReply {
        verify::step(&mut self.verify, store, body, &crypto::random::<32>)
    }
}

/// HAP's ChaCha20-Poly1305 framing for one verified connection.
#[derive(Debug)]
pub struct Cipher {
    outbound: cipher::Direction,
    inbound: cipher::Direction,
}

/// A frame failed authentication: close the connection.
#[derive(Debug, PartialEq, Eq)]
pub struct BadFrame;

impl Cipher {
    /// Encrypt `plaintext` into one or more frames (≤ 1024 bytes each).
    pub fn seal(&mut self, plaintext: &[u8]) -> Vec<u8> {
        cipher::seal(&mut self.outbound, plaintext)
    }

    /// Decrypt and remove every complete frame at the front of `buffer`.
    /// Returns `Ok(None)` when no complete frame is buffered yet.
    pub fn open(&mut self, buffer: &mut Vec<u8>) -> Result<Option<Vec<u8>>, BadFrame> {
        cipher::open(&mut self.inbound, buffer)
    }
}

/// Result of a `/pairings` request.
#[derive(Debug)]
pub struct PairingsReply {
    /// TLV8 response body.
    pub response: Vec<u8>,
    /// `store` changed: save it, update Bonjour.
    pub changed: bool,
    /// Pairings removed: close their connections.
    pub removed: Vec<String>,
}

/// Handle a `/pairings` request (add, remove, list) from a verified
/// `controller`; only admins may use it. Removing the last admin removes
/// every pairing.
pub fn pairings(store: &mut Store, controller: &Controller, body: &[u8]) -> PairingsReply {
    pairings::handle(store, controller, body)
}

/// Pairing error codes the HAP server sends on its own behalf.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlvError {
    /// `kTLVError_Unknown`: the request failed (e.g. the store could not be saved).
    Unknown = 0x01,
    /// `kTLVError_Busy`: another pair-setup is in progress.
    Busy = 0x07,
}

/// A pairing response refusing a request: `state` (the M-number the
/// accessory would have answered with) and `error`.
pub fn refusal(state: u8, error: TlvError) -> Vec<u8> {
    tlv8::encode(&[
        (tlv8::tag::STATE, &[state]),
        (tlv8::tag::ERROR, &[error as u8]),
    ])
}

#[cfg(test)]
mod refusal_tests {
    use super::*;

    /// Vectors: pyhap 5.0.0 `tlv.encode(SEQUENCE_NUM, Mn, ERROR_CODE, code)`.
    #[test]
    fn refusals_match_pyhap() {
        assert_eq!(
            refusal(2, TlvError::Busy),
            [0x06, 0x01, 0x02, 0x07, 0x01, 0x07]
        );
        assert_eq!(
            refusal(6, TlvError::Unknown),
            [0x06, 0x01, 0x06, 0x07, 0x01, 0x01]
        );
        assert_eq!(
            refusal(2, TlvError::Unknown),
            [0x06, 0x01, 0x02, 0x07, 0x01, 0x01]
        );
    }
}
