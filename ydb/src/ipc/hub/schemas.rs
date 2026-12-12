//! The schemas of a hub, and which datastore checks what
//! (docs/schema-datastore-design.md, "Configuration").

use std::collections::HashMap;
use std::sync::Arc;

use super::lock::Permission;
use super::store::TreeStore;
use crate::ipc::session::Datastore;
use crate::schema::SchemaSet;

/// The loaded schemas, and the `validate` settings of the datastores.
#[derive(Default)]
pub(crate) struct Schemas {
    /// Schema name → modules.
    pub sets: HashMap<String, Arc<SchemaSet>>,
    /// Datastore name → `syntax` or `full`, where one was asked for.
    pub validate: HashMap<String, String>,
}

impl Schemas {
    /// The store of the datastore `d`.
    pub(super) fn store(
        &self,
        d: &Datastore,
        permission: &Permission,
    ) -> Result<TreeStore, String> {
        let name = &d.name;
        let level = self.validate.get(name).map(String::as_str);
        let Some(schema) = &d.schema else {
            return match level {
                None => Ok(TreeStore::new(name)),
                Some(_) => Err(format!("datastore `{name}`: `validate` needs a schema")),
            };
        };
        let set = self
            .sets
            .get(schema)
            .ok_or_else(|| format!("datastore `{name}`: no schema `{schema}`"))?;
        let full = match level {
            None => matches!(permission, Permission::Any { .. }),
            Some("syntax") => false,
            Some("full") => true,
            Some(o) => {
                return Err(format!(
                    "datastore `{name}`: `validate` is `syntax` or `full`, not `{o}`"
                ))
            }
        };
        Ok(TreeStore::checked(name, set.clone(), full))
    }
}
