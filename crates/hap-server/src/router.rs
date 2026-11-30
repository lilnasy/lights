//! Request routing and per-connection controller state.
//!
//! `/pair-setup`, `/pair-verify` and `/identify` are open; everything else
//! needs a pair-verified session (470 otherwise, as HAP-NodeJS answers).
//! Effects that must wait until the response is on the wire (switching to
//! the session cipher, republishing Bonjour after a pairing change) are
//! returned as [`After`] for the connection to apply.

use lights_hap_pairing::{Controller, Store, TlvError, refusal};

use crate::characteristics::{self, Context};
use crate::http::{HttpStatus, Method, Request, Response};
use crate::json;
use crate::model::{Aid, CharId, Status, Value};
use crate::pairing::{Pairer, Upgrade};
use crate::server::{Commit, Shared};
use crate::subscriptions::{HandshakeBudget, PreparedWrites, Subscriptions};
use crate::{ConnectionId, Notification};

/// The bridge accessory, identified by an unpaired `/identify`.
const BRIDGE_AID: Aid = 1;
/// Pairing reply numbers: `/pairings` and pair-setup's first answer, and
/// pair-setup's last (the one that stores the new pairing).
const M2: u8 = 2;
const M6: u8 = 6;

/// One connection's controller-facing state.
pub(crate) struct Session {
    /// The connection.
    pub id: ConnectionId,
    /// Who pair-verified on it, once someone has.
    pub controller: Option<Controller>,
    /// Its event subscriptions.
    pub subscriptions: Subscriptions,
    /// Its timed-write reservations.
    pub prepared: PreparedWrites,
    /// Its recent pair-setup and pair-verify requests.
    pub handshakes: HandshakeBudget,
    /// Its pairing protocol state.
    pub pairer: Box<dyn Pairer>,
}

impl Session {
    /// A fresh, unverified session.
    pub(crate) fn new(id: ConnectionId, pairer: Box<dyn Pairer>) -> Self {
        Self {
            id,
            controller: None,
            subscriptions: Subscriptions::default(),
            prepared: PreparedWrites::default(),
            handshakes: HandshakeBudget::default(),
            pairer,
        }
    }

    /// The changes in `notifications` this connection should hear about:
    /// verified, subscribed, and not caused by its own write. The last value
    /// per characteristic wins.
    pub(crate) fn events(&self, notifications: &[Notification]) -> Vec<(CharId, Value)> {
        let mut changes: Vec<(CharId, Value)> = Vec::new();
        if self.controller.is_none() {
            return changes;
        }
        let wanted = notifications
            .iter()
            .filter(|n| n.origin != Some(self.id) && self.subscriptions.contains(n.id));
        for notification in wanted {
            match changes.iter_mut().find(|(id, _)| *id == notification.id) {
                Some(change) => change.1 = notification.value.clone(),
                None => changes.push((notification.id, notification.value.clone())),
            }
        }
        changes
    }

    /// Whether this connection's controller is among `removed`.
    pub(crate) fn is_removed(&self, removed: &[String]) -> bool {
        self.controller
            .as_ref()
            .is_some_and(|c| removed.iter().any(|id| id.eq_ignore_ascii_case(&c.id)))
    }
}

/// What to do once the response has been written.
pub(crate) enum After {
    /// Nothing.
    Nothing,
    /// Pair-verify finished: frame everything after this response.
    Upgrade(Upgrade),
    /// The store's pairings changed: republish TXT, close these controllers.
    PairingsChanged(Vec<String>),
}

/// A response and its deferred effect.
pub(crate) struct Outcome {
    /// Sent with the connection's current framing.
    pub response: Response,
    /// Applied after sending.
    pub after: After,
}

impl From<Response> for Outcome {
    fn from(response: Response) -> Self {
        Self {
            response,
            after: After::Nothing,
        }
    }
}

#[derive(Clone, Copy)]
enum Open {
    PairSetup,
    PairVerify,
    Identify,
}

#[derive(Clone, Copy)]
enum Secured {
    Pairings,
    Accessories,
    Read,
    Write,
    Prepare,
}

#[derive(Clone, Copy)]
enum Endpoint {
    Open(Open),
    Secured(Secured),
}

const ROUTES: [(Method, &str, Endpoint); 8] = [
    (Method::Post, "/pair-setup", Endpoint::Open(Open::PairSetup)),
    (
        Method::Post,
        "/pair-verify",
        Endpoint::Open(Open::PairVerify),
    ),
    (Method::Post, "/identify", Endpoint::Open(Open::Identify)),
    (
        Method::Post,
        "/pairings",
        Endpoint::Secured(Secured::Pairings),
    ),
    (
        Method::Get,
        "/accessories",
        Endpoint::Secured(Secured::Accessories),
    ),
    (
        Method::Get,
        "/characteristics",
        Endpoint::Secured(Secured::Read),
    ),
    (
        Method::Put,
        "/characteristics",
        Endpoint::Secured(Secured::Write),
    ),
    (Method::Put, "/prepare", Endpoint::Secured(Secured::Prepare)),
];

/// Whether `request` is a pair-setup or pair-verify step (key exchange
/// work that counts against a connection's budget).
pub(crate) fn is_handshake(request: &Request) -> bool {
    request.method == Method::Post
        && matches!(request.path.as_str(), "/pair-setup" | "/pair-verify")
}

/// Answer one request.
pub(crate) fn route(shared: &Shared, session: &mut Session, request: &Request) -> Outcome {
    let endpoint = ROUTES
        .iter()
        .find(|(method, path, _)| *method == request.method && *path == request.path);
    match endpoint.map(|(_, _, endpoint)| *endpoint) {
        Some(Endpoint::Open(open)) => route_open(shared, session, open, &request.body),
        Some(Endpoint::Secured(secured)) => route_secured(shared, session, secured, request),
        None => Response::empty(missing(&request.path)).into(),
    }
}

fn missing(path: &str) -> HttpStatus {
    if ROUTES.iter().any(|(_, known, _)| *known == path) {
        HttpStatus::METHOD_NOT_ALLOWED
    } else {
        HttpStatus::NOT_FOUND
    }
}

fn route_open(shared: &Shared, session: &mut Session, open: Open, body: &[u8]) -> Outcome {
    match open {
        Open::PairSetup => pair_setup(shared, session, body),
        Open::PairVerify => pair_verify(shared, session, body),
        Open::Identify => identify(shared).into(),
    }
}

fn route_secured(
    shared: &Shared,
    session: &mut Session,
    secured: Secured,
    request: &Request,
) -> Outcome {
    let Some(controller) = session.controller.clone() else {
        let body = json::status(Some(Status::InsufficientPrivileges));
        return Response::json(HttpStatus::AUTHORIZATION_REQUIRED, body).into();
    };
    let context = Context {
        db: &shared.db,
        backend: &*shared.backend,
        connection: session.id,
    };
    match secured {
        Secured::Pairings => pairings(shared, session, &controller, &request.body),
        Secured::Accessories => {
            let body = json::accessories(&shared.db, Some(&*shared.backend));
            Response::json(HttpStatus::OK, body).into()
        }
        Secured::Read => {
            characteristics::read(&context, &session.subscriptions, &request.query).into()
        }
        Secured::Write => characteristics::write(
            &context,
            &mut session.subscriptions,
            &mut session.prepared,
            &request.body,
        )
        .into(),
        Secured::Prepare => characteristics::prepare(&mut session.prepared, &request.body).into(),
    }
}

fn pair_setup(shared: &Shared, session: &mut Session, body: &[u8]) -> Outcome {
    if !shared.claim_setup(session.id) {
        return Response::tlv8(refusal(M2, TlvError::Busy)).into();
    }
    let (reply, commit) = shared.update_store(
        |store| session.pairer.setup(store, body),
        |reply| reply.paired,
    );
    if commit == Commit::Saved {
        shared.release_setup(session.id);
    }
    committed(commit, reply.response, M6, Vec::new())
}

/// The response for a pairing step and what follows it: on a saved change
/// the reply plus republishing; on a failed save a kTLVError_Unknown at
/// `state`, the step's own reply number.
fn committed(commit: Commit, response: Vec<u8>, state: u8, removed: Vec<String>) -> Outcome {
    match commit {
        Commit::Unchanged => Response::tlv8(response).into(),
        Commit::Saved => Outcome {
            response: Response::tlv8(response),
            after: After::PairingsChanged(removed),
        },
        Commit::Failed => Response::tlv8(refusal(state, TlvError::Unknown)).into(),
    }
}

fn pair_verify(shared: &Shared, session: &mut Session, body: &[u8]) -> Outcome {
    let step = shared.with_store(|store| session.pairer.verify(store, body));
    Outcome {
        response: Response::tlv8(step.response),
        after: step.upgrade.map_or(After::Nothing, After::Upgrade),
    }
}

fn pairings(
    shared: &Shared,
    session: &mut Session,
    controller: &Controller,
    body: &[u8],
) -> Outcome {
    let step = |store: &mut Store| {
        let current = current_rights(store, controller);
        session.pairer.pairings(store, &current, body)
    };
    let (reply, commit) = shared.update_store(step, |reply| reply.changed);
    committed(commit, reply.response, M2, reply.removed)
}

/// The controller's rights as the store has them now: another admin may
/// have changed them since this connection verified.
fn current_rights(store: &Store, controller: &Controller) -> Controller {
    let admin = store
        .pairings
        .iter()
        .find(|pairing| pairing.id.eq_ignore_ascii_case(&controller.id))
        .is_some_and(|pairing| pairing.admin);
    Controller {
        id: controller.id.clone(),
        admin,
    }
}

/// `/identify` is only for unpaired accessories (HAP-NodeJS answers 400
/// with -70401 once paired).
fn identify(shared: &Shared) -> Response {
    if shared.with_store(|store| store.is_paired()) {
        let body = json::status(Some(Status::InsufficientPrivileges));
        return Response::json(HttpStatus::BAD_REQUEST, body);
    }
    shared.backend.identify(BRIDGE_AID);
    Response::empty(HttpStatus::NO_CONTENT)
}
