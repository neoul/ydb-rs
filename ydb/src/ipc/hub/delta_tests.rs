//! The change set of two contents (docs/transaction-design.md).

use std::sync::Arc;

use super::delta::{deltas, value_at, Delta, DeltaOp};
use super::path::{parse_path, to_string};
use super::store::{Backend, Entry, TreeStore};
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
  }
}";

fn schema() -> Arc<SchemaSet> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-hub-delta-{}-{n}", std::process::id()));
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

/// The content after `entries`, from nothing.
fn content(schema: &Arc<SchemaSet>, entries: &[Entry]) -> Value {
    let mut s = TreeStore::checked("s", schema.clone(), false);
    if !entries.is_empty() {
        s.edit(entries).unwrap();
    }
    s.content()
}

/// The change set from the content of `before` to that content with `then`, as text:
/// the operation, the path, the old and the new value.
fn changes(
    before: &[Entry],
    then: &[Entry],
) -> Vec<(DeltaOp, String, Option<Value>, Option<Value>)> {
    let schema = schema();
    let old = content(&schema, before);
    let all: Vec<Entry> = before.iter().chain(then).cloned().collect();
    let new = content(&schema, &all);
    let found = deltas(&schema, &Path::root(), Some(&old), Some(&new));
    let text = |d: Delta| (d.op, to_string(&d.path), d.old, d.new);
    found.into_iter().map(text).collect()
}

const BASE: &str = "{name: r1, mtu: 1500}";

#[test]
fn a_changed_leaf_is_one_modified_entry_with_old_and_new() {
    let got = changes(&[merge("/sys", BASE)], &[merge("/sys/mtu", "9000")]);
    let want = (
        DeltaOp::Modified,
        "/sys/mtu".to_owned(),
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
                "/sys/mtu".to_owned(),
                Some(v("1500")),
                None
            ),
            (
                DeltaOp::Created,
                "/sys/tag[.=a]".to_owned(),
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
        (DeltaOp::Created, "/ports/port[name=p1]", &None)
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
        "/ports/port[name=p1]".to_owned(),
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
                "/sys/tag[.=a]".to_owned(),
                Some(v("a")),
                None
            ),
            (
                DeltaOp::Created,
                "/sys/tag[.=c]".to_owned(),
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
        "/sys/log".to_owned(),
        None,
        Some(v("{level: 3}")),
    );
    assert_eq!(got, vec![created]);
    let with = [merge("/sys", BASE), merge("/sys/log", "{level: 3}")];
    let got = changes(&with, &[delete("/sys/log")]);
    let deleted = (
        DeltaOp::Deleted,
        "/sys/log".to_owned(),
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
        "/ports/port[name=p1]/address[ip=10.0.0.1]/len".to_owned(),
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
                "/ports/port[name=p1]/address[ip=10.0.0.1]"
            ),
            (DeltaOp::Deleted, "/sys/mtu"),
            (DeltaOp::Created, "/ports/port[name=p2]"),
            (DeltaOp::Modified, "/sys/name"),
        ]
    );
}

#[test]
fn the_change_set_at_a_path_has_only_the_entries_at_it_and_below() {
    let schema = schema();
    let old = content(&schema, &[merge("/sys", BASE)]);
    let new = content(&schema, &[merge("/sys", "{name: r1, mtu: 9000}")]);
    let at = Path::parse("/sys/mtu").unwrap();
    let (was, now) = (v("1500"), v("9000"));
    let found = deltas(&schema, &at, Some(&was), Some(&now));
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].op, to_string(&found[0].path)),
        (DeltaOp::Modified, "/sys/mtu".into())
    );
    // a node that was not there, and a node that goes
    let found = deltas(&schema, &at, None, Some(&now));
    assert_eq!((found[0].op, &found[0].new), (DeltaOp::Created, &Some(now)));
    let found = deltas(&schema, &at, Some(&was), None);
    assert_eq!((found[0].op, &found[0].old), (DeltaOp::Deleted, &Some(was)));
    assert!(deltas(&schema, &at, None, None).is_empty());
    let _ = (old, new);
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
    let at = |path: &str| value_at(&all, &Path::parse(path).unwrap()).cloned();
    assert_eq!(at("/sys/name"), Some(v("r1")));
    assert_eq!(at("/d:sys/name"), Some(v("r1")));
    assert_eq!(at("/ports/port[name=p1]/id"), Some(v("1")));
    assert_eq!(at("/ports/port[name=p1]"), Some(v("{id: 1, name: p1}")));
    assert_eq!(at("/sys/tag[.=b]"), Some(v("b")));
    assert_eq!(at("/"), Some(all.clone()));
    // a node that the content does not have
    assert_eq!(at("/sys/mtu"), None);
    assert_eq!(at("/ports/port[name=p2]"), None);
    assert_eq!(at("/sys/tag[.=c]"), None);
    assert_eq!(at("/sys/name/deeper"), None);
}
