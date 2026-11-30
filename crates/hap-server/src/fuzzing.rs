//! Entry points for the fuzz targets in `fuzz/`, compiled only with
//! `--cfg fuzzing` (cargo-fuzz sets it). Not part of the public contract:
//! each one drives existing pure layers the way the connection loop does,
//! with no sockets, and discards what they produce.

use crate::Backend;
use crate::characteristics::{self, Context};
use crate::database::Database;
use crate::model::Accessory;
use crate::subscriptions::{PreparedWrites, Subscriptions};
use crate::transport::Transport;

/// Receive `chunks` on a plaintext (not yet verified) connection and take
/// every complete request off it after each one, as `connection::run` does,
/// until the stream is refused.
pub fn http_stream(chunks: &[&[u8]]) {
    let mut transport = Transport::default();
    for chunk in chunks {
        if transport.receive(chunk).is_err() {
            return;
        }
        loop {
            match transport.next_request() {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(error) => {
                    let _ = error.response().encode();
                    return;
                }
            }
        }
    }
}

/// One request of a verified session to [`characteristics`].
pub enum Step<'a> {
    /// `GET /characteristics?` this query string.
    Read(&'a str),
    /// `PUT /characteristics` with this body.
    Write(&'a [u8]),
    /// `PUT /prepare` with this body.
    Prepare(&'a [u8]),
}

/// One verified session's `steps` against `accessories`, in order.
pub fn characteristics(accessories: Vec<Accessory>, backend: &dyn Backend, steps: &[Step<'_>]) {
    let db = Database::new(accessories);
    let context = Context {
        db: &db,
        backend,
        connection: 1,
    };
    let mut subscriptions = Subscriptions::default();
    let mut prepared = PreparedWrites::default();
    for step in steps {
        let response = match *step {
            Step::Read(query) => characteristics::read(&context, &subscriptions, query),
            Step::Write(body) => {
                characteristics::write(&context, &mut subscriptions, &mut prepared, body)
            }
            Step::Prepare(body) => characteristics::prepare(&mut prepared, body),
        };
        let _ = response.encode();
    }
}
