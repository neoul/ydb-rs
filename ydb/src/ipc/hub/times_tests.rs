//! The time of the last change of each node (docs/node-metadata-design.md).

use super::super::store::{Backend, Entry, TreeStore};
use super::super::times::CLOCK;
use super::txn::{base, owner, sim, APPLY};
use super::*;
use crate::schema::SchemaSet;

fn at(ms: u64) {
    CLOCK.set(Some(ms));
}

fn time_in(tree: &crate::Node, path: &str) -> Option<u64> {
    let node = tree.at_path(&crate::Path::parse(path).unwrap())?;
    Some(node.modified)
}

impl Sim {
    fn time(&self, datastore: &str, path: &str) -> Option<u64> {
        time_in(self.hub.stores[datastore].tree(), path)
    }
}

fn entry(kind: EditKind, path: &str, yaml: Option<&str>) -> Entry {
    (kind, path::parse_path(path).unwrap(), yaml.map(v))
}

/// The two kinds of a datastore, each with `/ports/port` that has `e0` and `e1`, at 10.
fn stores() -> Vec<TreeStore> {
    let mut all = vec![
        TreeStore::new("plain"),
        TreeStore::checked("syntax", txn_schema(), false),
        TreeStore::checked("full", txn_schema(), true),
    ];
    for s in &mut all {
        at(10);
        let list = "!ydb!list:name";
        let entries = Box::new(v("[{name: e0, id: 1}, {name: e1, id: 2}]"));
        let list = Value::Tagged(list.into(), entries);
        let ports = Value::Map(vec![("port".into(), list)]);
        s.edit(&[(EditKind::Merge, vec!["ports".into()], Some(ports))])
            .unwrap();
        s.edit(&[entry(
            EditKind::Merge,
            "/sys",
            Some("{name: r1, mtu: 1500}"),
        )])
        .unwrap();
    }
    all
}

fn txn_schema() -> Arc<SchemaSet> {
    super::txn::sim().hub.stores["running"]
        .schema_shared()
        .unwrap()
}

#[track_caller]
fn check(s: &TreeStore, want: &[(&str, Option<u64>)]) {
    for (path, time) in want {
        assert_eq!(time_in(s.tree(), path), *time, "{path} {:?}", s.tree());
    }
}

const E0: &str = "/ports/port[name=e0]";
const E1: &str = "/ports/port[name=e1]";

#[test]
fn a_node_has_the_time_when_it_was_made_or_got_a_new_value() {
    for mut s in stores() {
        check(
            &s,
            &[("/ports", Some(10)), (E0, Some(10)), ("/sys/mtu", Some(10))],
        );
        at(20);
        s.edit(&[entry(
            EditKind::Merge,
            "/sys",
            Some("{name: r1, mtu: 9000}"),
        )])
        .unwrap();
        // the same value is no change, and a node above has its own time
        let want = [
            ("/sys/mtu", Some(20)),
            ("/sys/name", Some(10)),
            ("/sys", Some(10)),
        ];
        check(&s, &want);
        at(30);
        s.edit(&[entry(EditKind::Merge, "/ports/port[name=e2]/id", Some("3"))])
            .unwrap();
        let want = [
            ("/ports/port[name=e2]", Some(30)),
            ("/ports/port[name=e2]/name", Some(30)),
            ("/ports/port", Some(10)),
            (E0, Some(10)),
        ];
        check(&s, &want);
    }
}

#[test]
fn a_member_that_goes_away_changes_the_node_above_it() {
    for mut s in stores() {
        at(20);
        s.edit(&[entry(EditKind::Delete, "/ports/port[name=e0]/id", None)])
            .unwrap();
        check(
            &s,
            &[(E0, Some(20)), ("/ports/port", Some(10)), (E1, Some(10))],
        );
        at(30);
        s.edit(&[entry(EditKind::Remove, E0, None)]).unwrap();
        check(
            &s,
            &[(E0, None), ("/ports/port", Some(30)), ("/ports", Some(10))],
        );
        // nothing is there, so nothing changes
        at(40);
        s.edit(&[entry(EditKind::Remove, E0, None)]).unwrap();
        check(&s, &[("/ports/port", Some(30))]);
    }
}

#[test]
fn a_replace_changes_only_what_differs() {
    for mut s in stores() {
        at(20);
        let new = Some("{name: e0, id: 7}");
        s.edit(&[entry(EditKind::Replace, E0, new)]).unwrap();
        let want = [
            ("/ports/port[name=e0]/id", Some(20)),
            ("/ports/port[name=e0]/name", Some(10)),
            (E0, Some(10)),
            // the entry did not go away
            ("/ports/port", Some(10)),
        ];
        check(&s, &want);
        at(30);
        s.edit(&[entry(EditKind::Replace, E0, Some("{name: e0}"))])
            .unwrap();
        check(&s, &[(E0, Some(30)), ("/ports/port", Some(10))]);
        // the whole tree
        at(40);
        let all = s.tagged(&[], &s.content());
        s.edit(&[(EditKind::Replace, vec![], Some(all))]).unwrap();
        check(
            &s,
            &[(E0, Some(30)), (E1, Some(10)), ("/sys/mtu", Some(10))],
        );
        assert!(s.tree().modified <= 10);
        // another entry of the same edit takes a member away
        at(50);
        let two = [
            entry(EditKind::Remove, E0, None),
            entry(EditKind::Replace, E1, Some("{name: e1, id: 2}")),
        ];
        s.edit(&two).unwrap();
        check(&s, &[("/ports/port", Some(50)), (E1, Some(10))]);
    }
}

#[test]
fn a_leaf_list_is_one_node() {
    let mut s = TreeStore::new("plain");
    at(10);
    s.edit(&[entry(EditKind::Merge, "/dns", Some("[a, b]"))])
        .unwrap();
    at(20);
    s.edit(&[entry(EditKind::Replace, "/dns", Some("[a, b]"))])
        .unwrap();
    assert_eq!(s.tree().get("dns").unwrap().modified, 10);
    at(30);
    s.edit(&[entry(EditKind::Merge, "/dns", Some("[c]"))])
        .unwrap();
    assert_eq!(s.tree().get("dns").unwrap().modified, 30);
    at(40);
    s.edit(&[entry(EditKind::Replace, "/dns", Some("[a]"))])
        .unwrap();
    assert_eq!(s.tree().get("dns").unwrap().modified, 40);
}

#[test]
fn an_edit_that_fails_changes_no_time() {
    for mut s in stores() {
        let before: Vec<_> = [E0, E1, "/ports/port", "/ports", "/sys/mtu"]
            .map(|p| (p, time_in(s.tree(), p)))
            .into();
        at(20);
        let list = [
            entry(EditKind::Replace, "/sys/mtu", Some("9000")),
            entry(EditKind::Remove, E0, None),
            entry(EditKind::Replace, E1, Some("{name: e1}")),
            entry(EditKind::Delete, "/ports/port[name=e9]", None),
        ];
        assert!(s.edit(&list).is_err());
        check(&s, &before);
        // a trial is no change
        s.trial(&list[..3], false).unwrap();
        check(&s, &before);
    }
}

#[test]
fn a_change_with_an_owner_has_the_time_when_the_hub_took_it() {
    at(10);
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, 0);
    let before = s.time("running", "/sys/mtu");
    at(20);
    s.put(ui, 2, "running", "/sys", "{name: r1, mtu: 9000}");
    let asked = s.asked_to(a, "apply");
    assert_eq!(s.time("running", "/sys/mtu"), before);
    at(30);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 2);
    assert_eq!(s.time("running", "/sys/mtu"), Some(30));
    assert_eq!(s.time("running", "/sys/name"), Some(10));
    // a refused change
    at(40);
    s.put(ui, 3, "running", "/sys/mtu", "1400");
    let asked = s.asked_to(a, "apply");
    s.says(a, &asked, Err((Code::Invalid, "no")));
    s.ack_err(ui, 3);
    assert_eq!(s.time("running", "/sys/mtu"), Some(30));
}

#[test]
fn a_commit_and_a_load_change_only_the_time_of_what_differs() {
    at(10);
    let (mut s, ui) = base();
    at(20);
    s.put(ui, 2, "candidate", "/sys/mtu", "9000");
    s.ack_ok(ui, 2);
    at(30);
    let commit = Operation::Commit {
        datastore: "candidate".into(),
        timeout_ms: None,
    };
    s.ask(ui, Some(3), commit);
    s.ack_ok(ui, 3);
    assert_eq!(s.time("running", "/sys/mtu"), Some(30));
    assert_eq!(s.time("running", "/sys/name"), Some(10));
    at(40);
    let (p, asked) = s.loader("p", "running", "/sys");
    s.answer_with(p, &asked.0, asked.1, "sys: {name: r2, mtu: 9000}");
    assert_eq!(s.loaded(p).0, None);
    assert_eq!(s.time("running", "/sys/mtu"), Some(30));
    assert_eq!(s.time("running", "/sys/name"), Some(40));
}

#[test]
fn the_data_of_another_owner_keeps_its_time() {
    // `/if` of `a` has the state of `b` below it
    at(10);
    let mut s = sim();
    let (a, _) = s.join("a");
    s.ask(a, Some(1), owner(7, "plain", "/if", APPLY));
    s.ack_owner(a, 1);
    let (b, _) = s.join("b");
    s.ask(b, Some(1), owner(7, "plain", "/if/stats", APPLY));
    s.ack_owner(b, 1);
    s.put(b, 2, "plain", "/if/stats", "{rx: 1}");
    s.ack_ok(b, 2);
    s.put(a, 2, "plain", "/if/mtu", "1");
    s.ack_ok(a, 2);
    at(20);
    let new = change(EditKind::Replace, "/if", Some("{up: 1}"));
    s.ask(a, Some(3), edit("plain", vec![new], false));
    s.ack_ok(a, 3);
    assert_eq!(s.time("plain", "/if/mtu"), None);
    assert_eq!(s.time("plain", "/if/up"), Some(20));
    assert_eq!(s.time("plain", "/if/stats/rx"), Some(10));
    assert_eq!(s.time("plain", "/if"), Some(20));
}

#[test]
fn saved_data_has_no_time_until_it_changes() {
    let dir = std::env::temp_dir().join(format!("ydb-times-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let open = || {
        let mut s = TreeStore::new("s");
        std::fs::create_dir_all(&dir).unwrap();
        s.open_saved(&dir, false, false).unwrap();
        s
    };
    at(10);
    let mut s = open();
    s.edit(&[entry(EditKind::Merge, "/a", Some("{x: 1, y: 1}"))])
        .unwrap();
    drop(s);
    let mut s = open();
    check(&s, &[("/a", Some(0)), ("/a/x", Some(0))]);
    at(20);
    s.edit(&[entry(EditKind::Merge, "/a", Some("{x: 2, y: 1}"))])
        .unwrap();
    check(
        &s,
        &[("/a", Some(0)), ("/a/x", Some(20)), ("/a/y", Some(0))],
    );
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_edit_with_two_entries_at_one_place_compares_with_the_tree_before_it() {
    for mut s in stores() {
        at(20);
        let list = [
            entry(EditKind::Remove, "/sys/mtu", None),
            entry(EditKind::Replace, "/sys", Some("{name: r2, mtu: 1500}")),
        ];
        s.edit(&list).unwrap();
        let want = [
            ("/sys/mtu", Some(10)),
            ("/sys/name", Some(20)),
            ("/sys", Some(10)),
        ];
        check(&s, &want);
    }
}

#[test]
fn a_new_order_of_a_list_changes_the_list() {
    let mut s = TreeStore::checked("syntax", txn_schema(), false);
    at(10);
    let list = "/if/eth";
    s.edit(&[entry(EditKind::Merge, list, Some("[{name: a}, {name: b}]"))])
        .unwrap();
    at(20);
    let same = entry(EditKind::Replace, list, Some("[{name: a}, {name: b}]"));
    s.edit(&[same]).unwrap();
    check(&s, &[(list, Some(10))]);
    at(30);
    let other = entry(EditKind::Replace, list, Some("[{name: b}, {name: a}]"));
    s.edit(&[other]).unwrap();
    check(&s, &[(list, Some(30)), ("/if/eth[name=a]", Some(10))]);
}

#[test]
fn a_write_of_state_changes_no_time_of_configuration() {
    let mut s = TreeStore::checked("syntax", txn_schema(), false);
    at(10);
    s.edit(&[entry(
        EditKind::Merge,
        "/clock",
        Some("{zone: utc, ticks: 1}"),
    )])
    .unwrap();
    at(20);
    s.edit(&[entry(EditKind::Merge, "/clock/ticks", Some("2"))])
        .unwrap();
    let want = [
        ("/clock/ticks", Some(20)),
        ("/clock/zone", Some(10)),
        ("/clock", Some(10)),
    ];
    check(&s, &want);
}

#[test]
fn a_lost_owner_whose_data_goes_away_changes_the_node_above_it() {
    let mut s = sim();
    at(10);
    let (a, _) = s.join("a");
    let mut op = owner(7, "plain", "/if/stats", APPLY);
    if let Operation::Register { on_lost, .. } = &mut op {
        *on_lost = vec![crate::ipc::op::LostMark::Remove];
    }
    s.ask(a, Some(1), op);
    s.ack_owner(a, 1);
    let (b, _) = s.join("b");
    s.ask(b, Some(1), owner(8, "plain", "/if/stats/cpu", APPLY));
    s.ack_owner(b, 1);
    s.put(a, 2, "plain", "/if", "{mtu: 1}");
    s.ack_ok(a, 2);
    s.put(a, 3, "plain", "/if/stats", "{rx: 1}");
    s.ack_ok(a, 3);
    s.put(b, 2, "plain", "/if/stats/cpu", "{load: 1}");
    s.ack_ok(b, 2);
    at(20);
    s.closed_conn(a);
    assert_eq!(s.time("plain", "/if/stats/rx"), None);
    assert_eq!(s.time("plain", "/if/stats"), Some(20));
    // the data of `b` did not change
    assert_eq!(s.time("plain", "/if/stats/cpu/load"), Some(10));
    assert_eq!(s.time("plain", "/if/mtu"), Some(10));
    at(30);
    s.closed_conn(b);
    assert_eq!(s.time("plain", "/if"), Some(10));
}

#[test]
fn an_edit_that_the_disk_did_not_take_changes_no_time() {
    use super::super::persist::Later;
    let dir = std::env::temp_dir().join(format!("ydb-times-later-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = TreeStore::new("s");
    s.open_saved(&dir, false, false).unwrap();
    at(10);
    s.edit(&[entry(EditKind::Merge, "/a", Some("{x: 1, y: 1}"))])
        .unwrap();
    let (jobs, _kept) = std::sync::mpsc::channel();
    s.save_later(Later {
        jobs,
        tickets: Default::default(),
        name: "s".into(),
        wait: true,
    });
    at(20);
    s.edit(&[entry(EditKind::Remove, "/a/x", None)]).unwrap();
    s.edit(&[entry(EditKind::Merge, "/a/y", Some("2"))])
        .unwrap();
    check(&s, &[("/a", Some(20)), ("/a/y", Some(20))]);
    assert_eq!(s.save_failed().len(), 2);
    let want = [("/a", Some(10)), ("/a/x", Some(10)), ("/a/y", Some(10))];
    check(&s, &want);
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}
