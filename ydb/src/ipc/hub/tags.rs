//! The tags of the content that an owner gets with `check` and `apply`
//! (docs/transaction-design.md).

use crate::ipc::delta::PRESENCE_TAG;
use crate::ipc::wire::Value;
use crate::path::{Path, Seg};
use crate::schema::{Found, SKind, SchemaSet};

/// The step of the list entry `entry`: its keys, or its position `i` if a key is missing.
fn entry_step(keys: &[String], entry: &Value, i: usize) -> Seg {
    let kv = keys
        .iter()
        .map(|k| Some((k.clone(), entry.get(k)?.as_str()?.to_owned())))
        .collect::<Option<Vec<_>>>();
    match kv {
        Some(kv) if !kv.is_empty() => Seg::Keys(kv),
        _ => Seg::Index(i),
    }
}

fn members(schema: &SchemaSet, at: &Path, m: &[(String, Value)]) -> Value {
    let below = |(k, v): &(String, Value)| {
        let v = with_schema_tags(schema, &at.join(Seg::Key(k.clone())), v);
        (k.clone(), v)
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
                let kind = if *user_ordered {
                    "user-leaf-list"
                } else {
                    "leaf-list"
                };
                tagged(format!("!ydb!{kind}"), value.clone())
            }
            _ => value.clone(),
        },
        _ => value.clone(),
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

    fn schema() -> SchemaSet {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("ydb-hub-tags-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("g.yang");
        std::fs::write(&file, MODULE).unwrap();
        let mut s = SchemaSet::new();
        s.load_file(&file).unwrap();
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
    fn each_list_leaf_list_and_presence_container_gets_its_tag() {
        let plain = v("{sys: {name: r1, tag: [a], hop: [x], log: {level: 3}, \
             port: [{name: p, unit: '0', opt: {}}], rule: [{id: '1'}]}}");
        let got = with_schema_tags(&schema(), &Path::root(), &plain);
        let want = tagged(
            "sys:\n  name: r1\n  tag: !ydb!leaf-list [a]\n  hop: !ydb!user-leaf-list [x]\n  \
             log: !ydb!presence {level: 3}\n  \
             port: !ydb!list:name;unit\n    - {name: p, unit: '0', opt: !ydb!presence {}}\n  \
             rule: !ydb!user-list:id\n    - {id: '1'}\n",
        );
        assert_eq!(got, want);
        assert_eq!(got.untagged(), plain);
    }

    #[test]
    fn a_value_below_a_path_gets_the_tags_of_that_path() {
        let at = Path::parse("/sys/log").unwrap();
        let got = with_schema_tags(&schema(), &at, &v("{level: 3}"));
        assert_eq!(got, tagged("!ydb!presence {level: 3}"));
    }

    #[test]
    fn a_value_that_the_schema_does_not_know_gets_no_tag() {
        let plain = v("{other: {x: [1, 2]}, sys: {name: r1}}");
        let got = with_schema_tags(&schema(), &Path::root(), &plain);
        assert_eq!(got, plain);
    }
}
