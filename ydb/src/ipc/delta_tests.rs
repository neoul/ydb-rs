//! The list of differences of two tagged contents (docs/transaction-design.md).

use std::sync::Arc;

use super::delta::{deltas, plain_deltas, value_at, Delta, DeltaOp};
use crate::ipc::hub::path::{parse_path, to_string};
use crate::ipc::hub::store::{Backend, Entry, TreeStore};
use crate::ipc::hub::tags::with_schema_tags;
use crate::ipc::op::EditKind;
use crate::ipc::wire::{parse, Value};
use crate::path::Path;
use crate::schema::SchemaSet;

const MODULE: &str = "module d { yang-version 1.1; namespace urn:d; prefix d;
  container sys {
    leaf name { type string; }
    leaf mtu { type uint16; }
    leaf-list tag { type string; }
    container log { presence on; leaf level { type uint8; } }
  }
  container ports {
    list port {
      key name;
      leaf name { type string; }
      leaf id { type uint32; }
      list address { key ip; leaf ip { type string; } leaf len { type uint8; } }
    }
    list rule { ordered-by user; key id; leaf id { type string; } leaf act { type string; } }
  }
}";

fn schema() -> Arc<SchemaSet> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-ipc-delta-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("d.yang");
    std::fs::write(&file, MODULE).unwrap();
    let mut s = SchemaSet::new();
    s.load_file(&file).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    Arc::new(s)
}

fn v(s: &str) -> Value {
    parse(s, &Default::default()).unwrap()
}

fn merge(path: &str, yaml: &str) -> Entry {
    (EditKind::Merge, parse_path(path).unwrap(), Some(v(yaml)))
}

fn delete(path: &str) -> Entry {
    (EditKind::Delete, parse_path(path).unwrap(), None)
}

/// The content after `entries`, from nothing, with the tags that an owner gets.
fn content(schema: &Arc<SchemaSet>, entries: &[Entry]) -> Value {
    let mut s = TreeStore::checked("s", schema.clone(), false);
    if !entries.is_empty() {
        s.edit(entries).unwrap();
    }
    with_schema_tags(schema, &Path::root(), &s.content())
}

type Row = (DeltaOp, String, Option<Value>, Option<Value>);

/// An entry as text: the operation, the path, the old and the new value without tags.
fn row(d: Delta) -> Row {
    let plain = |v: Option<Value>| v.map(|v| v.untagged());
    (d.op, to_string(&d.path), plain(d.old), plain(d.new))
}

/// The differences from the content of `before` to that content with `then`.
fn changes(before: &[Entry], then: &[Entry]) -> Vec<Row> {
    let schema = schema();
    let old = content(&schema, before);
    let all: Vec<Entry> = before.iter().chain(then).cloned().collect();
    let new = content(&schema, &all);
    let found = deltas(&Path::root(), Some(&old), Some(&new));
    found.into_iter().map(row).collect()
}

const BASE: &str = "{name: r1, mtu: 1500}";

#[test]
fn a_changed_leaf_is_one_modified_entry_with_old_and_new() {
    let got = changes(&[merge("/sys", BASE)], &[merge("/sys/mtu", "9000")]);
    let want = (
        DeltaOp::Modified,
        "/d:sys/mtu".to_owned(),
        Some(v("1500")),
        Some(v("9000")),
    );
    assert_eq!(got, vec![want]);
}

#[test]
fn a_new_leaf_is_created_and_a_leaf_that_goes_is_deleted() {
    let got = changes(
        &[merge("/sys", BASE)],
        &[delete("/sys/mtu"), merge("/sys/tag", "[a]")],
    );
    assert_eq!(
        got,
        vec![
            (
                DeltaOp::Deleted,
                "/d:sys/mtu".to_owned(),
                Some(v("1500")),
                None
            ),
            (
                DeltaOp::Created,
                "/d:sys/tag[.=a]".to_owned(),
                None,
                Some(v("a"))
            ),
        ]
    );
}

#[test]
fn a_new_list_entry_is_one_created_entry_with_its_whole_value() {
    let got = changes(
        &[merge("/sys", BASE)],
        &[merge(
            "/ports/port[name=p1]",
            "{id: 1, address: [{ip: 10.0.0.1, len: 24}]}",
        )],
    );
    assert_eq!(got.len(), 1, "{got:?}");
    let (op, path, old, new) = &got[0];
    assert_eq!(
        (*op, path.as_str(), old),
        (DeltaOp::Created, "/d:ports/port[name=p1]", &None)
    );
    assert_eq!(
        new,
        &Some(v("{address: [{ip: 10.0.0.1, len: 24}], id: 1, name: p1}"))
    );
}

#[test]
fn a_deleted_list_entry_is_one_deleted_entry_with_its_whole_value() {
    let got = changes(
        &[
            merge("/ports/port[name=p1]", "{id: 1}"),
            merge("/ports/port[name=p2]", "{id: 2}"),
        ],
        &[delete("/ports/port[name=p1]")],
    );
    let want = (
        DeltaOp::Deleted,
        "/d:ports/port[name=p1]".to_owned(),
        Some(v("{id: 1, name: p1}")),
        None,
    );
    assert_eq!(got, vec![want]);
}

#[test]
fn a_leaf_list_entry_is_created_and_deleted_alone() {
    let got = changes(
        &[merge("/sys/tag", "[a, b]")],
        &[delete("/sys/tag[.=a]"), merge("/sys/tag", "[c]")],
    );
    assert_eq!(
        got,
        vec![
            (
                DeltaOp::Deleted,
                "/d:sys/tag[.=a]".to_owned(),
                Some(v("a")),
                None
            ),
            (
                DeltaOp::Created,
                "/d:sys/tag[.=c]".to_owned(),
                None,
                Some(v("c"))
            ),
        ]
    );
}

#[test]
fn a_presence_container_is_created_and_deleted_as_one_entry() {
    let base = [merge("/sys", BASE)];
    let got = changes(&base, &[merge("/sys/log", "{level: 3}")]);
    let created = (
        DeltaOp::Created,
        "/d:sys/log".to_owned(),
        None,
        Some(v("{level: 3}")),
    );
    assert_eq!(got, vec![created]);
    let with = [merge("/sys", BASE), merge("/sys/log", "{level: 3}")];
    let got = changes(&with, &[delete("/sys/log")]);
    let deleted = (
        DeltaOp::Deleted,
        "/d:sys/log".to_owned(),
        Some(v("{level: 3}")),
        None,
    );
    assert_eq!(got, vec![deleted]);
}

#[test]
fn the_same_content_gives_no_entry() {
    let got = changes(&[merge("/sys", BASE)], &[merge("/sys/mtu", "1500")]);
    assert_eq!(got, vec![]);
    assert_eq!(changes(&[], &[]), vec![]);
}

#[test]
fn a_changed_leaf_in_a_list_entry_that_stays_is_modified_at_the_leaf() {
    let got = changes(
        &[merge(
            "/ports/port[name=p1]",
            "{id: 1, address: [{ip: 10.0.0.1, len: 24}]}",
        )],
        &[merge("/ports/port[name=p1]/address[ip=10.0.0.1]/len", "25")],
    );
    let want = (
        DeltaOp::Modified,
        "/d:ports/port[name=p1]/address[ip=10.0.0.1]/len".to_owned(),
        Some(v("24")),
        Some(v("25")),
    );
    assert_eq!(got, vec![want]);
}

#[test]
fn deletes_come_first_and_lower_nodes_first() {
    let got = changes(
        &[
            merge("/sys", BASE),
            merge(
                "/ports/port[name=p1]",
                "{id: 1, address: [{ip: 10.0.0.1, len: 24}]}",
            ),
        ],
        &[
            merge("/sys/name", "r2"),
            merge("/ports/port[name=p2]", "{id: 2}"),
            delete("/ports/port[name=p1]/address[ip=10.0.0.1]"),
            delete("/sys/mtu"),
        ],
    );
    let order: Vec<(DeltaOp, &str)> = got.iter().map(|d| (d.0, d.1.as_str())).collect();
    assert_eq!(
        order,
        vec![
            (
                DeltaOp::Deleted,
                "/d:ports/port[name=p1]/address[ip=10.0.0.1]"
            ),
            (DeltaOp::Deleted, "/d:sys/mtu"),
            (DeltaOp::Created, "/d:ports/port[name=p2]"),
            (DeltaOp::Modified, "/d:sys/name"),
        ]
    );
}

#[test]
fn the_differences_at_a_path_have_only_the_entries_at_it_and_below() {
    let at = Path::parse("/d:sys/mtu").unwrap();
    let (was, now) = (v("1500"), v("9000"));
    let found = deltas(&at, Some(&was), Some(&now));
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].op, to_string(&found[0].path)),
        (DeltaOp::Modified, "/d:sys/mtu".into())
    );
    // a node that was not there, and a node that goes
    let found = deltas(&at, None, Some(&now));
    assert_eq!((found[0].op, &found[0].new), (DeltaOp::Created, &Some(now)));
    let found = deltas(&at, Some(&was), None);
    assert_eq!((found[0].op, &found[0].old), (DeltaOp::Deleted, &Some(was)));
    assert!(deltas(&at, None, None).is_empty());
}

#[test]
fn the_differences_below_a_path_start_with_that_path() {
    let schema = schema();
    let old = content(&schema, &[merge("/sys", BASE)]);
    let new = content(&schema, &[merge("/sys", "{name: r1, mtu: 9000, tag: [a]}")]);
    let at = Path::parse("/d:sys").unwrap();
    let found = deltas(&at, value_at(&old, &at), value_at(&new, &at));
    let paths: Vec<String> = found.iter().map(|d| to_string(&d.path)).collect();
    assert_eq!(paths, ["/d:sys/mtu", "/d:sys/tag[.=a]"]);
}

#[test]
fn a_mapping_without_a_tag_in_one_tree_gives_the_entries_of_its_members() {
    // the same content as a presence container, but no tag tells that it is one
    let old = v("{'d:sys': {name: r1}}");
    let new = v("{'d:sys': {name: r1, log: {level: 3}}}");
    let got: Vec<Row> = deltas(&Path::root(), Some(&old), Some(&new))
        .into_iter()
        .map(row)
        .collect();
    let want = (
        DeltaOp::Created,
        "/d:sys/log/level".to_owned(),
        None,
        Some(v("3")),
    );
    assert_eq!(got, vec![want]);
}

#[test]
fn a_user_ordered_list_that_changes_is_one_modified_entry() {
    let got = changes(
        &[merge("/ports/rule[id=a]", "{act: permit}")],
        &[merge("/ports/rule[id=b]", "{act: deny}")],
    );
    let want = (
        DeltaOp::Modified,
        "/d:ports/rule".to_owned(),
        Some(v("[{act: permit, id: a}]")),
        Some(v("[{act: permit, id: a}, {act: deny, id: b}]")),
    );
    assert_eq!(got, vec![want]);
}

#[test]
fn a_list_without_a_tag_that_changes_is_one_modified_entry() {
    // without a tag no key is known, so the entries cannot be compared
    let old = v("{port: [{name: p1, id: 1}]}");
    let new = v("{port: [{name: p1, id: 2}]}");
    let got: Vec<Row> = deltas(&Path::root(), Some(&old), Some(&new))
        .into_iter()
        .map(row)
        .collect();
    let want = (
        DeltaOp::Modified,
        "/port".to_owned(),
        Some(v("[{name: p1, id: 1}]")),
        Some(v("[{name: p1, id: 2}]")),
    );
    assert_eq!(got, vec![want]);
}

#[test]
fn a_key_with_special_characters_gives_the_path_of_the_hub() {
    use crate::path::Seg;
    for key in ["a/b", "x]y", "it's", "a b", "q\"r"] {
        let segs = [
            Seg::Key("ports".into()),
            Seg::Key("port".into()),
            Seg::Keys(vec![("name".into(), key.into())]),
        ];
        let entry = parse_path(&Path::from_segments(segs).to_slash()).unwrap();
        let then = [(EditKind::Merge, entry.clone(), Some(v("{id: 1}")))];
        let got = changes(&[merge("/sys", BASE)], &then);
        assert_eq!(got.len(), 1, "{key:?}: {got:?}");
        // the path of the entry is the path that the hub reads as the same node
        let shown = parse_path(&got[0].1).unwrap();
        assert_eq!(shown[0], "d:ports", "{key:?}");
        assert_eq!(shown[1..], entry[1..], "{key:?}");
        assert_eq!(got[0].0, DeltaOp::Created);
        let name = got[0].3.as_ref().and_then(|e| e.get("name")).cloned();
        assert_eq!(name, Some(Value::scalar(key)), "{key:?}");
    }
}

#[test]
fn the_value_at_a_path_is_found_in_the_content() {
    let schema = schema();
    let all = content(
        &schema,
        &[
            merge("/sys", "{name: r1, tag: [a, b]}"),
            merge("/ports/port[name=p1]", "{id: 1}"),
        ],
    );
    let at = |path: &str| value_at(&all, &Path::parse(path).unwrap()).map(Value::untagged);
    assert_eq!(at("/d:sys/name"), Some(v("r1")));
    assert_eq!(at("/d:sys/name"), Some(v("r1")));
    assert_eq!(at("/d:ports/port[name=p1]/id"), Some(v("1")));
    assert_eq!(at("/d:ports/port[name=p1]"), Some(v("{id: 1, name: p1}")));
    assert_eq!(at("/d:sys/tag[.=b]"), Some(v("b")));
    assert_eq!(at("/"), Some(all.untagged()));
    // a node that the content does not have
    assert_eq!(at("/d:sys/mtu"), None);
    assert_eq!(at("/d:ports/port[name=p2]"), None);
    assert_eq!(at("/d:sys/tag[.=c]"), None);
    assert_eq!(at("/d:sys/name/deeper"), None);
}

#[test]
fn the_value_at_a_path_keeps_its_tag() {
    let schema = schema();
    let all = content(&schema, &[merge("/sys", "{name: r1, log: {level: 3}}")]);
    let at = Path::parse("/sys/log").unwrap();
    let log = value_at(&all, &at).unwrap();
    assert!(
        matches!(log, Value::Tagged(tag, _) if tag == "!ydb!presence"),
        "{log:?}"
    );
    // so a container with presence that goes is one entry
    let found = deltas(&at, Some(log), None);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].op, DeltaOp::Deleted);
}

#[test]
fn an_entry_of_a_list_that_is_the_whole_content_is_one_entry() {
    let at = Path::parse("/d:ports/port[name=p1]").unwrap();
    let entry = v("{id: 1, name: p1}");
    let found: Vec<Row> = deltas(&at, Some(&entry), None)
        .into_iter()
        .map(row)
        .collect();
    let path = "/d:ports/port[name=p1]".to_owned();
    assert_eq!(
        found,
        vec![(DeltaOp::Deleted, path.clone(), Some(entry.clone()), None)]
    );
    let found: Vec<Row> = deltas(&at, None, Some(&entry))
        .into_iter()
        .map(row)
        .collect();
    assert_eq!(found, vec![(DeltaOp::Created, path, None, Some(entry))]);
}

#[test]
fn without_a_schema_a_mapping_that_comes_or_goes_is_one_entry() {
    let at = Path::parse("/a").unwrap();
    let list = |old: &str, new: &str| {
        let all = plain_deltas(&at, Some(&v(old)), Some(&v(new)));
        let entry = |d: &Delta| (d.op, to_string(&d.path), d.old.clone(), d.new.clone());
        all.iter().map(entry).collect::<Vec<_>>()
    };
    let (deleted, created) = (DeltaOp::Deleted, DeltaOp::Created);
    // the mapping goes: one entry at the mapping, with its value
    let gone = list("{b: {c: 1, d: {e: 2}}, x: 1}", "{x: 1}");
    let b = v("{c: 1, d: {e: 2}}");
    assert_eq!(gone, [(deleted, "/a/b".into(), Some(b.clone()), None)]);
    // the mapping comes
    let made = list("{x: 1}", "{b: {c: 1, d: {e: 2}}, x: 1}");
    assert_eq!(made, [(created, "/a/b".into(), None, Some(b))]);
    // a mapping without members comes and goes in the same way
    let empty = list("{b: {}, x: 1}", "{x: 1}");
    assert_eq!(empty, [(deleted, "/a/b".into(), Some(v("{}")), None)]);
    // the node of the path itself
    let at_b = Path::parse("/a/b").unwrap();
    let whole = plain_deltas(&at_b, Some(&v("{x: 1}")), None);
    assert_eq!(whole.len(), 1);
    assert_eq!(to_string(&whole[0].path), "/a/b");
}

#[test]
fn without_a_schema_a_mapping_that_stays_gives_the_entries_of_its_members() {
    let at = Path::parse("/a").unwrap();
    let list = |old: &str, new: &str| {
        let all = plain_deltas(&at, Some(&v(old)), Some(&v(new)));
        let entry = |d: &Delta| (d.op, to_string(&d.path));
        all.iter().map(entry).collect::<Vec<_>>()
    };
    let (deleted, created) = (DeltaOp::Deleted, DeltaOp::Created);
    // the last member goes and the mapping stays: this is not the list of a mapping that goes
    assert_eq!(list("{b: {c: 1}}", "{b: {}}"), [(deleted, "/a/b/c".into())]);
    assert_eq!(list("{b: {}}", "{b: {c: 1}}"), [(created, "/a/b/c".into())]);
    let changed = list("{b: {c: 1}}", "{b: {c: 2}}");
    assert_eq!(changed, [(DeltaOp::Modified, "/a/b/c".into())]);
    // with a schema, a container without presence that goes gives the entries of its leaves
    let leaves = deltas(&at, Some(&v("{b: {c: 1}, x: 1}")), Some(&v("{x: 1}")));
    assert_eq!(to_string(&leaves[0].path), "/a/b/c");
}

#[test]
fn a_member_with_the_name_of_a_pattern_has_its_own_path() {
    let at = Path::parse("/acl").unwrap();
    let (old, new) = (v("{'*': deny, bob: a}"), v("{'*': allow, '**': 1, bob: a}"));
    let all = plain_deltas(&at, Some(&old), Some(&new));
    let rows: Vec<Row> = all.into_iter().map(row).collect();
    let want = [
        (
            DeltaOp::Modified,
            "/acl/\\*".into(),
            Some(v("deny")),
            Some(v("allow")),
        ),
        (DeltaOp::Created, "/acl/\\**".into(), None, Some(v("1"))),
    ];
    assert_eq!(rows, want);
}

#[test]
fn a_change_of_a_node_that_no_path_can_name_is_a_change_of_the_node_above() {
    let at = Path::parse("/acl").unwrap();
    let list = |old: &str, new: &str| -> Vec<Row> {
        let all = plain_deltas(&at, Some(&v(old)), Some(&v(new)));
        all.into_iter().map(row).collect()
    };
    let one = |path: &str, old: &str, new: &str| {
        [(
            DeltaOp::Modified,
            path.to_owned(),
            Some(v(old)),
            Some(v(new)),
        )]
    };
    for (old, new) in [
        ("{'': 1, x: 1}", "{'': 2, x: 1}"),
        ("{'': 1, x: 1}", "{x: 1}"),
        ("{x: 1}", "{'': {y: 1}, x: 1}"),
        ("{'': {y: 1}, x: 1}", "{'': {y: 2}, x: 2}"),
        ("{\"a\\tb\": 1, x: 1}", "{x: 1}"),
    ] {
        assert_eq!(list(old, new), one("/acl", old, new));
        let (inner_old, inner_new) = (format!("{{in: {old}}}"), format!("{{in: {new}}}"));
        assert_eq!(list(&inner_old, &inner_new), one("/acl/in", old, new));
    }
    // such a node that stays does not make the list longer
    let got = list("{'': 1, x: 1}", "{'': 1, x: 2}");
    assert_eq!(got, one("/acl/x", "1", "2"));
}

#[test]
fn an_entry_whose_key_no_path_can_have_is_a_change_of_its_list() {
    let (e0, odd) = ("{name: e0, id: 1}", "{name: \"a\\x7Fb\", id: 2}");
    let list = |all: &str| merge("/ports/port", &format!("[{all}]"));
    let got = changes(&[list(e0)], &[list(odd)]);
    assert_eq!(got.len(), 1, "{got:?}");
    let at = (got[0].0, got[0].1.as_str());
    assert_eq!(at, (DeltaOp::Modified, "/d:ports/port"));
    // the first entry of a list
    let got = changes(&[], &[list(odd)]);
    assert_eq!(got.len(), 1, "{got:?}");
    let at = (got[0].0, got[0].1.as_str());
    assert_eq!(at, (DeltaOp::Created, "/d:ports/port"));
}
