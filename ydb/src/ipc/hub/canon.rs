//! The paths of a datastore with a schema: the nodes of a path must be in the modules,
//! and the hub tells a node in one form (docs/path-expressions.md, section 6).

use super::path::{parse_path, predicate, to_string, Seg as Pat};
use super::*;
use crate::path::{Path, Seg, Step};
use crate::schema::{SKind, SNode, SchemaSet};

/// Where a walk through the schema is.
#[derive(Clone, Copy)]
enum At<'a> {
    Root,
    /// At a node that is not a list entry.
    Node(&'a SNode),
    /// In an entry of a list.
    Entry(&'a SNode),
    /// At an entry of a leaf-list.
    Value,
    /// Below `anydata`: the schema says nothing.
    Any,
}

/// The nodes that a path can name below `nodes`. `choice`, `case`, `input` and `output`
/// are not levels of a path.
fn children<'a>(nodes: &'a [SNode], out: &mut Vec<&'a SNode>) {
    for n in nodes {
        match n.kind {
            SKind::Choice { .. } | SKind::Case | SKind::Input | SKind::Output => {
                children(&n.children, out)
            }
            _ => out.push(n),
        }
    }
}

/// The nodes of the top level: the data and the operations.
fn top<'a>(schema: &'a SchemaSet, out: &mut Vec<&'a SNode>) {
    children(schema.roots(), out);
    children(schema.operations(), out);
}

/// One level down by `seg`, and the text of `seg` in the one form. `None` if the modules
/// have no such node.
fn step<'a>(schema: &'a SchemaSet, at: At<'a>, seg: &str) -> Option<(At<'a>, String)> {
    let mut all = Vec::new();
    let parent = match at {
        At::Root => {
            top(schema, &mut all);
            ""
        }
        At::Entry(n) => {
            children(&n.children, &mut all);
            &n.module
        }
        At::Node(n) => match &n.kind {
            SKind::List { keys, .. } => return entry(n, keys, seg),
            SKind::LeafList { .. } => {
                let value = seg.starts_with('[') || seg.parse::<usize>().is_ok();
                return value.then(|| (At::Value, seg.to_owned()));
            }
            SKind::Anydata => return Some((At::Any, seg.to_owned())),
            _ => {
                children(&n.children, &mut all);
                &n.module
            }
        },
        At::Value => return None,
        At::Any => return Some((At::Any, seg.to_owned())),
    };
    let (module, name) = match seg.split_once(':') {
        Some((m, l)) => (Some(m), l),
        None => (None, seg),
    };
    let n = all
        .into_iter()
        .find(|n| n.name == name && module.is_none_or(|m| m == n.module))?;
    let shown = if n.module == parent {
        n.name.clone()
    } else {
        format!("{}:{}", n.module, n.name)
    };
    Some((At::Node(n), shown))
}

/// An entry of `list`: all its keys, or the value of the only key.
fn entry<'a>(list: &'a SNode, keys: &[String], seg: &str) -> Option<(At<'a>, String)> {
    let at = At::Entry(list);
    if keys.is_empty() {
        let index = matches!(predicate(seg), Some(Step::Index(_))) || seg.parse::<usize>().is_ok();
        return index.then(|| (at, seg.to_owned()));
    }
    let values: Vec<(String, String)> = if seg.starts_with('[') {
        let Step::Keys(kv) = predicate(seg)? else {
            return None;
        };
        if kv.len() != keys.len() {
            return None;
        }
        keys.iter()
            .map(|k| {
                let (_, v) = kv.iter().find(|(n, _)| n == k)?;
                Some((k.clone(), v.clone()?))
            })
            .collect::<Option<_>>()?
    } else if keys.len() == 1 {
        vec![(keys[0].clone(), seg.to_owned())]
    } else {
        return Some((at, seg.to_owned()));
    };
    let shown = Path::from_segments([Seg::Keys(values)]).to_slash();
    Some((at, shown.trim_start_matches('/').to_owned()))
}

/// The one form of `path`, if the modules have it.
pub(super) fn one_form(schema: &SchemaSet, path: &[String]) -> Option<Vec<String>> {
    let mut at = At::Root;
    path.iter()
        .map(|seg| {
            let (next, shown) = step(schema, at, seg)?;
            at = next;
            Some(shown)
        })
        .collect()
}

/// Can `pattern` match a node of the modules? After `**` the place of a level is not
/// known. There only a module name is checked: `SchemaSet::can_name`.
fn possible(schema: &SchemaSet, pattern: &[Pat]) -> bool {
    let mut at = vec![At::Root];
    for (i, seg) in pattern.iter().enumerate() {
        at = match seg {
            Pat::Any => {
                return pattern[i..].iter().all(|p| match p {
                    Pat::Lit(l) if !l.contains('[') => l
                        .split_once(':')
                        .is_none_or(|(module, name)| schema.can_name(module, name)),
                    _ => true,
                })
            }
            Pat::Lit(l) => at
                .iter()
                .filter_map(|a| step(schema, *a, l).map(|s| s.0))
                .collect(),
            Pat::One => at.iter().flat_map(|a| every(schema, *a)).collect(),
        };
        if at.is_empty() {
            return false;
        }
    }
    true
}

/// All the places one level below `at`.
fn every<'a>(schema: &'a SchemaSet, at: At<'a>) -> Vec<At<'a>> {
    let mut all = Vec::new();
    match at {
        At::Root => top(schema, &mut all),
        At::Entry(n) => children(&n.children, &mut all),
        At::Node(n) => match n.kind {
            SKind::List { .. } => return vec![At::Entry(n)],
            SKind::LeafList { .. } => return vec![At::Value],
            SKind::Anydata => return vec![At::Any],
            _ => children(&n.children, &mut all),
        },
        At::Value => {}
        At::Any => return vec![At::Any],
    }
    all.into_iter().map(At::Node).collect()
}

fn no_node(path: String) -> (Code, String) {
    (Code::BadValue, format!("`{path}` is not in the schema"))
}

impl Hub {
    pub(super) fn schema_for(&self, datastore: &str) -> Option<&SchemaSet> {
        self.stores.get(datastore).and_then(|s| s.schema())
    }

    /// Refuse a path that the modules of the datastore do not have.
    pub(super) fn path_in_schema(
        &self,
        datastore: &str,
        path: &[String],
    ) -> Result<(), (Code, String)> {
        match self.schema_for(datastore) {
            Some(s) if one_form(s, path).is_none() => Err(no_node(to_string(path))),
            _ => Ok(()),
        }
    }

    /// Refuse a subscription pattern that can match nothing.
    pub(super) fn in_schema(&self, datastore: &str, pattern: &[Pat]) -> Result<(), (Code, String)> {
        match self.schema_for(datastore) {
            Some(s) if !possible(s, pattern) => {
                let text: Vec<String> = pattern
                    .iter()
                    .map(|p| match p {
                        Pat::Lit(l) => l.clone(),
                        Pat::One => "*".into(),
                        Pat::Any => "**".into(),
                    })
                    .collect();
                Err(no_node(to_string(&text)))
            }
            _ => Ok(()),
        }
    }

    /// The text of a path that the hub sends: the one form if there is a schema.
    pub(super) fn shown(&self, datastore: &str, path: &[String]) -> String {
        let one = self.schema_for(datastore).and_then(|s| one_form(s, path));
        match one.map(|p| to_string(&p)) {
            // the predicates of the one form can hold what a path cannot take back
            Some(text) if parse_path(&text).is_ok() => text,
            _ => to_string(path),
        }
    }
}
