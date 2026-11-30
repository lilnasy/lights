//! `GET /characteristics`, `PUT /characteristics` and `PUT /prepare`.
//!
//! Reads answer 200, or 207 with a status per entry when any failed.
//! Writes apply `ev` subscriptions, then hand every value of the request to
//! the backend in ONE call (Home sends hue and saturation together), and
//! answer 204, or 207 with a status per entry when any failed. A write
//! carrying a `pid` is a timed write and needs a live `/prepare`
//! reservation, else every value in it fails with -70410.

use std::time::Duration;

use serde::Deserialize;
use serde_json::Value as Json;
use tokio::time::Instant;

use crate::coerce::coerce;
use crate::database::{self, Database};
use crate::http::{HttpStatus, Response};
use crate::json::{self, Read, WriteResult};
use crate::model::{Aid, CharId, Characteristic, Status, Value};
use crate::subscriptions::{PreparedWrites, Subscriptions};
use crate::{Backend, ConnectionId, query};

/// The Identify characteristic's type: writes go to [`Backend::identify`].
const IDENTIFY: &str = "14";

/// What a characteristics request runs against.
pub(crate) struct Context<'a> {
    /// The accessory database.
    pub db: &'a Database,
    /// Live values.
    pub backend: &'a dyn Backend,
    /// The requesting connection, the origin of its writes.
    pub connection: ConnectionId,
}

/// `GET /characteristics?id=...`.
pub(crate) fn read(context: &Context<'_>, subscriptions: &Subscriptions, query: &str) -> Response {
    let Some(query) = query::parse(query) else {
        return invalid_request();
    };
    let reads: Vec<Read<'_>> = query
        .ids
        .iter()
        .map(|&id| read_one(context, subscriptions, id))
        .collect();
    let status = if reads.iter().all(|read| read.value.is_ok()) {
        HttpStatus::OK
    } else {
        HttpStatus::MULTI_STATUS
    };
    Response::json(status, json::read_results(&reads, query.options))
}

fn read_one<'a>(context: &Context<'a>, subscriptions: &Subscriptions, id: CharId) -> Read<'a> {
    let characteristic = context.db.get(id);
    Read {
        id,
        value: characteristic.map_or(Err(Status::NoSuchResource), |c| {
            database::read(id, c, context.backend)
        }),
        characteristic,
        subscribed: subscriptions.contains(id),
    }
}

#[derive(Deserialize)]
struct WriteBody {
    characteristics: Vec<WriteItem>,
    #[serde(default)]
    pid: Option<u64>,
}

#[derive(Deserialize)]
struct WriteItem {
    aid: Aid,
    iid: u64,
    #[serde(default)]
    value: Option<Json>,
    #[serde(default)]
    ev: Option<Json>,
}

/// `PUT /characteristics`.
pub(crate) fn write(
    context: &Context<'_>,
    subscriptions: &mut Subscriptions,
    prepared: &mut PreparedWrites,
    body: &[u8],
) -> Response {
    let Ok(request) = serde_json::from_slice::<WriteBody>(body) else {
        return invalid_request();
    };
    let timed_ok = request
        .pid
        .is_none_or(|pid| prepared.take(pid, Instant::now()));
    let mut plan = Plan::new(timed_ok);
    for item in &request.characteristics {
        plan.add(context.db, subscriptions, item);
    }
    let results = plan.execute(context);
    if results.iter().all(|(_, result)| result.is_ok()) {
        Response::empty(HttpStatus::NO_CONTENT)
    } else {
        Response::json(HttpStatus::MULTI_STATUS, json::write_results(&results))
    }
}

/// One write request, validated entry by entry before the backend runs.
struct Plan {
    /// False when a timed write's reservation is missing or lapsed.
    timed_ok: bool,
    /// Per entry, in request order; staged writes hold `Ok` until executed.
    results: Vec<WriteResult>,
    /// Values for the backend, with the index of their result.
    staged: Vec<(usize, CharId, Value)>,
    /// Accessories whose Identify characteristic was written `true`.
    identify: Vec<Aid>,
}

impl Plan {
    fn new(timed_ok: bool) -> Self {
        Self {
            timed_ok,
            results: Vec::new(),
            staged: Vec::new(),
            identify: Vec::new(),
        }
    }

    fn add(&mut self, db: &Database, subscriptions: &mut Subscriptions, item: &WriteItem) {
        let id = CharId {
            aid: item.aid,
            iid: item.iid,
        };
        let result = match db.get(id) {
            Some(characteristic) => self.entry(characteristic, subscriptions, id, item),
            None => Err(Status::NoSuchResource),
        };
        self.results.push((id, result));
    }

    fn entry(
        &mut self,
        characteristic: &Characteristic,
        subscriptions: &mut Subscriptions,
        id: CharId,
        item: &WriteItem,
    ) -> Result<(), Status> {
        if let Some(ev) = &item.ev {
            subscribe(characteristic, subscriptions, id, ev)?;
        }
        match &item.value {
            Some(_) if !self.timed_ok => Err(Status::InvalidValue),
            Some(value) => self.stage(characteristic, id, value),
            None => Ok(()),
        }
    }

    fn stage(
        &mut self,
        characteristic: &Characteristic,
        id: CharId,
        json: &Json,
    ) -> Result<(), Status> {
        if !characteristic.perms.write {
            return Err(Status::ReadOnly);
        }
        let value = coerce(characteristic, json)?;
        if characteristic.kind == IDENTIFY {
            if value == Value::Bool(true) {
                self.identify.push(id.aid);
            }
        } else {
            self.staged.push((self.results.len(), id, value));
        }
        Ok(())
    }

    fn execute(mut self, context: &Context<'_>) -> Vec<WriteResult> {
        for aid in &self.identify {
            context.backend.identify(*aid);
        }
        if self.staged.is_empty() {
            return self.results;
        }
        let writes: Vec<(CharId, Value)> = self
            .staged
            .iter()
            .map(|(_, id, value)| (*id, value.clone()))
            .collect();
        let outcomes = context.backend.write(&writes, context.connection);
        for (position, (index, _, _)) in self.staged.iter().enumerate() {
            // A backend that answers short has failed the rest.
            let outcome = outcomes
                .get(position)
                .copied()
                .unwrap_or(Err(Status::Unreachable));
            if let Some(slot) = self.results.get_mut(*index) {
                slot.1 = outcome;
            }
        }
        self.results
    }
}

fn subscribe(
    characteristic: &Characteristic,
    subscriptions: &mut Subscriptions,
    id: CharId,
    ev: &Json,
) -> Result<(), Status> {
    let on = ev
        .as_bool()
        .or_else(|| ev.as_u64().map(|n| n != 0))
        .ok_or(Status::InvalidValue)?;
    if !characteristic.perms.events {
        return Err(Status::NotificationUnsupported);
    }
    subscriptions.set(id, on);
    Ok(())
}

#[derive(Deserialize)]
struct PrepareBody {
    ttl: u64,
    pid: u64,
}

/// `PUT /prepare`: reserve a timed write. Answers 200 with a HAP status,
/// as pyhap does (`accessory_driver.py:973`).
pub(crate) fn prepare(prepared: &mut PreparedWrites, body: &[u8]) -> Response {
    let status = match serde_json::from_slice::<PrepareBody>(body) {
        Ok(request) => {
            let ttl = Duration::from_millis(request.ttl);
            prepared.prepare(request.pid, ttl, Instant::now());
            None
        }
        Err(_) => Some(Status::InvalidValue),
    };
    Response::json(HttpStatus::OK, json::status(status))
}

fn invalid_request() -> Response {
    Response::json(
        HttpStatus::BAD_REQUEST,
        json::status(Some(Status::InvalidValue)),
    )
}

#[cfg(test)]
#[path = "characteristics_tests.rs"]
mod tests;
