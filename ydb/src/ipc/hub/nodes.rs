//! The nodes of a content that a path of an owner names (docs/register-design.md, "The
//! paths of an owner that examines or applies").

use super::path::{same, to_string, Seg as Pat};
use super::tags::entry_step;
use crate::ipc::wire::Value;
use crate::path::{Path, Seg};
use crate::schema::{Found, SKind, SchemaSet};

/// The level of the entry `entry` of the list at `levels`: `[name=e0]`, or `[.=v]` for a
/// value of a leaf-list. `None` if the node is not a list and not a leaf-list of the schema.
fn entry_level(schema: &SchemaSet, levels: &[String], entry: &Value, i: usize) -> Option<String> {
    let at = Path::parse(&to_string(levels)).ok()?;
    let Some(Found::Node(n)) = schema.find(&at) else {
        return None;
    };
    let step = match &n.kind {
        SKind::List { keys, .. } => entry_step(keys, entry, i),
        SKind::LeafList { .. } => Seg::Keys(vec![(".".into(), entry.as_str()?.to_owned())]),
        _ => return None,
    };
    let text = Path::root()
        .join(Seg::Key("x".into()))
        .join(step)
        .to_slash();
    text.strip_prefix("/x").map(str::to_owned)
}

fn walk(
    schema: &SchemaSet,
    levels: &mut Vec<String>,
    value: &Value,
    pattern: &[Pat],
    found: &mut Vec<Vec<String>>,
) {
    let Some((first, rest)) = pattern.split_first() else {
        return found.push(levels.clone());
    };
    let fits = |level: &str| match first {
        Pat::Lit(l) => l.starts_with('[') == level.starts_with('[') && same(l, level),
        Pat::One => true,
        Pat::Any => false,
    };
    match value {
        Value::Tagged(_, inner) => walk(schema, levels, inner, pattern, found),
        Value::Scalar(_) => {}
        Value::Map(m) => {
            for (name, below) in m.iter().filter(|(name, _)| fits(name)) {
                levels.push(name.clone());
                walk(schema, levels, below, rest, found);
                levels.pop();
            }
        }
        Value::List(l) => {
            for (i, entry) in l.iter().enumerate() {
                let Some(level) = entry_level(schema, levels, entry, i) else {
                    return;
                };
                if fits(&level) {
                    levels.push(level);
                    walk(schema, levels, entry, rest, found);
                    levels.pop();
                }
            }
        }
    }
}

/// The path of each node of `content` that `pattern` matches, in the order of the content.
/// `content` is the content of a datastore with `schema`. `*` matches one member of a
/// container or one entry of a list.
pub(super) fn matched(schema: &SchemaSet, content: &Value, pattern: &[Pat]) -> Vec<Vec<String>> {
    let mut found = Vec::new();
    walk(schema, &mut Vec::new(), content, pattern, &mut found);
    found
}

/// The path of each node of `content` that `pattern` matches, without a schema: a step
/// of the pattern is a member of a mapping.
pub(super) fn plain_matched(content: &Value, pattern: &[Pat]) -> Vec<Vec<String>> {
    fn walk(at: &Value, rest: &[Pat], levels: &mut Vec<String>, found: &mut Vec<Vec<String>>) {
        let Some((step, rest)) = rest.split_first() else {
            return found.push(levels.clone());
        };
        let Value::Map(members) = at else {
            return;
        };
        for (name, below) in members {
            let fits = match step {
                Pat::Lit(l) => same(l, name),
                _ => true,
            };
            if fits {
                levels.push(name.clone());
                walk(below, rest, levels, found);
                levels.pop();
            }
        }
    }
    let mut found = Vec::new();
    walk(content, pattern, &mut Vec::new(), &mut found);
    found
}

/// If the patterns `a` and `b` can match the same node, or a node and a node below it.
pub(super) fn overlap(a: &[Pat], b: &[Pat]) -> bool {
    a.iter().zip(b).all(|pair| match pair {
        (Pat::Lit(x), Pat::Lit(y)) => same(x, y),
        _ => true,
    })
}

#[cfg(test)]
mod tests {
    use super::super::path::parse_pattern;
    use super::*;
    use crate::ipc::wire::parse;

    const MODULE: &str = "module n { yang-version 1.1; namespace urn:n; prefix n;
  container ifs {
    leaf limit { type uint8; }
    list interface { key name; leaf name { type string; } leaf mtu { type uint16; }
      container ospf { presence on; leaf area { type uint8; } }
      list unit { key id; leaf id { type string; } leaf vlan { type uint16; } } }
    leaf-list tag { type string; }
  }
}";

    fn schema() -> SchemaSet {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("ydb-hub-nodes-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("n.yang");
        std::fs::write(&file, MODULE).unwrap();
        let mut s = SchemaSet::new();
        s.load_file(&file).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        s
    }

    fn found(pattern: &str) -> Vec<String> {
        let content = parse(
            "{ifs: {limit: 4, tag: [a, b], interface: [\
               {name: e0, mtu: 1500, ospf: {area: 0}, unit: [{id: '0', vlan: 10}, {id: '1'}]}, \
               {name: e1, unit: [{id: '0', vlan: 20}]}]}}",
            &Default::default(),
        )
        .unwrap();
        let pattern = parse_pattern(pattern).unwrap();
        let all = matched(&schema(), &content, &pattern);
        all.iter().map(|p| to_string(p)).collect()
    }

    #[test]
    fn a_fixed_path_matches_its_node_if_the_content_has_it() {
        assert_eq!(found("/ifs/limit"), ["/ifs/limit"]);
        assert_eq!(found("/ifs/interface"), ["/ifs/interface"]);
        assert_eq!(
            found("/ifs/interface[name=e1]/unit[id=0]/vlan"),
            ["/ifs/interface[name=e1]/unit[id=0]/vlan"]
        );
        assert_eq!(found("/"), ["/"]);
        // a node that the content does not have
        assert!(found("/ifs/interface[name=e9]").is_empty());
        assert!(found("/ifs/interface[name=e1]/mtu").is_empty());
        assert!(found("/other").is_empty());
    }

    #[test]
    fn a_pattern_matches_each_entry_of_a_list_and_each_member() {
        assert_eq!(
            found("/ifs/interface[name=*]"),
            ["/ifs/interface[name=e0]", "/ifs/interface[name=e1]"]
        );
        // only the entries that have the node
        assert_eq!(
            found("/ifs/interface[name=*]/mtu"),
            ["/ifs/interface[name=e0]/mtu"]
        );
        assert_eq!(
            found("/ifs/interface[name=*]/ospf"),
            ["/ifs/interface[name=e0]/ospf"]
        );
        assert_eq!(
            found("/ifs/interface[name=*]/unit[id=*]/vlan"),
            [
                "/ifs/interface[name=e0]/unit[id=0]/vlan",
                "/ifs/interface[name=e1]/unit[id=0]/vlan"
            ]
        );
        assert_eq!(
            found("/ifs/*"),
            ["/ifs/limit", "/ifs/tag", "/ifs/interface"]
        );
        // a name does not match an entry
        assert!(found("/ifs/interface/mtu").is_empty());
        // a value of a leaf-list is a node
        assert_eq!(found("/ifs/tag[.=b]"), ["/ifs/tag[.=b]"]);
        assert_eq!(found("/ifs/tag/*"), ["/ifs/tag[.=a]", "/ifs/tag[.=b]"]);
        assert!(found("/ifs/tag[.=c]").is_empty());
    }

    #[test]
    fn two_patterns_overlap_if_one_node_can_be_in_both() {
        let p = |s: &str| parse_pattern(s).unwrap();
        let yes = [
            ("/a", "/a"),
            ("/a", "/a/b"),
            ("/a/l[k=*]/x", "/a/l[k=1]"),
            ("/a/*", "/a/b/c"),
            ("/", "/a"),
        ];
        for (a, b) in yes {
            assert!(overlap(&p(a), &p(b)) && overlap(&p(b), &p(a)), "{a} {b}");
        }
        let no = [
            ("/a/b", "/a/c"),
            ("/a/l[k=*]/x", "/a/l[k=*]/y"),
            ("/a/l[k=1]", "/a/l[k=2]"),
        ];
        for (a, b) in no {
            assert!(!overlap(&p(a), &p(b)), "{a} {b}");
        }
    }
}
