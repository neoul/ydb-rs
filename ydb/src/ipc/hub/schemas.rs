//! The schemas of a hub, and which datastore checks what
//! (docs/schema-datastore-design.md, "Configuration").

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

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
    /// Datastore name → how it is saved, where something was asked for.
    pub save: HashMap<String, SaveSpec>,
}

/// The `persist`, `persist_content` and `restore` settings of a datastore.
#[derive(Default)]
pub(crate) struct SaveSpec {
    pub dir: Option<PathBuf>,
    pub content: Option<String>,
    pub restore: Option<String>,
}

impl Schemas {
    /// The store of the datastore `d`, with its saved data.
    pub(super) fn store(&self, d: &Datastore) -> Result<TreeStore, String> {
        let mut store = self.checked(d)?;
        store.only_config(d.content == "config");
        store.add_message_defaults(d.message_defaults == "add");
        self.open(d, &mut store)?;
        Ok(store)
    }

    fn open(&self, d: &Datastore, store: &mut TreeStore) -> Result<(), String> {
        let name = &d.name;
        let Some(spec) = self.save.get(name) else {
            return Ok(());
        };
        let fail = |m: &str| Err(format!("datastore `{name}`: {m}"));
        let Some(dir) = &spec.dir else {
            return fail("`persist_content` and `restore` need `persist`");
        };
        let config_only = match spec.content.as_deref() {
            None | Some("all") => false,
            Some("config") if d.schema.is_some() => true,
            Some("config") => return fail("`persist_content=config` needs a schema"),
            Some(_) => return fail("`persist_content` is `all` or `config`"),
        };
        let stale = match spec.restore.as_deref() {
            None | Some("current") => false,
            Some("stale") => true,
            // the saved copy has the files (docs/owner-load-design.md)
            Some("after_load") => return Ok(()),
            Some(_) => return fail("`restore` is `current`, `stale` or `after_load`"),
        };
        store
            .open_saved(dir, config_only, stale)
            .map_err(|m| format!("datastore `{name}`: {m}"))
    }

    /// The saved copy of the datastore `d`, if it has `restore=after_load`: a store with
    /// the saved configuration (docs/owner-load-design.md).
    pub(super) fn saved_copy(&self, d: &Datastore) -> Result<Option<TreeStore>, String> {
        use super::store::Backend;
        let name = &d.name;
        let spec = self.save.get(name);
        let Some(spec) = spec.filter(|s| s.restore.as_deref() == Some("after_load")) else {
            return Ok(None);
        };
        let fail = |m: &str| Err(format!("datastore `{name}`: {m}"));
        let Some(dir) = &spec.dir else {
            return fail("`persist_content` and `restore` need `persist`");
        };
        if d.schema.is_none() {
            return fail("`restore=after_load` needs a schema");
        }
        if spec.content.as_deref() == Some("all") {
            return fail("`restore=after_load` saves the configuration only");
        }
        let mut store = self.checked(d)?;
        store.only_config(true);
        // the owners and the datastore examine the saved configuration when it goes in
        store.syntax_only(true);
        store
            .open_saved(dir, false, false)
            .map_err(|m| format!("datastore `{name}`: {m}"))?;
        Ok(Some(store))
    }

    fn checked(&self, d: &Datastore) -> Result<TreeStore, String> {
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
            // a candidate can hold content that is not complete yet
            None => d.commit_to.is_none(),
            Some("syntax") => false,
            Some("full") => true,
            Some(o) => {
                return Err(format!(
                    "datastore `{name}`: `validate` is `syntax` or `full`, not `{o}`"
                ))
            }
        };
        let store = TreeStore::checked(name, set.clone(), full);
        // The setting `validate`, if it is there, is for each write. Without it, the state
        // can break a constraint (docs/write-rule-design.md).
        Ok(match level {
            None => store.state_free(),
            Some(_) => store,
        })
    }
}
