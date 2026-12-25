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

/// The paths of what an edit changed, with `-` for a removal.
fn paths(done: &[super::store::Done]) -> Vec<String> {
    let text = |d: &super::store::Done| {
        let mark = if d.delete { "-" } else { "" };
        format!("{mark}{}", super::path::to_string(&d.path))
    };
    done.iter().map(text).collect()
}

const MIXED: &str = "module q { namespace urn:q; prefix q;
  container c {
    leaf uptime { config false; type uint32; }
    leaf uplink { type string; }
    list port { key name; leaf name { type string; } leaf mtu { type uint32; }
      leaf rx { config false; type uint32; } }
    list rule { key id; ordered-by user; leaf id { type string; } leaf act { type string; }
      leaf hits { config false; type uint32; } } } }";

#[test]
fn the_version_counts_the_changes_of_the_configuration_only() {
    let of = |kind, path: &str| (kind, p(path), None);
    let configuration = [
        // state can create a list entry, which is configuration
        merge("/c/port[name=eth0]/rx", "7"),
        merge("/c/port", "[{name: eth1, rx: 1}]"),
        merge("/c", "{uptime: 3, port: [{name: eth2, mtu: 9, rx: 2}]}"),
        merge("/c/rule[id=a]/hits", "1"),
        merge("/c/rule", "[{id: a, act: x, hits: 2}]"),
        merge("/", "{c: {uptime: 1, port: [{name: eth4, rx: 1}]}}"),
        of(EditKind::Delete, "/c/port[name=eth1]"),
    ];
    let state = [
        merge("/c/port", "[{name: eth0, rx: 2}]"),
        merge("/c/port[name=eth0]/rx", "3"),
        merge("/c", "{uptime: 5}"),
        merge("/c/uptime", "6"),
        merge("/c/rule[id=a]/hits", "9"),
        of(EditKind::Delete, "/c/port[name=eth0]/rx"),
    ];
    let mut s = TreeStore::checked("s", load(MIXED), true);
    let all = configuration.iter().map(|e| (e, 1));
    for (entry, more) in all.chain(state.iter().map(|e| (e, 0))) {
        let version = s.version();
        s.edit(std::slice::from_ref(entry)).unwrap();
        assert_eq!(s.version(), version + more, "{entry:?}");
    }
    // one edit with state at one place, and a delete of configuration at another place
    let version = s.version();
    s.edit(&[
        merge("/c/uptime", "7"),
        of(EditKind::Delete, "/c/port[name=eth2]"),
    ])
    .unwrap();
    assert_eq!(s.version(), version + 1);
    // an edit that fails counts nothing
    s.edit(&[
        merge("/c/uplink", "eth0"),
        of(EditKind::Delete, "/c/port[name=no]"),
    ])
    .unwrap_err();
    assert_eq!(s.version(), version + 1);
}

#[test]
fn the_version_counts_a_delete_that_a_write_of_state_makes() {
    let of_choice = "module r { namespace urn:r; prefix r;
  choice way { leaf wire { type string; } leaf radio { config false; type string; } }
  leaf up { config false; type string; } }";
    let mut s = TreeStore::checked("s", load(of_choice), true);
    s.edit(&[merge("/wire", "w0")]).unwrap();
    let version = s.version();
    s.edit(&[merge("/up", "yes")]).unwrap();
    assert_eq!(s.version(), version);
    // the write of one case deletes the other one (RFC 7950 §7.9)
    s.edit(&[merge("/radio", "r0")]).unwrap();
    assert_eq!(s.get(&p("/wire")), None);
    assert_eq!(s.version(), version + 1);
}

#[test]
fn a_write_takes_its_part_out_of_a_stale_mark_of_all_the_data() {
    for with_schema in [false, true] {
        let mut s = match with_schema {
            true => TreeStore::checked("s", load(MIXED), false),
            false => TreeStore::new("s"),
        };
        let marks = |s: &TreeStore| -> Vec<String> {
            let all = s.stale_marks(&[]);
            all.iter().map(|m| super::path::to_string(m)).collect()
        };
        s.edit(&[
            merge("/c/uplink", "a"),
            merge("/c/port[name=a]/mtu", "1"),
            merge("/c/port[name=b]/mtu", "2"),
        ])
        .unwrap();
        s.mark_stale(&[]);
        assert_eq!(marks(&s), ["/"]);
        s.edit(&[merge("/c/port[name=a]/mtu", "9")]).unwrap();
        let left = marks(&s);
        assert!(left.contains(&"/c/uplink".to_owned()), "{left:?}");
        assert!(!left.contains(&"/".to_owned()), "{left:?}");
        assert!(!s.is_stale(&p("/c/port[name=a]/mtu")));
        s.edit(&[merge("/", "{c: {uplink: b}}")]).unwrap();
        assert_eq!(marks(&s), [""; 0]);
    }
}

#[test]
fn the_store_takes_the_tree_of_a_trial_and_gives_what_an_edit_gives() {
    let first = vec![merge("/sys", "{mode: fixed, speed: 9, copper: c0}")];
    // the change removes `speed` (a `when` that is false) and `copper` (another case)
    let change = vec![merge("/sys/mode", "auto"), merge("/sys/fiber", "f0")];
    let mut edited = store(true);
    edited.edit(&first).unwrap();
    let want = edited.edit(&change).unwrap();

    let mut s = store(true);
    s.edit(&first).unwrap();
    let before = all(&mut s);
    let version = s.version();
    let trial = s.trial(&change, false).unwrap();
    // the trial does not change the datastore
    assert_eq!(all(&mut s), before);
    let done = s
        .adopt(trial, &change)
        .expect("the tree of the trial")
        .unwrap();
    assert_eq!(paths(&done), paths(&want));
    assert_eq!(all(&mut s), all(&mut edited));
    assert_eq!(s.version(), version + 1);
    assert_eq!(s.version(), edited.version());
    // the next edit starts from the tree that the store took
    s.edit(&[merge("/sys/name", "r1")]).unwrap();
    assert!(all(&mut s).contains("fiber: f0") && all(&mut s).contains("name: r1"));
}

#[test]
fn the_store_does_not_take_the_tree_of_a_trial_after_another_write() {
    let change = vec![merge("/sys/name", "r2")];
    // an edit between the trial and the write
    let mut s = store(true);
    s.edit(&[merge("/sys", "{name: r1}")]).unwrap();
    let trial = s.trial(&change, false).unwrap();
    s.edit(&[merge("/sys/level", "3")]).unwrap();
    assert!(s.adopt(trial, &change).is_none());
    assert!(all(&mut s).contains("level: 3") && all(&mut s).contains("name: r1"));
    // a removal between them
    let trial = s.trial(&change, false).unwrap();
    s.delete(&p("/sys/level")).unwrap();
    assert!(s.adopt(trial, &change).is_none());
    // a second trial between them changes nothing, so the first tree is good
    let trial = s.trial(&change, false).unwrap();
    s.trial(&[merge("/sys/level", "4")], false).unwrap();
    let taken = s.adopt(trial, &change);
    assert!(taken.is_some_and(|r| r.is_ok()));
    assert!(all(&mut s).contains("name: r2") && !all(&mut s).contains("level"));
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
