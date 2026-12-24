//! An owner gives its data when it registers (docs/owner-load-design.md).

use super::txn::{base, owner, sim};
use super::*;

const LOAD: &[Handle] = &[Handle::Apply, Handle::Load];

/// A `load` that the hub sent: (from, id, reg, paths).
type Asked = (String, u64, u64, Vec<String>);

impl Sim {
    /// A peer `name` that registers `path` in `datastore` as an owner with `load`. The
    /// request of the hub comes back.
    fn loader(&mut self, name: &str, datastore: &str, path: &str) -> (u64, Asked) {
        let (c, _) = self.join(name);
        self.ask(c, Some(1), owner(7, datastore, path, LOAD));
        self.ack_ok(c, 1);
        let asked = self.load(c);
        (c, asked)
    }

    /// The next message, which must be a `load`.
    #[track_caller]
    fn load(&mut self, c: u64) -> Asked {
        match self.take(c) {
            Message::Request {
                id: Some(id),
                from: Some(from),
                op:
                    Operation::Load {
                        reg: Some(reg),
                        paths,
                        timeout_ms,
                        ..
                    },
            } => {
                assert!(timeout_ms > 0);
                (from, id, reg, paths)
            }
            other => panic!("expected a load, got {other:?}"),
        }
    }

    /// The next message, which must be the result of a `load`: (error, warnings).
    #[track_caller]
    fn loaded(&mut self, c: u64) -> (Option<Code>, Vec<String>) {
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
fn an_owner_without_load_gets_no_request() {
    let (mut s, _) = base();
    let (ifd, _) = s.join("ifd");
    s.ask(
        ifd,
        Some(1),
        owner(7, "running", "/ports", &[Handle::Apply]),
    );
    s.ack_ok(ifd, 1);
    s.none(ifd);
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
    let (_, path, _, _) = s.change(ui);
    assert_eq!(path, "/d:sys");
    assert_eq!(s.loaded(sysd), (None, vec![]));
}

#[test]
fn another_owner_of_a_node_gets_apply_for_the_change_of_a_load() {
    use crate::ipc::op::DifferenceOp as Op;
    let (mut s, ui) = base();
    // an owner of the same node, an owner of another path, and an owner that only examines
    let ospfd = s.taker("ospfd", "/sys", super::txn::APPLY, 0);
    let other = s.taker("other", "/ports", super::txn::APPLY, 0);
    let looks = s.taker("looks", "/sys/name", &[Handle::Check], 0);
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
    s.none(looks);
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
