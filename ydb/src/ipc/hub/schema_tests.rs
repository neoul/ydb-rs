//! Hub datastores with a schema (docs/schema-datastore-design.md).

use std::sync::Arc;

use super::path::parse_path;
use super::store::{Backend, EditError, Entry, TreeStore};
use crate::ipc::op::EditKind;
use crate::ipc::wire::{parse, Value};
use crate::schema::SchemaSet;

const MODULE: &str = "module t { yang-version 1.1; namespace urn:t; prefix t;
  container sys {
    leaf name { type string { length 1..8; } }
    leaf level { type uint8 { range 0..10; } }
    leaf mode { type enumeration { enum auto; enum fixed; } }
    leaf speed { when \"../mode = 'fixed'\"; type uint32; }
    choice link { leaf copper { type string; } leaf fiber { type string; } }
    leaf low { type uint8; } leaf high { type uint8; must \". >= ../low\"; }
  }
  container ports {
    list port {
      key name;
      leaf name { type string; }
      leaf id { type uint32; mandatory true; }
      leaf peer { type leafref { path '/ports/port/name'; } }
    }
  }
}";

fn schema() -> Arc<SchemaSet> {
    load(MODULE)
}

fn load(module: &str) -> Arc<SchemaSet> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-hub-schema-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!(
        "{}.yang",
        module.split_whitespace().nth(1).expect("a module name")
    ));
    std::fs::write(&file, module).unwrap();
    let mut s = SchemaSet::new();
    s.load_file(&file).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    Arc::new(s)
}

fn store(full: bool) -> TreeStore {
    TreeStore::checked("s", schema(), full)
}

fn p(s: &str) -> Vec<String> {
    parse_path(s).unwrap()
}

fn v(s: &str) -> Value {
    parse(s, &Default::default()).unwrap()
}

fn merge(path: &str, yaml: &str) -> Entry {
    (EditKind::Merge, p(path), Some(v(yaml)))
}

fn delete(path: &str) -> Entry {
    (EditKind::Delete, p(path), None)
}

fn all(s: &mut TreeStore) -> String {
    s.tree().to_yaml()
}

fn refused(s: &mut TreeStore, entries: Vec<Entry>) {
    let before = all(s);
    match s.edit(&entries) {
        Err(EditError::Invalid(..)) => {}
        other => panic!("{entries:?}: {other:?}"),
    }
    assert_eq!(all(s), before, "{entries:?}");
}

#[test]
fn syntax_errors_are_refused_at_both_levels() {
    for full in [false, true] {
        let mut s = store(full);
        s.edit(&[merge("/sys", "{name: r1, level: 3}")]).unwrap();
        for bad in [
            merge("/sys/nothing", "1"),
            merge("/sys/level", "x"),
            merge("/sys/level", "11"),
            merge("/sys/name", "much-too-long"),
            merge("/sys/mode", "other"),
            merge("/ports/port", "[{id: 1}]"),
        ] {
            refused(&mut s, vec![bad.clone()]);
            // and after a good entry, which is taken back
            refused(&mut s, vec![merge("/sys/level", "4"), bad]);
        }
    }
}

#[test]
fn a_key_leaf_cannot_be_deleted_from_its_entry() {
    for full in [false, true] {
        let mut s = store(full);
        s.edit(&[merge("/ports/port[name=a]/id", "1")]).unwrap();
        refused(&mut s, vec![delete("/ports/port[name=a]/name")]);
        s.edit(&[delete("/ports/port[name=a]")]).unwrap();
    }
}

#[test]
fn constraints_are_checked_only_at_full() {
    let bad: [Entry; 3] = [
        merge("/ports/port[name=b]/peer", "a"),    // `id` is mandatory
        merge("/ports/port[name=a]/peer", "none"), // leafref
        merge("/sys", "{low: 5, high: 1}"),        // must
    ];
    for entry in bad {
        let mut syntax = store(false);
        let mut full = store(true);
        for s in [&mut syntax, &mut full] {
            s.edit(&[merge("/ports/port[name=a]/id", "1")]).unwrap();
        }
        syntax.edit(std::slice::from_ref(&entry)).unwrap();
        refused(&mut full, vec![entry]);
    }
    // the check is after all the entries
    let mut s = store(true);
    s.edit(&[
        merge("/ports/port[name=b]/peer", "a"),
        merge("/ports/port[name=b]/id", "2"),
        merge("/ports/port[name=a]/id", "1"),
    ])
    .unwrap();
    refused(&mut s, vec![delete("/ports/port[name=a]")]);
}

#[test]
fn full_deletes_what_a_change_makes_void() {
    let mut syntax = store(false);
    let mut full = store(true);
    for s in [&mut syntax, &mut full] {
        s.edit(&[merge("/sys", "{mode: fixed, speed: 9, copper: c}")])
            .unwrap();
    }
    let change = [merge("/sys/mode", "auto"), merge("/sys/fiber", "f")];
    let kept = syntax.edit(&change).unwrap();
    assert!(all(&mut syntax).contains("speed") && all(&mut syntax).contains("copper"));
    assert!(!kept.iter().any(|d| d.delete));
    let done = full.edit(&change).unwrap();
    let now = all(&mut full);
    assert!(!now.contains("speed") && !now.contains("copper"), "{now}");
    let mut gone: Vec<_> = done.iter().filter(|d| d.delete).map(|d| &d.path).collect();
    gone.sort();
    assert_eq!(gone, [&p("/sys/copper"), &p("/sys/speed")]);
    // data written under a false `when` is refused
    refused(&mut full, vec![merge("/sys/speed", "1")]);
}

#[test]
fn a_failed_edit_keeps_the_order_of_a_list() {
    for full in [false, true] {
        let mut s = store(full);
        s.edit(&[merge(
            "/ports/port",
            "[{name: a, id: 1}, {name: c, id: 3}, {name: e, id: 5}]",
        )])
        .unwrap();
        for first in [
            delete("/ports/port[name=c]"),
            merge("/ports/port[name=b]/id", "2"),
            merge("/ports/port[name=c]/id", "9"),
            delete("/ports/port[name=a]"),
        ] {
            refused(&mut s, vec![first, merge("/sys/level", "x")]);
        }
    }
}

/// Without `choice` and `when` there is no copy of the tree: the undo log takes a
/// refused `full` edit back.
#[test]
fn a_schema_without_choice_and_when_is_taken_back_by_the_undo_log() {
    let module = "module u { namespace urn:u; prefix u;
      container c { list l { key k; leaf k { type string; }
        leaf n { type uint8; } leaf ref { type leafref { path '/c/l/k'; } } } } }";
    let mut s = TreeStore::checked("s", load(module), true);
    s.edit(&[merge("/c/l", "[{k: a, n: 1}, {k: c, n: 3}]")])
        .unwrap();
    refused(&mut s, vec![merge("/c/l[k=b]/ref", "none")]);
    refused(&mut s, vec![merge("/c/l[k=c]/ref", "none")]);
    refused(
        &mut s,
        vec![delete("/c/l[k=a]"), merge("/c/l[k=c]/ref", "a")],
    );
    s.edit(&[merge("/c/l[k=b]/ref", "a")]).unwrap();
}

/// The time of one change of a leaf in a list of N entries, with a schema. Run with
/// `cargo test --release -p ydb --lib measure_schema_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn measure_schema_cost() {
    let plain = "module u { namespace urn:u; prefix u; container c { list l { key k;
        leaf k { type string; } leaf n { type uint32; } } } }";
    let with_when = "module w { namespace urn:w; prefix w; container c { list l { key k;
        leaf k { type string; } leaf n { type uint32; }
        leaf m { when \"../n = 0\"; type uint32; } } } }";
    for n in [100usize, 1_000, 10_000] {
        for (name, module, full) in [
            ("syntax", plain, false),
            ("full", plain, true),
            ("full, with when", with_when, true),
        ] {
            let mut s = TreeStore::checked("s", load(module), full);
            let items: Vec<String> = (0..n).map(|i| format!("{{k: k{i}, n: 1}}")).collect();
            s.edit(&[merge("/c/l", &format!("[{}]", items.join(", ")))])
                .unwrap();
            let entry = merge("/c/l[k=k1]/n", "2");
            let t = std::time::Instant::now();
            for _ in 0..10 {
                s.edit(std::slice::from_ref(&entry)).unwrap();
            }
            println!("{n:>6} entries, {name:<16}: {:?}", t.elapsed() / 10);
        }
    }
}
