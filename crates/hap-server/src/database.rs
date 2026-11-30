//! The accessory database, indexed for `/characteristics`.
//!
//! Keeps the accessories in serving order for `/accessories` and an index
//! by [`CharId`] for reads and writes, and resolves a characteristic's
//! current value from its [`Source`].

use std::collections::HashMap;

use sha2::{Digest, Sha512};

use crate::Backend;
use crate::json;
use crate::model::{Accessory, CharId, Characteristic, Source, Status, Value};

/// The served accessories plus a lookup by characteristic id.
#[derive(Debug)]
pub(crate) struct Database {
    accessories: Vec<Accessory>,
    index: HashMap<CharId, Characteristic>,
}

impl Database {
    /// Index `accessories`. A repeated id keeps its first definition.
    pub(crate) fn new(accessories: Vec<Accessory>) -> Self {
        let mut index = HashMap::new();
        for accessory in &accessories {
            let characteristics = accessory.services.iter().flat_map(|s| &s.characteristics);
            for characteristic in characteristics {
                let id = CharId {
                    aid: accessory.aid,
                    iid: characteristic.iid,
                };
                index.entry(id).or_insert_with(|| characteristic.clone());
            }
        }
        Self { accessories, index }
    }

    /// Accessories in serving order.
    pub(crate) fn accessories(&self) -> &[Accessory] {
        &self.accessories
    }

    /// The characteristic `id` names, if it exists.
    pub(crate) fn get(&self, id: CharId) -> Option<&Characteristic> {
        self.index.get(&id)
    }

    /// Hex SHA-512 of the database's structure and fixed values. Live
    /// values are left out so state changes never look like a new
    /// configuration (pyhap hashes the same way, `accessory_driver.py:754`).
    pub(crate) fn config_hash(&self) -> String {
        let canonical = json::accessories(self, None);
        Sha512::digest(&canonical)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

/// The current value of a readable characteristic.
pub(crate) fn read(
    id: CharId,
    characteristic: &Characteristic,
    backend: &dyn Backend,
) -> Result<Value, Status> {
    if !characteristic.perms.read {
        return Err(Status::WriteOnly);
    }
    match &characteristic.value {
        Source::Fixed(value) => Ok(value.clone()),
        Source::Live => backend.read(id),
        Source::None => Err(Status::WriteOnly),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Constraints, Format, Perms, Service};

    pub(crate) fn characteristic(iid: u64, perms: Perms, value: Source) -> Characteristic {
        Characteristic {
            iid,
            kind: "25",
            format: Format::Bool,
            perms,
            constraints: Constraints::default(),
            value,
        }
    }

    const READ: Perms = Perms {
        read: true,
        write: false,
        events: false,
    };
    const WRITE: Perms = Perms {
        read: false,
        write: true,
        events: false,
    };

    struct Fake;
    impl Backend for Fake {
        fn read(&self, id: CharId) -> Result<Value, Status> {
            if id.iid == 3 {
                Ok(Value::Bool(true))
            } else {
                Err(Status::Unreachable)
            }
        }
        fn write(&self, writes: &[(CharId, Value)], _: u64) -> Vec<Result<(), Status>> {
            writes.iter().map(|_| Ok(())).collect()
        }
    }

    fn database(fixed: bool) -> Database {
        Database::new(vec![Accessory {
            aid: 7,
            services: vec![Service {
                iid: 1,
                kind: "43",
                characteristics: vec![
                    characteristic(2, WRITE, Source::None),
                    characteristic(3, READ, Source::Live),
                    characteristic(4, READ, Source::Fixed(Value::Bool(fixed))),
                    characteristic(2, READ, Source::Live),
                ],
            }],
        }])
    }

    #[test]
    fn resolves_values_by_source() {
        let db = database(true);
        let id = |iid| CharId { aid: 7, iid };
        let value = |iid| read(id(iid), db.get(id(iid)).unwrap(), &Fake);
        assert_eq!(value(2), Err(Status::WriteOnly), "first definition wins");
        assert_eq!(value(3), Ok(Value::Bool(true)));
        assert_eq!(value(4), Ok(Value::Bool(true)));
        assert!(db.get(CharId { aid: 8, iid: 2 }).is_none());
    }

    #[test]
    fn hash_follows_fixed_values_only() {
        let a = database(true).config_hash();
        assert_eq!(a.len(), 128);
        assert_eq!(a, database(true).config_hash());
        assert_ne!(a, database(false).config_hash());
    }
}
