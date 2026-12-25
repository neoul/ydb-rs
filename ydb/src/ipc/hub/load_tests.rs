//! An owner gives its data when it registers (docs/owner-load-design.md).

use super::txn::{base, owner, sim};
use super::*;

pub(super) const LOAD: &[Handle] = &[];

/// A load that the hub sent: (from, id, reg, paths).
type Asked = (String, u64, u64, Vec<String>);

impl Sim {
    /// A peer `name` that registers `path` in `datastore` as an owner. The
    /// request of the hub comes back.
    pub(super) fn loader(&mut self, name: &str, datastore: &str, path: &str) -> (u64, Asked) {
        let (c, _) = self.join(name);
        self.manual_load = true;
        self.ask(c, Some(1), owner(7, datastore, path, LOAD));
        self.manual_load = false;
        self.ack_ok(c, 1);
        let asked = self.load(c);
        (c, asked)
    }

    /// The next message, which must be a load.
    #[track_caller]
    pub(super) fn load(&mut self, c: u64) -> Asked {
        match self.take(c) {
            Message::Request {
                id: Some(id),
                from: Some(from),
                op:
                    Operation::OwnerGet {
                        reg,
                        paths,
                        timeout_ms,
                        initial: true,
                        ..
                    },
            } => {
                assert!(timeout_ms > 0);
                (from, id, reg, paths)
            }
            other => panic!("expected a load, got {other:?}"),
        }
    }

    /// The next message, which must be the result of a load: (error, warnings).
    #[track_caller]
    pub(super) fn loaded(&mut self, c: u64) -> (Option<Code>, Vec<String>) {
        match self.take(c) {
            Message::Notify {
                reg: 7,
                notice: Notice::Loaded {
                    error, warnings, ..
                },
            } => (error.map(|e| e.0), warnings),
            other => panic!("expected the result of a load, got {other:?}"),
        }
    }
}

#[test]
fn an_owner_with_load_gets_the_request_and_the_datastore_gets_its_data() {
    let (mut s, ui) = base();
    let (ifd, asked) = s.loader("ifd", "running", "/ports");
    assert_eq!(
        (asked.2, asked.3.as_slice()),
        (7, &["/ports".to_owned()][..])
    );
    s.answer_with(ifd, &asked.0, asked.1, "ports: {port: [{name: e0, id: 1}]}");
    assert_eq!(s.loaded(ifd), (None, vec![]));
    let now = s.now_at(ui, "running", "/ports/port[name=e0]/id");
    assert_eq!(now, Some(v("1")));
    // the data of another path stays
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
}

#[test]
fn only_call_and_check_are_entries_of_handles() {
    let (mut s, _) = base();
    let (ifd, _) = s.join("ifd");
    for handle in ["apply", "get", "load", "refresh"] {
        let text = format!(
            "{{type: request, id: 1, op: register, reg: 7, datastore: running, path: /ports, \
             roles: [owner], handles: [{handle}]}}"
        );
        s.say(ifd, &text);
        let refused = matches!(s.take(ifd), Message::Session(Session::Error(e)) if e.code == ErrorCode::BadRequest);
        assert!(refused, "{handle}");
    }
}

#[test]
fn an_owner_without_handles_gets_load_and_the_changes_of_the_other_peers() {
    let (mut s, ui) = base();
    s.manual_load = true;
    let (sysd, _) = s.join("sysd");
    s.ask(sysd, Some(1), owner(7, "running", "/sys", &[]));
    s.ack_ok(sysd, 1);
    let asked = s.load(sysd);
    s.answer_with(sysd, &asked.0, asked.1, "sys: {name: r1, mtu: 1500}");
    assert_eq!(s.loaded(sysd), (None, vec![]));
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let apply = s.asked_to(sysd, "apply");
    s.says(sysd, &apply, Ok(()));
    s.ack_ok(ui, 2);
}

#[test]
fn the_data_of_a_load_replaces_the_data_of_the_hub_at_the_paths() {
    let (mut s, ui) = base();
    s.put(ui, 2, "running", "/ports", "{port: [{name: old, id: 9}]}");
    s.ack_ok(ui, 2);
    // the path of the owner has `/sys`, and the load has no `mtu`
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    s.answer_with(sysd, &asked.0, asked.1, "sys: {name: r2}");
    assert_eq!(s.loaded(sysd), (None, vec![]));
    assert_eq!(s.now_at(ui, "running", "/sys"), Some(v("{name: r2}")));
    // the data outside the paths of the registration stays, also if the load has it
    let (ifd, asked) = s.loader("ifd", "running", "/ports/port[name=*]");
    let data = "{sys: {name: no}, ports: {port: [{name: e0, id: 1}]}}";
    s.answer_with(ifd, &asked.0, asked.1, data);
    assert_eq!(s.loaded(ifd), (None, vec![]));
    assert_eq!(s.now_at(ui, "running", "/sys/name"), Some(v("r2")));
    assert_eq!(s.now_at(ui, "running", "/ports/port[name=old]"), None);
    assert_eq!(
        s.now_at(ui, "running", "/ports/port[name=e0]/id"),
        Some(v("1"))
    );
}

#[test]
fn a_load_without_data_removes_the_data_of_the_hub_at_the_paths() {
    let (mut s, ui) = base();
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    s.answer_with(sysd, &asked.0, asked.1, "");
    assert_eq!(s.loaded(sysd), (None, vec![]));
    assert_eq!(s.now_at(ui, "running", "/sys"), None);
}

#[test]
fn a_load_with_a_wrong_type_is_an_error_and_changes_nothing() {
    let (mut s, ui) = base();
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    s.answer_with(sysd, &asked.0, asked.1, "sys: {mtu: many}");
    let (error, warnings) = s.loaded(sysd);
    assert_eq!((error, warnings), (Some(Code::Invalid), vec![]));
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
}

#[test]
fn a_load_that_breaks_a_rule_of_the_whole_tree_gives_a_warning_and_stays() {
    let (mut s, ui) = base();
    // `speed` has a `when` that is false without `mode`
    let (condd, asked) = s.loader("condd", "running", "/cond");
    s.answer_with(condd, &asked.0, asked.1, "cond: {speed: 10}");
    let (error, warnings) = s.loaded(condd);
    assert_eq!(error, None);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(s.now_at(ui, "running", "/cond/speed"), Some(v("10")));
}

#[test]
fn a_load_in_a_datastore_without_a_schema_replaces_the_data() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    s.put(ui, 1, "plain", "/a", "{x: 1, y: 2}");
    s.ack_ok(ui, 1);
    let (p, asked) = s.loader("p", "plain", "/a");
    s.answer_with(p, &asked.0, asked.1, "a: {x: 5}");
    assert_eq!(s.loaded(p), (None, vec![]));
    assert_eq!(s.now_at(ui, "plain", "/a"), Some(v("{x: 5}")));
}

#[test]
fn an_error_or_no_answer_to_a_load_changes_nothing_and_is_told() {
    let (mut s, ui) = base();
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    let refusal = Message::Reply {
        to: Some(asked.0.clone()),
        reply: Reply {
            version: None,
            detail: None,
            id: asked.1,
            result: Err((Code::Invalid, "no data".into())),
            stale: Vec::new(),
            unrefreshed: Vec::new(),
            metadata: None,
        },
    };
    s.send(sysd, &refusal);
    assert_eq!(s.loaded(sysd).0, Some(Code::Invalid));
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
    // no answer in the time of the hub
    let (mut s, ui) = super::txn::base_with(500);
    let (sysd, _) = s.loader("sysd", "running", "/sys");
    s.advance(600);
    assert!(matches!(
        s.take(sysd),
        Message::Request {
            op: Operation::Cancel { .. },
            ..
        }
    ));
    assert_eq!(s.loaded(sysd).0, Some(Code::Timeout));
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
}

#[test]
fn a_subscriber_gets_the_changes_of_a_load() {
    let (mut s, ui) = base();
    s.ask(ui, Some(3), subscribe("running", "/sys/**", false));
    s.ack_ok(ui, 3);
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    s.answer_with(sysd, &asked.0, asked.1, "sys: {name: r2}");
    let (_, path, delete, _) = s.change(ui);
    assert_eq!((path.as_str(), delete), ("/d:sys/mtu", true));
    let (_, path, delete, _) = s.change(ui);
    assert_eq!((path.as_str(), delete), ("/d:sys/name", false));
    assert_eq!(s.loaded(sysd), (None, vec![]));
}

#[test]
fn another_owner_of_a_node_gets_apply_for_the_change_of_a_load() {
    use crate::ipc::op::DifferenceOp as Op;
    let (mut s, ui) = base();
    // an owner of the same node, and an owner of another path
    let ospfd = s.taker("ospfd", "/sys", super::txn::APPLY, 0);
    let other = s.taker("other", "/ports", super::txn::APPLY, 0);
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    s.answer_with(sysd, &asked.0, asked.1, "sys: {name: r2, mtu: 1500}");
    // the datastore has the data before the other owner answers: it is a fact
    assert_eq!(s.loaded(sysd), (None, vec![]));
    assert_eq!(s.now_at(ui, "running", "/sys/name"), Some(v("r2")));
    let apply = s.asked_to(ospfd, "apply");
    assert!(!apply.back);
    let changed = (
        Op::Modified,
        "/d:sys/name".to_owned(),
        Some(v("r1")),
        Some(v("r2")),
    );
    assert_eq!(apply.entries(), [changed]);
    s.none(other);
    // an error of the other owner changes nothing, and the peer of the load is not asked
    s.says(ospfd, &apply, Err((Code::Invalid, "no")));
    s.none(ospfd);
    s.none(sysd);
    assert_eq!(s.now_at(ui, "running", "/sys/name"), Some(v("r2")));
}

#[test]
fn a_load_that_changes_nothing_asks_no_other_owner() {
    let (mut s, _) = base();
    let ospfd = s.taker("ospfd", "/sys", super::txn::APPLY, 0);
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    s.answer_with(sysd, &asked.0, asked.1, "sys: {name: r1, mtu: 1500}");
    assert_eq!(s.loaded(sysd), (None, vec![]));
    s.none(ospfd);
}

#[test]
fn before_its_first_load_a_registration_closes_its_path() {
    let (mut s, ui) = base();
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    // a change at the path of the owner, and a change above it
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    assert_eq!(response_code(s.take(ui)), (2, Code::OwnerLost));
    s.put(ui, 3, "running", "/", "{sys: {mtu: 9000}}");
    assert_eq!(response_code(s.take(ui)), (3, Code::OwnerLost));
    // a change at another path works, and the owner writes its own data
    s.put(ui, 4, "running", "/ports", "{port: [{name: e0}]}");
    s.ack_ok(ui, 4);
    s.put(sysd, 5, "running", "/sys/mtu", "1400");
    s.ack_ok(sysd, 5);
    // a commit that changes the path is refused too
    s.put(ui, 6, "candidate", "/sys/mtu", "9000");
    s.ack_ok(ui, 6);
    let commit = Operation::Commit {
        datastore: "candidate".into(),
        timeout_ms: None,
    };
    s.ask(ui, Some(7), commit);
    assert_eq!(response_code(s.take(ui)), (7, Code::OwnerLost));
    // after the load, the owner takes part in a change
    s.answer_with(sysd, &asked.0, asked.1, "sys: {name: r1, mtu: 1500}");
    assert_eq!(s.loaded(sysd), (None, vec![]));
    s.put(ui, 8, "running", "/sys/mtu", "9000");
    let apply = s.asked_to(sysd, "apply");
    s.says(sysd, &apply, Ok(()));
    s.ack_ok(ui, 8);
}

#[test]
fn a_load_that_failed_keeps_the_path_closed() {
    let (mut s, ui) = base();
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    s.answer_with(sysd, &asked.0, asked.1, "sys: {mtu: many}");
    assert_eq!(s.loaded(sysd).0, Some(Code::Invalid));
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    assert_eq!(response_code(s.take(ui)), (2, Code::OwnerLost));
    // the registration ends: the path is open again
    s.ask(sysd, Some(3), Operation::Unregister { reg: 7 });
    s.ack_ok(sysd, 3);
    s.put(ui, 4, "running", "/sys/mtu", "9000");
    s.ack_ok(ui, 4);
}

#[test]
fn a_peer_of_a_group_gets_the_load_when_it_becomes_active() {
    let (mut s, _) = base();
    s.manual_load = true;
    let copy = || {
        let mut op = owner(7, "running", "/sys", LOAD);
        if let Operation::Register { group, .. } = &mut op {
            *group = Some("sys".into());
        }
        op
    };
    let (first, _) = s.join("first");
    s.ask(first, Some(1), copy());
    s.ack_ok(first, 1);
    s.load(first);
    // the second peer of the group waits: no load
    let (second, _) = s.join("second");
    s.ask(second, Some(1), copy());
    let waits = |m: Message, state: OwnerState| matches!(m, Message::Notify { notice: Notice::Owner { state: s, .. }, .. } if s == state);
    assert!(waits(s.take(second), OwnerState::Waiting));
    s.ack_ok(second, 1);
    s.none(second);
    // the first peer goes: the second one is active and gets the load
    s.closed_conn(first);
    assert!(waits(s.take(second), OwnerState::First));
    let asked = s.load(second);
    assert_eq!(asked.2, 7);
    s.none(second);
}

/// A hub with `mtu: 1500` in `running`, the client `ui`, and the owner `sysd` of `/sys`
/// that gave its data.
fn with_owner() -> (Sim, u64, u64) {
    let (mut s, ui) = base();
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    s.answer_with(sysd, &asked.0, asked.1, "sys: {name: r1, mtu: 1500}");
    assert_eq!(s.loaded(sysd), (None, vec![]));
    (s, ui, sysd)
}

#[test]
fn a_lost_owner_closes_its_path_until_a_peer_with_its_name_gives_its_data() {
    let (mut s, ui, sysd) = with_owner();
    s.closed_conn(sysd);
    // a read works, and a change at the path does not
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    assert_eq!(response_code(s.take(ui)), (2, Code::OwnerLost));
    s.put(ui, 3, "running", "/ports", "{port: [{name: e0}]}");
    s.ack_ok(ui, 3);
    // a peer with another name does not open the path
    let other = s.taker("other", "/sys/name", super::txn::APPLY, 0);
    s.put(ui, 4, "running", "/sys/mtu", "9000");
    assert_eq!(response_code(s.take(ui)), (4, Code::OwnerLost));
    s.closed_conn(other);
    // the owner is there again: the path opens with its data
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    s.put(ui, 5, "running", "/sys/mtu", "9000");
    assert_eq!(response_code(s.take(ui)), (5, Code::OwnerLost));
    s.answer_with(sysd, &asked.0, asked.1, "sys: {name: r1, mtu: 1400}");
    assert_eq!(s.loaded(sysd), (None, vec![]));
    s.put(ui, 6, "running", "/sys/mtu", "9000");
    let apply = s.asked_to(sysd, "apply");
    s.says(sysd, &apply, Ok(()));
    s.ack_ok(ui, 6);
}

#[test]
fn an_owner_that_ends_its_registration_leaves_its_path_open() {
    let (mut s, ui, sysd) = with_owner();
    s.ask(sysd, Some(3), Operation::Unregister { reg: 7 });
    s.ack_ok(sysd, 3);
    s.closed_conn(sysd);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    s.ack_ok(ui, 2);
}

#[test]
fn a_hub_that_starts_again_keeps_the_path_of_an_owner_closed() {
    let dir = std::env::temp_dir().join(format!("ydb-hub-load-save-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let start = || {
        let mut s = super::txn::sim_saved(|_| {}, Some(dir.clone()));
        let (ui, _) = s.join("ui");
        (s, ui)
    };
    let (mut s, ui) = start();
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    s.answer_with(sysd, &asked.0, asked.1, "sys: {name: r1, mtu: 1500}");
    assert_eq!(s.loaded(sysd), (None, vec![]));
    let (portd, asked) = s.loader("portd", "running", "/ports");
    s.answer_with(portd, &asked.0, asked.1, "");
    assert_eq!(s.loaded(portd), (None, vec![]));
    // this owner ends its registration: the new hub does not wait for it
    s.ask(portd, Some(3), Operation::Unregister { reg: 7 });
    s.ack_ok(portd, 3);
    drop(s);
    // the new hub has the data, and no owner
    let (mut s, ui2) = start();
    assert_eq!(ui, ui2);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    assert_eq!(response_code(s.take(ui)), (2, Code::OwnerLost));
    s.put(ui, 3, "running", "/ports", "{port: [{name: e0}]}");
    s.ack_ok(ui, 3);
    let (sysd, asked) = s.loader("sysd", "running", "/sys");
    s.answer_with(sysd, &asked.0, asked.1, "sys: {name: r1, mtu: 1500}");
    assert_eq!(s.loaded(sysd), (None, vec![]));
    s.put(ui, 4, "running", "/sys/mtu", "9000");
    let apply = s.asked_to(sysd, "apply");
    s.says(sysd, &apply, Ok(()));
    s.ack_ok(ui, 4);
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_lost_owner_of_a_group_with_another_peer_leaves_the_path_open() {
    let (mut s, ui) = base();
    s.manual_load = true;
    let copy = || {
        let mut op = owner(7, "running", "/sys", LOAD);
        if let Operation::Register { group, .. } = &mut op {
            *group = Some("sys".into());
        }
        op
    };
    let (first, _) = s.join("first");
    s.ask(first, Some(1), copy());
    s.ack_ok(first, 1);
    let asked = s.load(first);
    s.answer_with(first, &asked.0, asked.1, "sys: {name: r1, mtu: 1500}");
    assert_eq!(s.loaded(first), (None, vec![]));
    let (second, _) = s.join("second");
    s.ask(second, Some(1), copy());
    s.take(second);
    s.ack_ok(second, 1);
    // the first peer goes, and the second one gives its data: the path is open
    s.closed_conn(first);
    s.take(second);
    let asked = s.load(second);
    s.answer_with(second, &asked.0, asked.1, "sys: {name: r1, mtu: 1500}");
    assert_eq!(s.loaded(second), (None, vec![]));
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let apply = s.asked_to(second, "apply");
    s.says(second, &apply, Ok(()));
    s.ack_ok(ui, 2);
}

#[test]
fn a_load_with_the_data_of_the_hub_tells_no_subscriber() {
    for datastore in ["running", "plain"] {
        let mut s = sim();
        let (ui, _) = s.join("ui");
        s.put(ui, 1, datastore, "/sys", "{name: r1, mtu: 1500}");
        s.ack_ok(ui, 1);
        s.ask(ui, Some(2), watch(datastore, "/**", true, true, None));
        s.ack_ok(ui, 2);
        s.notices_to_synced(ui);
        let (sysd, asked) = s.loader("sysd", datastore, "/sys");
        s.answer_with(sysd, &asked.0, asked.1, "sys: {name: r1, mtu: 1500}");
        assert_eq!(s.loaded(sysd), (None, vec![]));
        s.none(ui);
    }
}

/// `ui` writes `before` at the root of `datastore` and watches all of it. The owner of
/// `path` gives `after`. The result: what `ui` hears, as (path, delete), and the content
/// of the datastore.
fn heard(datastore: &str, path: &str, before: &str, after: &str) -> (Vec<(String, bool)>, Value) {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    s.put(ui, 1, datastore, "/", before);
    s.ack_ok(ui, 1);
    s.ask(ui, Some(2), watch(datastore, "/**", false, true, None));
    s.ack_ok(ui, 2);
    let (p, asked) = s.loader("p", datastore, path);
    s.answer_with(p, &asked.0, asked.1, after);
    assert_eq!(s.loaded(p).0, None);
    let (changes, _) = drain(&mut s, ui);
    let content = s.now_at(ui, datastore, "/");
    (changes, content.unwrap_or(Value::Map(Vec::new())))
}

#[test]
fn a_load_changes_only_the_leaf_that_differs() {
    for (datastore, at) in [("running", "/d:sys/mtu"), ("plain", "/sys/mtu")] {
        let new = "sys: {name: r1, mtu: 9000}";
        let (changes, content) = heard(datastore, "/sys", "sys: {name: r1, mtu: 1500}", new);
        assert_eq!(changes, [(at.to_owned(), false)], "{datastore}");
        let mtu = content
            .get("sys")
            .or_else(|| content.get("d:sys"))
            .and_then(|v| v.get("mtu"));
        assert_eq!(mtu, Some(&v("9000")), "{datastore}");
    }
}

#[test]
fn a_load_without_a_leaf_deletes_only_that_leaf() {
    for (datastore, at) in [("running", "/d:sys/mtu"), ("plain", "/sys/mtu")] {
        let (changes, _) = heard(
            datastore,
            "/sys",
            "sys: {name: r1, mtu: 1500}",
            "sys: {name: r1}",
        );
        assert_eq!(changes, [(at.to_owned(), true)], "{datastore}");
    }
}

#[test]
fn a_load_changes_only_the_entries_of_a_list_that_differ() {
    let before = "ports: {port: [{name: e0, id: 1}, {name: e1, id: 2}, {name: e2, id: 3}]}";
    let after = "ports: {port: [{name: e0, id: 1}, {name: e2, id: 4}, {name: e3, id: 5}]}";
    let (mut changes, _) = heard("running", "/ports", before, after);
    changes.sort();
    let want = [
        ("/d:ports/port[name=e1]", true),
        ("/d:ports/port[name=e2]/id", false),
        ("/d:ports/port[name=e3]", false),
    ];
    let want: Vec<(String, bool)> = want.iter().map(|(p, d)| ((*p).to_owned(), *d)).collect();
    assert_eq!(changes, want);
}

#[test]
fn a_load_replaces_a_node_of_another_kind_and_a_leaf_list_as_a_whole() {
    // a mapping becomes a scalar
    let (changes, content) = heard("plain", "/a", "a: {b: {x: 1}, c: 2}", "a: {b: 7, c: 2}");
    assert_eq!(changes.last(), Some(&("/a/b".to_owned(), false)));
    assert!(changes.iter().all(|c| c.0 == "/a/b"), "{changes:?}");
    assert_eq!(content, v("a: {b: 7, c: 2}"));
    // a sequence without a tag, and a leaf-list
    let (_, content) = heard("plain", "/a", "a: {l: [1, 2, 3]}", "a: {l: [3, 1]}");
    assert_eq!(content, v("a: {l: [3, 1]}"));
    let (_, content) = heard(
        "running",
        "/extra",
        "extra: {dns: [a, b]}",
        "extra: {dns: [b, c]}",
    );
    let dns = content.get("d:extra").or_else(|| content.get("extra"));
    assert_eq!(dns.and_then(|e| e.get("dns")), Some(&v("[b, c]")));
}

#[test]
fn a_load_leaves_the_data_of_an_owner_below_that_differs() {
    // `/a/b` is of `q`. The answer of `p` has another value there, and then none.
    for given in ["a: {x: 2, b: {z: 5}}", "a: {x: 2}"] {
        let mut s = sim();
        let (ui, _) = s.join("ui");
        let (q, asked) = s.loader("q", "plain", "/a/b");
        s.answer_with(q, &asked.0, asked.1, "a: {b: {z: 9}}");
        assert_eq!(s.loaded(q).0, None);
        let (p, asked) = s.loader("p", "plain", "/a");
        s.answer_with(p, &asked.0, asked.1, given);
        assert_eq!(s.loaded(p).0, None);
        assert_eq!(
            s.now_at(ui, "plain", "/a"),
            Some(v("{b: {z: 9}, x: 2}")),
            "{given}"
        );
    }
}

#[test]
fn a_load_writes_a_stale_node_again_and_ends_its_mark() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let (p, asked) = s.loader("p", "plain", "/a");
    s.answer_with(p, &asked.0, asked.1, "a: {x: 1, y: 2}");
    assert_eq!(s.loaded(p).0, None);
    s.closed_conn(p);
    s.ask(ui, Some(2), watch("plain", "/a/**", false, true, None));
    s.ack_ok(ui, 2);
    let (p, asked) = s.loader("p", "plain", "/a");
    s.answer_with(p, &asked.0, asked.1, "a: {x: 1, y: 2}");
    assert_eq!(s.loaded(p).0, None);
    let (changes, _) = drain(&mut s, ui);
    assert!(changes.contains(&("/a".to_owned(), false)), "{changes:?}");
    assert!(s.hub.stores["plain"]
        .stale_marks(&["a".to_owned()])
        .is_empty());
}

#[test]
fn a_load_without_a_schema_can_have_the_names_of_patterns() {
    for (before, after) in [
        ("{o: 1, acl: {'*': deny, bob: allow}}", "acl: {bob: allow}"),
        (
            "{o: 1, acl: {'**': deny, bob: allow}}",
            "acl: {'**': {o: 9}}",
        ),
        (
            "{o: 1, acl: {bob: allow}}",
            "acl: {'*': {o: 9}, bob: allow}",
        ),
        (
            "{o: 1, acl: {in: {'*': 1}, x: 1}}",
            "acl: {in: {'*': 2}, x: 1}",
        ),
        ("{o: 1, acl: {'[a=b]': 1, x: 1}}", "acl: {x: 1}"),
    ] {
        let (_, content) = heard("plain", "/acl", before, after);
        let after = v(after);
        assert_eq!(
            content.get("acl"),
            after.get("acl"),
            "{before} -> {after:?}"
        );
        assert_eq!(content.get("o"), Some(&v("1")), "{before} -> {after:?}");
    }
}

#[test]
fn a_load_without_a_schema_can_change_the_kind_of_a_list() {
    let list = || eth(Some("!ydb!list:name"), "[{name: e0, rx: 1}]");
    for (before, after) in [
        (list(), eth(None, "{count: 2}")),
        (list(), eth(Some("!ydb!list:id"), "[{id: e0, rx: 1}]")),
        (list(), eth(None, "{}")),
        (eth(None, "{count: 2}"), list()),
        (eth(None, "{}"), eth(None, "[]")),
    ] {
        let mut s = sim();
        let (ui, _) = s.join("ui");
        for (n, data) in [("p", &before), ("q", &after)] {
            let (p, asked) = s.loader(n, "plain", "/if");
            s.send(p, &answer(Some(&asked.0), asked.1, Some(data.clone())));
            assert_eq!(s.loaded(p).0, None, "{before:?} -> {after:?}");
        }
        let want = after.get("if").cloned().map(untagged);
        let got = s.now_at(ui, "plain", "/if").map(untagged);
        assert_eq!(got, want, "{before:?} -> {after:?}");
    }
}

/// The tree with `yaml` at `/if/eth`, which has the tag `tag`.
pub(super) fn eth(tag: Option<&str>, yaml: &str) -> Value {
    let value = match tag {
        Some(tag) => Value::Tagged(tag.into(), Box::new(v(yaml))),
        None => v(yaml),
    };
    Value::Map(vec![("if".into(), Value::Map(vec![("eth".into(), value)]))])
}

/// `value` without its tags.
fn untagged(value: Value) -> Value {
    match value {
        Value::Tagged(_, inner) => untagged(*inner),
        Value::Map(m) => Value::Map(m.into_iter().map(|(k, v)| (k, untagged(v))).collect()),
        Value::List(l) => Value::List(l.into_iter().map(untagged).collect()),
        leaf => leaf,
    }
}

#[test]
fn a_load_without_tags_keeps_the_lists_of_the_datastore() {
    // `ypeer own` without a command gives the data of the hub, and a reply has no tags
    let same = "[{name: e0, rx: 1}]";
    let list = |l: &str| eth(Some("!ydb!list:name"), l);
    for (path, given, want, change) in [
        ("/if", same, list(same), None),
        ("/if/eth[name=e0]", same, list(same), None),
        (
            "/if",
            "[{name: e0, rx: 2}]",
            list("[{name: e0, rx: 2}]"),
            Some("/if/eth[name=e0]/rx"),
        ),
        // an entry without its key cannot be in the list
        ("/if", "[{rx: 2}]", eth(None, "[{rx: 2}]"), Some("/if/eth")),
    ] {
        let mut s = sim();
        let store = s.hub.stores.get_mut("plain").unwrap();
        store.put(&[], &list(same)).unwrap();
        let (ui, _) = s.join("ui");
        s.ask(ui, Some(2), watch("plain", "/**", false, true, None));
        s.ack_ok(ui, 2);
        let (q, asked) = s.loader("second", "plain", path);
        s.answer_with(q, &asked.0, asked.1, &format!("if: {{eth: {given}}}"));
        assert_eq!(s.loaded(q).0, None, "{path} {given}");
        let store = &s.hub.stores["plain"];
        assert_eq!(store.tagged(&[], &store.content()), want, "{path} {given}");
        let (changes, _) = drain(&mut s, ui);
        let paths: Vec<&str> = changes.iter().map(|c| c.0.as_str()).collect();
        assert!(paths.iter().all(|p| Some(*p) == change), "{paths:?}");
        assert_eq!(paths.is_empty(), change.is_none(), "{path} {given}");
    }
}

#[test]
fn a_program_that_comes_back_with_a_path_above_gives_the_data_of_its_old_path() {
    for (given, want, open) in [
        (
            "if: {mtu: 1, eth0: {rx: 5}}",
            "{eth0: {rx: 5}, mtu: 1}",
            true,
        ),
        // another registration of the program can still come and give the data
        ("if: {mtu: 1}", "{eth0: {rx: 1}, mtu: 1}", false),
    ] {
        let mut s = sim();
        let (ui, _) = s.join("ui");
        let (p, asked) = s.loader("ifd", "plain", "/if/eth0");
        s.answer_with(p, &asked.0, asked.1, "if: {eth0: {rx: 1}}");
        assert_eq!(s.loaded(p).0, None);
        s.closed_conn(p);
        let (p, asked) = s.loader("ifd", "plain", "/if");
        s.answer_with(p, &asked.0, asked.1, given);
        assert_eq!(s.loaded(p).0, None);
        assert_eq!(s.now_at(ui, "plain", "/if"), Some(v(want)), "{given}");
        assert_eq!(s.hub.away.is_empty(), open, "{given}");
    }
}

#[test]
fn a_load_with_a_name_that_no_path_can_have_fails() {
    for given in ["{'': 1, x: 2}", "{in: {'bob ': 1}}", "{\"a\\tb\": 1}"] {
        let mut s = sim();
        let (ui, _) = s.join("ui");
        s.put(ui, 1, "plain", "/", "{acl: {x: 1}, o: 1}");
        s.ack_ok(ui, 1);
        let (p, asked) = s.loader("p", "plain", "/acl");
        s.answer_with(p, &asked.0, asked.1, &format!("acl: {given}"));
        assert_eq!(s.loaded(p).0, Some(Code::BadValue), "{given}");
        let now = s.now_at(ui, "plain", "/");
        assert_eq!(now, Some(v("{acl: {x: 1}, o: 1}")), "{given}");
    }
}

#[test]
fn a_load_of_a_list_whose_key_has_a_dot_changes_only_what_differs() {
    let list = |inner: &str| eth(Some("!ydb!list:vlan.id"), inner);
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let mut before = change(EditKind::Merge, "/", None);
    before.payload = Some(list("[{vlan.id: 1, x: 1}, {vlan.id: 2}]"));
    s.ask(ui, Some(1), edit("plain", vec![before], false));
    s.ack_ok(ui, 1);
    s.ask(ui, Some(2), watch("plain", "/**", false, true, None));
    s.ack_ok(ui, 2);
    let (p, asked) = s.loader("p", "plain", "/if");
    let after = list("[{vlan.id: 1, x: 2}]");
    s.send(p, &answer(Some(&asked.0), asked.1, Some(after)));
    assert_eq!(s.loaded(p).0, None);
    let (changes, _) = drain(&mut s, ui);
    let gone = ("/if/eth[vlan.id=2]".to_owned(), true);
    let new = ("/if/eth[vlan.id=1]/x".to_owned(), false);
    assert_eq!(changes, [gone, new]);
}

/// The cost of the data of an owner, for docs/node-metadata-design.md:
/// `cargo test --release -p ydb --lib measure_load_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn measure_load_cost() {
    let size = std::mem::size_of::<crate::Node>();
    println!("one node: {size} bytes");
    for ports in [1_000usize, 10_000] {
        for datastore in ["plain", "running"] {
            let list = |mtu: usize| {
                let port = |i| format!("{{name: p{i}, mtu: {mtu}}}");
                let all: Vec<String> = (0..ports).map(port).collect();
                format!("if: {{port: [{}]}}", all.join(", "))
            };
            let mut s = sim();
            let (mut same, mut other) = (u128::MAX, u128::MAX);
            for round in 0..5 {
                for (mtu, best) in [(2, &mut other), (2, &mut same)] {
                    let name = format!("p{round}{mtu}{best}");
                    let (p, asked) = s.loader(&name, datastore, "/if");
                    let data = list(mtu + 2 * round);
                    let t = Instant::now();
                    s.answer_with(p, &asked.0, asked.1, &data);
                    *best = t.elapsed().as_micros().min(*best);
                    s.loaded(p);
                    s.ask(p, Some(90), Operation::Unregister { reg: 7 });
                    s.ack_ok(p, 90);
                }
            }
            println!("{ports:>6} ports, {datastore}: same {same} us, each port changed {other} us");
        }
    }
}
