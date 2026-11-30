//! `GET /characteristics` query strings: `id=aid.iid,...` plus the optional
//! `meta`, `perms`, `type` and `ev` flags.

use crate::http::percent_decode;
use crate::model::CharId;

/// Which optional fields a read asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReadOptions {
    /// `meta=1`: format, unit and numeric constraints.
    pub meta: bool,
    /// `perms=1`: the permission list.
    pub perms: bool,
    /// `type=1`: the characteristic type.
    pub kind: bool,
    /// `ev=1`: whether this connection is subscribed.
    pub events: bool,
}

/// A parsed `GET /characteristics` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReadQuery {
    /// Requested characteristics, in request order.
    pub ids: Vec<CharId>,
    /// Optional fields.
    pub options: ReadOptions,
}

/// Parse a query string; `None` when `id` is missing or malformed.
pub(crate) fn parse(query: &str) -> Option<ReadQuery> {
    let mut parsed = ReadQuery {
        ids: Vec::new(),
        options: ReadOptions::default(),
    };
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, raw) = pair.split_once('=').unwrap_or((pair, ""));
        parsed.set(key, &percent_decode(raw)?)?;
    }
    (!parsed.ids.is_empty()).then_some(parsed)
}

impl ReadQuery {
    /// Apply one `key=value` pair; unknown keys are ignored.
    fn set(&mut self, key: &str, value: &str) -> Option<()> {
        match key {
            "id" => self.ids = parse_ids(value)?,
            "meta" => self.options.meta = flag(value),
            "perms" => self.options.perms = flag(value),
            "type" => self.options.kind = flag(value),
            "ev" => self.options.events = flag(value),
            _ => {}
        }
        Some(())
    }
}

fn flag(value: &str) -> bool {
    value == "1" || value.eq_ignore_ascii_case("true")
}

fn parse_ids(list: &str) -> Option<Vec<CharId>> {
    list.split(',').map(parse_id).collect()
}

fn parse_id(text: &str) -> Option<CharId> {
    let (aid, iid) = text.trim().split_once('.')?;
    Some(CharId {
        aid: aid.parse().ok()?,
        iid: iid.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(aid: u64, iid: u64) -> CharId {
        CharId { aid, iid }
    }

    #[test]
    fn parses_ids_in_order_with_flags() {
        // aiohomekit's get_characteristics builds exactly this shape.
        let query = parse("id=1234567890.10,1.9&meta=1&perms=1&type=1&ev=1").unwrap();
        assert_eq!(query.ids, vec![id(1_234_567_890, 10), id(1, 9)]);
        assert_eq!(
            query.options,
            ReadOptions {
                meta: true,
                perms: true,
                kind: true,
                events: true
            }
        );
        let plain = parse("id=1.2").unwrap();
        assert_eq!(plain.options, ReadOptions::default());
        assert_eq!(
            parse("ev=0&id=1.2%2C1.3").unwrap().ids,
            vec![id(1, 2), id(1, 3)]
        );
    }

    #[test]
    fn refuses_bad_ids() {
        for query in [
            "", "meta=1", "id=", "id=1", "id=1.x", "id=1.2,", "id=-1.2", "id=%",
        ] {
            assert_eq!(parse(query), None, "{query}");
        }
    }
}
