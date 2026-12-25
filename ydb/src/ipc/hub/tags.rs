//! The tags of the content that an owner gets with `check` and `apply`
//! (docs/transaction-design.md).

use super::canon;
use super::path::parse_path;
use crate::ipc::delta::PRESENCE_TAG;
use crate::ipc::wire::Value;
use crate::path::{Path, Seg};
use crate::schema::{Found, SKind, SchemaSet};
use crate::yang::Schema;

/// The step of the list entry `entry`: its keys, or its position `i` if a key is missing.
pub(super) fn entry_step(keys: &[String], entry: &Value, i: usize) -> Seg {
    let kv = keys
        .iter()
        .map(|k| Some((k.clone(), entry.get(k)?.as_str()?.to_owned())))
        .collect::<Option<Vec<_>>>();
    match kv {
        Some(kv) if !kv.is_empty() => Seg::Keys(kv),
        _ => Seg::Index(i),
    }
}

/// The name of the node at `at` in the one form of the hub: with its module, if the node
/// above it is of another module or the node is at the first level.
fn shown(schema: &SchemaSet, at: &Path, name: &str) -> String {
    parse_path(&at.to_slash())
        .ok()
        .and_then(|p| canon::one_form(schema, &p))
        .and_then(|p| p.last().cloned())
        .map_or_else(
            || name.to_owned(),
            |last| match last.split_once('[') {
                Some((name, _)) => name.to_owned(),
                None => last,
            },
        )
}

fn members(schema: &SchemaSet, at: &Path, m: &[(String, Value)]) -> Value {
    let below = |(k, v): &(String, Value)| {
        let at = at.join(Seg::Key(k.clone()));
        (shown(schema, &at, k), with_schema_tags(schema, &at, v))
    };
    Value::Map(m.iter().map(below).collect())
}

/// `value`, which is at `at`, with a tag on each list, each leaf-list and each container
/// with presence, as `schema` tells. The tags that `value` has are not used.
pub(crate) fn with_schema_tags(schema: &SchemaSet, at: &Path, value: &Value) -> Value {
    let tagged = |tag: String, v: Value| Value::Tagged(tag, Box::new(v));
    let found = schema.find(at);
    match (value, found) {
        (Value::Tagged(_, inner), _) => with_schema_tags(schema, at, inner),
        (Value::Map(m), Some(Found::Node(n))) => match &n.kind {
            SKind::Container { presence: true, .. } => {
                tagged(PRESENCE_TAG.to_owned(), members(schema, at, m))
            }
            _ => members(schema, at, m),
        },
        (Value::Map(m), Some(Found::Root | Found::Entry(_))) => members(schema, at, m),
        (Value::List(l), Some(Found::Node(n))) => match &n.kind {
            SKind::List {
                keys, user_ordered, ..
            } => {
                let each = |(i, e): (usize, &Value)| {
                    with_schema_tags(schema, &at.join(entry_step(keys, e, i)), e)
                };
                let kind = if *user_ordered { "user-list" } else { "list" };
                let tag = format!("!ydb!{kind}:{}", keys.join(";"));
                tagged(tag, Value::List(l.iter().enumerate().map(each).collect()))
            }
            SKind::LeafList { user_ordered, .. } => {
                let tag = Schema::LeafList {
                    user_ordered: *user_ordered,
                    repeats: n.repeats(),
                };
                tagged(tag.tag(), value.clone())
            }
            _ => value.clone(),
        },
        _ => value.clone(),
    }
}

/// `value`, which is at `at`, with the tag of each container with presence. The other tags
/// and the names stay. A peer needs the tag to tell a container without members from the
/// rest of a removal (docs/local-data-design.md).
pub(crate) fn with_presence_tags(schema: &SchemaSet, at: &Path, value: &Value) -> Value {
    let entries = |l: &[Value]| match schema.find(at) {
        Some(Found::Node(n)) => match &n.kind {
            SKind::List { keys, .. } => {
                let each = |(i, e): (usize, &Value)| {
                    with_presence_tags(schema, &at.join(entry_step(keys, e, i)), e)
                };
                Value::List(l.iter().enumerate().map(each).collect())
            }
            _ => Value::List(l.to_vec()),
        },
        _ => Value::List(l.to_vec()),
    };
    match value {
        Value::Scalar(_) => value.clone(),
        Value::List(l) => entries(l),
        Value::Tagged(tag, inner) => {
            let inner = match &**inner {
                Value::List(l) => entries(l),
                other => with_presence_tags(schema, at, other),
            };
            match inner {
                // the value had the tag already
                Value::Tagged(..) => inner,
                inner => Value::Tagged(tag.clone(), Box::new(inner)),
            }
        }
        Value::Map(m) => {
            let below = |(k, v): &(String, Value)| {
                let at = at.join(Seg::Key(k.clone()));
                (k.clone(), with_presence_tags(schema, &at, v))
            };
            let members = Value::Map(m.iter().map(below).collect());
            match schema.find(at) {
                Some(Found::Node(n)) if matches!(n.kind, SKind::Container { presence: true }) => {
                    Value::Tagged(PRESENCE_TAG.to_owned(), Box::new(members))
                }
                _ => members,
            }
        }
    }
}

/// The content at `at` for an owner: `value` with the tags of `schema`, without each list,
/// each leaf-list and each container without presence that is empty. `None` is no content.
pub(crate) fn content(schema: &SchemaSet, at: &Path, value: &Value) -> Option<Value> {
    kept(with_schema_tags(schema, at, value))
}

/// `value` without its empty parts, or `None` if `value` itself is empty.
fn kept(value: Value) -> Option<Value> {
    let members = |m: Vec<(String, Value)>| {
        m.into_iter()
            .filter_map(|(k, v)| Some((k, kept(v)?)))
            .collect::<Vec<_>>()
    };
    match value {
        Value::Map(m) => Some(members(m)).filter(|m| !m.is_empty()).map(Value::Map),
        Value::Tagged(tag, inner) if tag == PRESENCE_TAG => match *inner {
            Value::Map(m) => Some(Value::Tagged(tag, Box::new(Value::Map(members(m))))),
            other => Some(Value::Tagged(tag, Box::new(other))),
        },
        // a list or a leaf-list: an entry stays, but its empty members go
        Value::Tagged(tag, inner) => match *inner {
            Value::List(l) if l.is_empty() => None,
            Value::List(l) => {
                let entry = |e: Value| match e {
                    Value::Map(m) => Value::Map(members(m)),
                    other => other,
                };
                let l = l.into_iter().map(entry).collect();
                Some(Value::Tagged(tag, Box::new(Value::List(l))))
            }
            other => Some(Value::Tagged(tag, Box::new(other))),
        },
        other => Some(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::wire::parse;

    const MODULE: &str = "module g { yang-version 1.1; namespace urn:g; prefix g;
  container sys {
    leaf name { type string; }
    leaf-list tag { type string; }
    leaf-list hop { ordered-by user; type string; }
    container log { presence on; leaf level { type uint8; } }
    list port { key 'name unit'; leaf name { type string; } leaf unit { type string; }
      container opt { presence on; } }
    list rule { ordered-by user; key id; leaf id { type string; } }
  }
}";

    /// A module that adds nodes to `/g:sys`.
    const MORE: &str = "module h { yang-version 1.1; namespace urn:h; prefix h;
  import g { prefix g; }
  augment /g:sys { leaf extra { type string; } leaf-list all { type string; } }
}";

    fn schema() -> SchemaSet {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("ydb-hub-tags-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = SchemaSet::new();
        for (name, text) in [("g.yang", MODULE), ("h.yang", MORE)] {
            let file = dir.join(name);
            std::fs::write(&file, text).unwrap();
            s.load_file(&file).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
        s
    }

    fn v(s: &str) -> Value {
        parse(s, &Default::default()).unwrap()
    }

    /// A text with `!ydb!` tags, without its `%TAG` line.
    fn tagged(s: &str) -> Value {
        let text = format!("%TAG !ydb! {}\n---\n{s}", crate::yaml::YDB_PREFIX);
        parse(
            &text,
            &crate::ipc::wire::Limits::default().with_owner_tags(),
        )
        .unwrap()
    }

    #[test]
    fn only_a_container_with_presence_gets_a_tag_for_a_subscriber() {
        // the lists have their tags already, and the names stay as they are
        let plain = tagged(
            "sys:\n  name: r1\n  tag: !ydb!leaf-list [a]\n  log: {}\n  \
             port: !ydb!list:name;unit\n    - {name: p, unit: '0', opt: {level: 1}}\n",
        );
        let got = with_presence_tags(&schema(), &Path::root(), &plain);
        let want = tagged(
            "sys:\n  name: r1\n  tag: !ydb!leaf-list [a]\n  log: !ydb!presence {}\n  \
             port: !ydb!list:name;unit\n    - {name: p, unit: '0', opt: !ydb!presence {level: 1}}\n",
        );
        assert_eq!(got, want);
        // a value below the root, and a value that has the tag
        let at = Path::parse("/sys/log").unwrap();
        let log = with_presence_tags(&schema(), &at, &v("{level: 3}"));
        assert_eq!(log, tagged("!ydb!presence {level: 3}"));
        assert_eq!(with_presence_tags(&schema(), &at, &log), log);
        // a container without presence, and a node that the schema does not have
        let name = Path::parse("/sys").unwrap();
        let sys = v("{name: r1}");
        assert_eq!(with_presence_tags(&schema(), &name, &sys), sys);
        let other = Path::parse("/nothing").unwrap();
        assert_eq!(with_presence_tags(&schema(), &other, &v("{}")), v("{}"));
    }

    #[test]
    fn each_list_leaf_list_and_presence_container_gets_its_tag() {
        let plain = v("{sys: {name: r1, tag: [a], hop: [x], log: {level: 3}, \
             port: [{name: p, unit: '0', opt: {}}], rule: [{id: '1'}]}}");
        let got = with_schema_tags(&schema(), &Path::root(), &plain);
        let want = tagged(
            "g:sys:\n  name: r1\n  tag: !ydb!leaf-list [a]\n  hop: !ydb!user-leaf-list [x]\n  \
             log: !ydb!presence {level: 3}\n  \
             port: !ydb!list:name;unit\n    - {name: p, unit: '0', opt: !ydb!presence {}}\n  \
             rule: !ydb!user-list:id\n    - {id: '1'}\n",
        );
        assert_eq!(got, want);
        // only the name of the first level changes: it gets its module
        let Value::Map(top) = got.untagged() else {
            panic!("{got:?}")
        };
        assert_eq!(top[0].1, *plain.get("sys").unwrap());
    }

    #[test]
    fn a_member_of_another_module_than_its_parent_has_the_name_of_its_module() {
        let at = Path::parse("/sys").unwrap();
        let got = with_schema_tags(&schema(), &at, &v("{name: r1, extra: e, all: [x]}"));
        let want = tagged("name: r1\nh:extra: e\nh:all: !ydb!leaf-list [x]\n");
        assert_eq!(got, want);
    }

    #[test]
    fn content_drops_a_list_and_a_plain_container_that_are_empty() {
        let s = schema();
        let at = Path::parse("/sys").unwrap();
        // a container with presence stays, also without members
        let got = content(&s, &at, &v("{name: r1, tag: [], port: [], log: {}}"));
        assert_eq!(got, Some(tagged("name: r1\nlog: !ydb!presence {}\n")));
        // nothing is left
        assert_eq!(content(&s, &at, &v("{tag: [], port: []}")), None);
        assert_eq!(
            content(&s, &Path::parse("/sys/port").unwrap(), &v("[]")),
            None
        );
        assert_eq!(content(&s, &Path::root(), &v("{sys: {}}")), None);
        // an entry of a list stays as it is
        let got = content(&s, &at, &v("{port: [{name: p, unit: '0'}]}"));
        assert_eq!(
            got,
            Some(tagged(
                "port: !ydb!list:name;unit\n  - {name: p, unit: '0'}\n"
            ))
        );
    }

    #[test]
    fn a_value_below_a_path_gets_the_tags_of_that_path() {
        let at = Path::parse("/sys/log").unwrap();
        let got = with_schema_tags(&schema(), &at, &v("{level: 3}"));
        assert_eq!(got, tagged("!ydb!presence {level: 3}"));
    }

    #[test]
    fn a_value_that_the_schema_does_not_know_gets_no_tag() {
        let plain = v("{other: {x: [1, 2]}}");
        let got = with_schema_tags(&schema(), &Path::root(), &plain);
        assert_eq!(got, plain);
    }
}
