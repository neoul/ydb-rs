//! The nodes of a content that a path of an owner names (docs/register-design.md, "The
//! paths of an owner that examines or applies").

use super::path::{same, to_string, Seg as Pat};
use super::tags::entry_step;
use crate::ipc::wire::Value;
use crate::node::Node;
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
            let Some(name) = member_level(Seg::Key(name.clone())) else {
                continue;
            };
            let fits = match step {
                Pat::Lit(l) => same(l, &name),
                _ => true,
            };
            if fits {
                levels.push(name);
                walk(below, rest, levels, found);
                levels.pop();
            }
        }
    }
    let mut found = Vec::new();
    walk(content, pattern, &mut Vec::new(), &mut found);
    found
}

/// The level of a member of a mapping: its name, with the escapes of a path. `None`: no path
/// can name the member.
fn member_level(name: Seg) -> Option<String> {
    super::path::levels_of(&Path::root().join(name))?.pop()
}

/// The level of a step of a path to an entry: `[name=e0]`.
fn level(step: Seg) -> String {
    let text = Path::root()
        .join(Seg::Key("x".into()))
        .join(step)
        .to_slash();
    text.strip_prefix("/x").map_or(text.clone(), str::to_owned)
}

/// The members of `node`, which is at `levels`, each with its level. With `only`, the
/// result can have only the member that this step names: this is a shorter way, and a
/// result with more members is correct too. `None`: the content of the node has no members
/// that a path can name.
fn members<'n>(
    schema: Option<&SchemaSet>,
    levels: &[String],
    node: &'n Node,
    only: Option<&Seg>,
) -> Option<Vec<(String, &'n Node)>> {
    use crate::yang::Schema as Tag;
    let list = matches!(node.schema(), Some(Tag::List { .. }));
    if node.is_mapping() && !list {
        // Without a schema, a step of a path is a member of a mapping.
        if schema.is_none() && matches!(node.schema(), Some(Tag::LeafList { .. })) {
            return None;
        }
        if let Some(Seg::Key(_)) = only {
            let one = node.entry_at(only?);
            let named = one.and_then(|(_, seg, n)| Some((member_level(seg)?, n)));
            return Some(named.into_iter().collect());
        }
        let all = node
            .children()
            .filter_map(|(k, n)| Some((member_level(k.to_seg())?, n)));
        return Some(all.collect());
    }
    if !node.is_branch() {
        return None;
    }
    // a list or a leaf-list: the schema tells what an entry is. Without a schema, the tag
    // of a list in the tree has its keys.
    let tagged = match (schema, node.schema()) {
        (None, Some(Tag::List { keys, .. })) => Some(keys),
        _ => None,
    };
    let found = match tagged {
        Some(_) => None,
        None => {
            let at = Path::parse(&to_string(levels)).ok()?;
            let Some(Found::Node(found)) = schema?.find(&at) else {
                return None;
            };
            Some(found)
        }
    };
    let kind = found.map(|f| &f.kind);
    let keys = match (tagged, kind) {
        (Some(keys), _) => Some(keys),
        (None, Some(SKind::List { keys, .. })) => Some(keys.clone()),
        _ => None,
    };
    match (keys.as_ref(), kind) {
        (Some(keys), _) => {
            let step = |entry: &Node, i: usize| {
                let values = crate::yang::key_values(entry, keys).filter(|v| !v.is_empty());
                match values {
                    Some(v) => {
                        let pair = |(k, v): (&String, &str)| (k.clone(), v.to_owned());
                        Seg::Keys(keys.iter().zip(v).map(pair).collect())
                    }
                    None => Seg::Index(i),
                }
            };
            if let Some((i, _, entry)) = only.and_then(|seg| node.entry_at(seg)) {
                return Some(vec![(level(step(entry, i)), entry)]);
            }
            if only.is_some_and(|seg| matches!(seg, Seg::Keys(_))) && list {
                // the list has no entry with these keys
                return Some(Vec::new());
            }
            let all = node.children().enumerate();
            Some(all.map(|(i, (_, e))| (level(step(e, i)), e)).collect())
        }
        (None, Some(SKind::LeafList { .. })) => {
            let value = |n: &'n Node| {
                let step = Seg::Keys(vec![(".".into(), n.as_str()?.to_owned())]);
                Some((level(step), n))
            };
            node.children().map(|(_, n)| value(n)).collect()
        }
        _ => None,
    }
}

/// The nodes of the tree `root` that `pattern` matches and that are at the path `touched`,
/// above it or below it, each with its path. `schema` is the schema of the datastore, if
/// it has one. The result can have more nodes that the pattern matches: a caller that
/// compares two trees finds no difference there (docs/transaction-design.md).
pub(super) fn near<'n>(
    schema: Option<&SchemaSet>,
    root: &'n Node,
    pattern: &[Pat],
    touched: &[Seg],
) -> Vec<(Vec<String>, &'n Node)> {
    fn walk<'n>(
        schema: Option<&SchemaSet>,
        levels: &mut Vec<String>,
        node: &'n Node,
        pattern: &[Pat],
        touched: &[Seg],
        found: &mut Vec<(Vec<String>, &'n Node)>,
    ) {
        let Some((first, rest)) = pattern.split_first() else {
            return found.push((levels.clone(), node));
        };
        let fits = |level: &str| match first {
            // Without a schema, a step of the pattern is a member of a mapping: an entry
            // `[name=e0]` and a member `e0` are the same level.
            Pat::Lit(l) => {
                let form = schema.is_none() || l.starts_with('[') == level.starts_with('[');
                form && same(l, level)
            }
            Pat::One => true,
            Pat::Any => false,
        };
        let Some(below) = members(schema, levels, node, touched.first()) else {
            return;
        };
        let touched = touched.get(1..).unwrap_or_default();
        for (level, child) in below {
            if fits(&level) {
                levels.push(level);
                walk(schema, levels, child, rest, touched, found);
                levels.pop();
            }
        }
    }
    let mut found = Vec::new();
    walk(schema, &mut Vec::new(), root, pattern, touched, &mut found);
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

    /// The nodes of the tree of the same content that `pattern` matches near `touched`, in
    /// the order of their paths.
    fn found_near(pattern: &str, touched: &str) -> Vec<String> {
        use crate::ipc::hub::path::parse_path;
        use crate::ipc::hub::store::{Backend, TreeStore};
        use crate::ipc::op::EditKind;
        let schema = std::sync::Arc::new(schema());
        let mut store = TreeStore::checked("s", schema.clone(), false);
        let content = parse(
            "{ifs: {limit: 4, tag: [a, b], interface: [\
               {name: e0, mtu: 1500, ospf: {area: 0}, unit: [{id: '0', vlan: 10}, {id: '1'}]}, \
               {name: e1, unit: [{id: '0', vlan: 20}]}]}}",
            &Default::default(),
        )
        .unwrap();
        store
            .edit(&[(EditKind::Merge, Vec::new(), Some(content))])
            .unwrap();
        let pattern = parse_pattern(pattern).unwrap();
        let touched = Path::parse(&to_string(&parse_path(touched).unwrap())).unwrap();
        let all = near(Some(&schema), store.tree(), &pattern, touched.segments());
        let mut all: Vec<String> = all.iter().map(|(p, _)| to_string(p)).collect();
        all.sort();
        all
    }

    #[test]
    fn a_pattern_near_a_touched_path_gives_the_nodes_at_it_above_it_and_below_it() {
        // above the touched path, and at it
        let mtu = "/ifs/interface[name=e0]/mtu";
        assert_eq!(
            found_near("/ifs/interface[name=*]", mtu),
            ["/ifs/interface[name=e0]"]
        );
        assert_eq!(found_near("/ifs/interface[name=*]/mtu", mtu), [mtu]);
        assert_eq!(found_near("/", mtu), ["/"]);
        assert_eq!(found_near("/ifs/interface", mtu), ["/ifs/interface"]);
        // below the touched path: each node that the pattern matches there
        assert_eq!(
            found_near(
                "/ifs/interface[name=*]/unit[id=*]/vlan",
                "/ifs/interface[name=e0]"
            ),
            ["/ifs/interface[name=e0]/unit[id=0]/vlan"]
        );
        assert_eq!(
            found_near("/ifs/interface[name=*]", "/ifs"),
            ["/ifs/interface[name=e0]", "/ifs/interface[name=e1]"]
        );
        assert_eq!(
            found_near("/ifs/interface[name=*]", "/"),
            ["/ifs/interface[name=e0]", "/ifs/interface[name=e1]"]
        );
        // a value of a leaf-list
        assert!(found_near("/ifs/tag[.=b]", "/ifs/tag").contains(&"/ifs/tag[.=b]".to_owned()));
        assert!(found_near("/ifs/tag/*", "/ifs/tag[.=a]").contains(&"/ifs/tag[.=a]".to_owned()));
    }

    #[test]
    fn a_pattern_gives_no_node_that_is_not_near_the_touched_path() {
        let mtu = "/ifs/interface[name=e0]/mtu";
        // another entry, another member, and a node that the tree does not have
        assert!(found_near("/ifs/interface[name=e1]", mtu).is_empty());
        assert!(found_near("/ifs/limit", mtu).is_empty());
        assert!(found_near("/ifs/interface[name=*]/ospf", mtu).is_empty());
        assert!(found_near("/ifs/interface[name=*]", "/ifs/interface[name=e9]/mtu").is_empty());
        assert!(found_near("/ifs/interface[name=*]/mtu", "/ifs/interface[name=e1]").is_empty());
        assert!(found_near("/other", "/").is_empty());
    }

    #[test]
    fn without_a_schema_a_pattern_near_a_touched_path_follows_the_mappings() {
        use crate::ipc::hub::store::{Backend, TreeStore};
        use crate::ipc::op::EditKind;
        let mut store = TreeStore::new("s");
        let content = parse("{a: {b: {c: 1}, d: {c: 2}}, x: 1}", &Default::default()).unwrap();
        store
            .edit(&[(EditKind::Merge, Vec::new(), Some(content))])
            .unwrap();
        let found = |pattern: &str, touched: &str| {
            let pattern = parse_pattern(pattern).unwrap();
            let touched = Path::parse(touched).unwrap();
            let all = near(None, store.tree(), &pattern, touched.segments());
            let mut all: Vec<String> = all.iter().map(|(p, _)| to_string(p)).collect();
            all.sort();
            all
        };
        assert_eq!(found("/a/*", "/a/b/c"), ["/a/b"]);
        assert_eq!(found("/a/*/c", "/a"), ["/a/b/c", "/a/d/c"]);
        assert_eq!(found("/a/b", "/a/b"), ["/a/b"]);
        assert!(found("/a/d", "/a/b/c").is_empty());
        assert!(found("/a/b/c/e", "/a/b").is_empty());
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
