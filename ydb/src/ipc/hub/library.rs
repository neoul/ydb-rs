//! The YANG library of the hub (docs/yang-library-design.md): the payload of `get_library`
//! and the texts that `get_module` gives. The hub builds both when it starts, because its
//! schemas do not change while it runs.

use std::collections::HashMap;
use std::sync::Arc;

use super::read::digest_of;
use crate::ipc::message::Code;
use crate::ipc::session::Datastore;
use crate::ipc::wire::{emit, Value};
use crate::schema::{ModuleInfo, SchemaSet};

/// The text of a module or a submodule.
struct Text {
    name: String,
    revision: Option<String>,
    text: String,
}

/// The library of the hub.
pub(crate) struct Library {
    payload: Value,
    texts: Vec<Text>,
}

fn scalar(s: &str) -> Value {
    Value::scalar(s)
}

fn entry(fields: Vec<(&str, Value)>) -> Value {
    Value::Map(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// A module of a schema (RFC 8525 §3). Empty lists are left out. `implemented` is `None`
/// for an import-only module: RFC 8525 gives it no features and no deviations. Otherwise
/// it holds the implemented modules, because a deviation names one of them.
fn module(set: &SchemaSet, m: &ModuleInfo, implemented: Option<&[&str]>) -> Value {
    let mut fields = vec![("name", scalar(&m.name))];
    if let Some(r) = &m.revision {
        fields.push(("revision", scalar(r)));
    }
    fields.push(("namespace", scalar(&m.namespace)));
    if !m.submodules.is_empty() {
        let subs = m.submodules.iter().map(|(name, revision)| {
            let mut f = vec![("name", scalar(name))];
            if let Some(r) = revision {
                f.push(("revision", scalar(r)));
            }
            entry(f)
        });
        fields.push(("submodules", Value::List(subs.collect())));
    }
    let Some(implemented) = implemented else {
        return entry(fields);
    };
    let mut features: Vec<&str> = set
        .features()
        .iter()
        .filter(|f| f.module == m.name && f.enabled)
        .map(|f| f.name.as_str())
        .collect();
    features.sort_unstable();
    if !features.is_empty() {
        fields.push((
            "features",
            Value::List(features.into_iter().map(scalar).collect()),
        ));
    }
    let deviations: Vec<Value> = m
        .deviations
        .iter()
        .filter(|d| implemented.contains(&d.as_str()))
        .map(|d| scalar(d))
        .collect();
    if !deviations.is_empty() {
        fields.push(("deviations", Value::List(deviations)));
    }
    entry(fields)
}

impl Library {
    /// The library of the schemas `sets` and the datastores of the hub.
    pub(crate) fn build(
        sets: &HashMap<String, Arc<SchemaSet>>,
        datastores: &[Datastore],
    ) -> Library {
        let mut names: Vec<&String> = sets.keys().collect();
        names.sort();
        let mut schemas = Vec::new();
        let mut texts: Vec<Text> = Vec::new();
        for name in names {
            let set = &sets[name];
            let mut modules: Vec<&ModuleInfo> = set.modules().iter().collect();
            modules.sort_by(|a, b| a.name.cmp(&b.name));
            let (implemented, import_only): (Vec<&ModuleInfo>, Vec<&ModuleInfo>) =
                modules.into_iter().partition(|m| m.implemented);
            let names: Vec<&str> = implemented.iter().map(|m| m.name.as_str()).collect();
            let list = |ms: Vec<&ModuleInfo>, of: Option<&[&str]>| {
                Value::List(ms.into_iter().map(|m| module(set, m, of)).collect())
            };
            schemas.push(entry(vec![
                ("name", scalar(name)),
                ("modules", list(implemented, Some(&names))),
                ("import_only", list(import_only, None)),
            ]));
            for t in set.module_texts() {
                let known = texts.iter().any(|x| {
                    x.name == t.name && x.revision.as_deref() == t.revision && x.text == t.text
                });
                if !known {
                    texts.push(Text {
                        name: t.name.to_owned(),
                        revision: t.revision.map(str::to_owned),
                        text: t.text.to_owned(),
                    });
                }
            }
        }
        let datastores = datastores.iter().map(|d| {
            let mut f = vec![("name", scalar(&d.name))];
            if let Some(s) = &d.schema {
                f.push(("schema", scalar(s)));
            }
            entry(f)
        });
        let body = vec![
            ("schemas".to_owned(), Value::List(schemas)),
            ("datastores".to_owned(), Value::List(datastores.collect())),
        ];
        let id = digest_of(&emit(&Value::Map(body.clone())));
        let mut payload = vec![("content_id".to_owned(), scalar(&id))];
        payload.extend(body);
        Library {
            payload: Value::Map(payload),
            texts,
        }
    }

    /// The payload of `get_library`.
    pub(crate) fn payload(&self) -> &Value {
        &self.payload
    }

    /// The payload of `get_module`: the text of `name`, of the revision `revision` if one
    /// is given. Without `revision`, the name must have one revision only. Two different
    /// texts of the revision get `bad_value`, because none of them is the right one.
    pub(crate) fn module(
        &self,
        name: &str,
        revision: Option<&str>,
    ) -> Result<Value, (Code, String)> {
        let found: Vec<&Text> = self.texts.iter().filter(|t| t.name == name).collect();
        let bad = |m: String| Err((Code::BadValue, m));
        let Some(first) = found.first() else {
            return bad(format!("unknown module `{name}`"));
        };
        let t = match revision {
            Some(want) => match found.iter().find(|t| t.revision.as_deref() == Some(want)) {
                Some(t) => *t,
                None => return bad(format!("module `{name}` has no revision `{want}`")),
            },
            None => {
                if found.iter().any(|t| t.revision != first.revision) {
                    return bad(format!(
                        "module `{name}` has more than one revision: give `revision`"
                    ));
                }
                *first
            }
        };
        // two schemas loaded different files with this name and revision
        if found
            .iter()
            .any(|o| o.revision == t.revision && o.text != t.text)
        {
            return bad(format!(
                "module `{name}` has two different texts of one revision"
            ));
        }
        let mut fields = vec![("name", scalar(&t.name))];
        if let Some(r) = &t.revision {
            fields.push(("revision", scalar(r)));
        }
        fields.push(("text", scalar(&t.text)));
        Ok(entry(fields))
    }
}
