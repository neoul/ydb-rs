//! `register` and `unregister` (docs/register-design.md).

use super::*;
use crate::ipc::op::{Handle, LostMark, Role as RegRole};

/// A registration on `main` with the defaults of the wire.
fn reg(n: u64, path: &str, roles: &[RegRole]) -> Operation {
    Operation::Register {
        reg: n,
        datastore: "main".into(),
        path: path.into(),
        more_paths: Vec::new(),
        roles: roles.to_vec(),
        handles: vec![],
        priority: 0,
        on_lost: vec![],
        refresh_ms: None,
        group: None,
        initial: true,
        tags: true,
        schema: None,
    }
}

/// `op` with the fields that `change` sets.
fn with(mut op: Operation, change: impl FnOnce(&mut Fields)) -> Operation {
    if let Operation::Register {
        handles,
        priority,
        on_lost,
        refresh_ms,
        group,
        initial,
        datastore,
        ..
    } = &mut op
    {
        let mut f = Fields {
            handles: vec![],
            priority: 0,
            on_lost: vec![],
            refresh_ms: None,
            initial: true,
            datastore: "main".into(),
            group: None,
        };
        change(&mut f);
        (*handles, *priority, *on_lost) = (f.handles, f.priority, f.on_lost);
        *refresh_ms = f.refresh_ms;
        (*initial, *datastore, *group) = (f.initial, f.datastore, f.group);
    }
    op
}

struct Fields {
    handles: Vec<Handle>,
    priority: i64,
    on_lost: Vec<LostMark>,
    refresh_ms: Option<u64>,
    initial: bool,
    datastore: String,
    group: Option<String>,
}

const OWNER: &[RegRole] = &[RegRole::Owner];
const SUBSCRIBER: &[RegRole] = &[RegRole::Subscriber];
const BOTH: &[RegRole] = &[RegRole::Subscriber, RegRole::Owner];

impl Sim {
    /// The numbers of the notices that wait for `c`, up to `synced`.
    pub(super) fn notices_to_synced(&mut self, c: u64) -> Vec<u64> {
        let mut subs = Vec::new();
        loop {
            match self.take(c) {
                Message::Notify { reg, notice } => {
                    subs.push(reg);
                    if notice == Notice::Synced {
                        return subs;
                    }
                }
                other => panic!("{other:?}"),
            }
        }
    }
}

#[test]
fn a_subscriber_gets_the_content_and_each_change() {
    let mut s = Sim::new();
    let (p, _) = s.join("fan");
    s.ask(p, Some(1), reg(1, "/fan", OWNER));
    s.ack_ok(p, 1);
    s.write(p, Some(2), "/fan/speed", "1");
    s.ack_ok(p, 2);
    let (c, _) = s.join("ui");
    s.ask(c, Some(7), reg(5, "/fan/**", SUBSCRIBER));
    s.ack_ok(c, 7);
    // the content, then `synced`, with the number of the registration
    let subs = s.notices_to_synced(c);
    assert!(subs.len() >= 2 && subs.iter().all(|n| *n == 5), "{subs:?}");
    s.write(p, Some(3), "/fan/speed", "2");
    assert!(matches!(
        s.take(c),
        Message::Notify { reg: 5, notice: Notice::Change { path, .. } } if path == "/fan/speed"
    ));
    // a registration without `initial` gets no content
    let (d, _) = s.join("ui");
    s.ask(
        d,
        Some(1),
        with(reg(2, "/fan/**", SUBSCRIBER), |f| f.initial = false),
    );
    s.ack_ok(d, 1);
    s.none(d);
}

#[test]
fn an_owner_writes_its_path_and_gets_the_write_of_another_peer() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    s.ask(a, Some(1), reg(1, "/svc", OWNER));
    s.ack_ok(a, 1);
    assert!(s.owns(a));
    // the hub asks the owner, and the owner refuses
    s.write(b, Some(9), "/svc/x", "2");
    assert!(s.answer_changes(false));
    assert_eq!(s.ack_err(b, 9), Code::Denied);
    // the owner accepts
    s.write(b, Some(9), "/svc/x", "2");
    assert!(s.answer_changes(true));
    s.ack_ok(b, 9);
}

#[test]
fn one_registration_with_both_roles_owns_and_gets_the_changes() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    s.ask(a, Some(1), reg(3, "/svc", BOTH));
    s.ack_ok(a, 1);
    assert_eq!(s.notices_to_synced(a), [3]);
    s.write(a, None, "/svc/x", "1");
    assert!(matches!(
        s.take(a),
        Message::Notify {
            reg: 3,
            notice: Notice::Change { .. }
        }
    ));
}

#[test]
fn unregister_ends_the_two_roles() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (w, _) = s.join("watch");
    s.ask(w, Some(1), reg(1, "/svc/**", SUBSCRIBER));
    s.ack_ok(w, 1);
    s.notices_to_synced(w);
    let op = with(reg(3, "/svc", BOTH), |f| f.on_lost = vec![LostMark::Remove]);
    s.ask(a, Some(1), op);
    s.ack_ok(a, 1);
    s.notices_to_synced(a);
    s.write(a, None, "/svc/x", "1");
    s.take(a);
    s.take(w);
    s.ask(a, Some(2), Operation::Unregister { reg: 3 });
    // the state follows `on_lost`, as with `end_owner`
    assert!(matches!(
        s.take(w),
        Message::Notify {
            notice: Notice::Change { delete: true, .. },
            ..
        }
    ));
    s.ack_ok(a, 2);
    // no owner registration and no subscription stay
    s.none(a);
    s.ask(a, Some(9), event("/svc", None));
    assert_eq!(s.ack_err(a, 9), Code::NotOwner);
    s.none(a);
    // the registration is gone
    s.ask(a, Some(4), Operation::Unregister { reg: 3 });
    assert_eq!(s.ack_err(a, 4), Code::BadValue);
}

#[test]
fn a_registration_that_breaks_a_rule_is_refused_and_changes_nothing() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    s.ask(a, Some(1), reg(1, "/svc", BOTH));
    s.ack_ok(a, 1);
    s.notices_to_synced(a);
    let bad = [
        // a number that the connection has, for each role
        reg(1, "/other", OWNER),
        reg(1, "/other/**", SUBSCRIBER),
        // the peer owns the path with another registration
        reg(2, "/svc", OWNER),
        // `**` is not for an owner
        reg(2, "/a/**", OWNER),
        reg(2, "/a/**", BOTH),
        // each path of a subscriber is a good pattern
        paths(reg(2, "/a/**", SUBSCRIBER), &["b"]),
        // a datastore that the hub does not have
        reg(2, "/a", OWNER).tap_datastore("nowhere"),
        // the fields of an owner, without `owner`
        with(reg(2, "/a", SUBSCRIBER), |f| f.handles = vec![Handle::Call]),
        with(reg(2, "/a", SUBSCRIBER), |f| f.priority = 1),
        with(reg(2, "/a", SUBSCRIBER), |f| {
            f.on_lost = vec![LostMark::Keep]
        }),
        with(reg(2, "/a", SUBSCRIBER), |f| f.refresh_ms = Some(5)),
        // not built yet (docs/register-design.md)
        with(reg(2, "/a", OWNER), |f| f.on_lost = vec![LostMark::Refuse]),
        // `refresh_ms` is for an owner that handles `refresh`
        with(reg(2, "/a", OWNER), |f| f.refresh_ms = Some(5)),
        with(reg(2, "/a", OWNER), |f| {
            f.handles = vec![Handle::Refresh];
            f.refresh_ms = Some(0);
        }),
        // an owner that handles `refresh` states the interval
        with(reg(2, "/a", OWNER), |f| f.handles = vec![Handle::Refresh]),
    ];
    for op in bad {
        let text = format!("{op:?}");
        s.ask(a, Some(8), op);
        assert_eq!(s.ack_err(a, 8), Code::BadValue, "{text}");
        s.none(a);
    }
    // the first registration is as it was, and nothing else is there
    s.write(a, Some(9), "/svc/x", "1");
    assert!(matches!(s.take(a), Message::Notify { reg: 1, .. }));
    s.ack_ok(a, 9);
    s.ask(a, Some(9), event("/a", None));
    assert_eq!(s.ack_err(a, 9), Code::NotOwner);
}

trait Tap {
    fn tap_datastore(self, name: &str) -> Self;
}

impl Tap for Operation {
    fn tap_datastore(self, name: &str) -> Self {
        with(self, |f| f.datastore = name.into())
    }
}

#[test]
fn a_call_goes_only_to_an_owner_that_handles_calls() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (c, _) = s.join("ui");
    let call = |path: &str| Operation::Call {
        reg: None,
        datastore: "main".into(),
        path: path.into(),
        timeout_ms: None,
        payload: None,
    };
    s.ask(
        a,
        Some(1),
        with(reg(1, "/with", OWNER), |f| f.handles = vec![Handle::Call]),
    );
    s.ack_ok(a, 1);
    s.ask(a, Some(2), reg(2, "/without", OWNER));
    s.ack_ok(a, 2);
    s.ask(c, Some(5), call("/with/reset"));
    assert!(matches!(
        s.take(a),
        Message::Request { op: Operation::Call { path, .. }, .. } if path == "/with/reset"
    ));
    s.none(c);
    // the answer comes at once, not at the time limit
    s.ask(c, Some(6), call("/without/reset"));
    assert_eq!(s.ack_err(c, 6), Code::NoOwner);
    s.none(a);
}

#[test]
fn a_get_asks_only_an_owner_that_handles_refresh() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (c, _) = s.join("ui");
    let get = |path: &str| Operation::Get {
        datastore: "main".into(),
        path: path.into(),
        timeout_ms: None,
        content: crate::ipc::op::Nodes::All,
    };
    let fresh = with(reg(1, "/with", OWNER), |f| {
        f.handles = vec![Handle::Refresh];
        f.refresh_ms = Some(1000);
    });
    s.ask(a, Some(1), fresh);
    s.ack_ok(a, 1);
    // an interval below the shortest time of the hub is accepted
    let short = with(reg(2, "/short", OWNER), |f| {
        f.handles = vec![Handle::Refresh];
        f.refresh_ms = Some(1);
    });
    s.ask(a, Some(2), short);
    s.ack_ok(a, 2);
    s.ask(a, Some(3), reg(3, "/without", OWNER));
    s.ack_ok(a, 3);
    for path in ["/with", "/short"] {
        s.ask(c, Some(5), get(path));
        assert!(matches!(
            s.take(a),
            Message::Request { op: Operation::Refresh { path: p, .. }, .. } if p == path
        ));
        s.none(c);
    }
    s.ask(c, Some(6), get("/without"));
    s.ack_ok(c, 6);
    s.none(a);
}

#[test]
fn the_notice_owner_has_the_number_of_the_registration() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    let copy = |n: u64, priority: i64| {
        with(reg(n, "/svc", OWNER), |f| {
            (f.priority, f.group) = (priority, Some("svc".into()))
        })
    };
    s.ask(a, Some(1), copy(4, 10));
    s.ack_ok(a, 1);
    s.none(a);
    s.ask(b, Some(1), copy(6, 5));
    let waiting = Notice::Owner {
        datastore: "main".into(),
        path: "/svc".into(),
        state: OwnerState::Waiting,
    };
    assert_eq!(
        s.take(b),
        Message::Notify {
            reg: 6,
            notice: waiting
        }
    );
    s.ack_ok(b, 1);
    // the first owner goes: the second one is the owner
    s.ask(a, Some(2), Operation::Unregister { reg: 4 });
    s.ack_ok(a, 2);
    let first = Notice::Owner {
        datastore: "main".into(),
        path: "/svc".into(),
        state: OwnerState::First,
    };
    assert_eq!(
        s.take(b),
        Message::Notify {
            reg: 6,
            notice: first
        }
    );
}

#[test]
fn the_old_operations_are_unknown() {
    let mut s = Sim::new();
    let (c, _) = s.join("a");
    for text in [
        "op: claim\ndatastore: main\npath: /a\n",
        "op: unclaim\ndatastore: main\npath: /a\n",
        "op: subscribe\ndatastore: main\npath: /a\n",
        "op: unsubscribe\nsub: 1\n",
    ] {
        s.say(c, &format!("type: request\nid: 4\n{text}"));
        assert_eq!(response_code(s.take(c)), (4, Code::UnknownOp), "{text}");
    }
    // nothing came of them: the peer is not the owner of the path
    s.ask(c, Some(5), event("/a", None));
    assert_eq!(s.ack_err(c, 5), Code::NotOwner);
}

#[test]
fn a_call_and_a_refresh_carry_the_registration_of_the_owner() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (c, _) = s.join("ui");
    let both = with(reg(7, "/svc", OWNER), |f| {
        f.handles = vec![Handle::Call, Handle::Refresh];
        f.refresh_ms = Some(1000);
    });
    s.ask(a, Some(1), both);
    s.ack_ok(a, 1);
    // the hub does not use a `reg` that the requester writes
    let call = Operation::Call {
        reg: Some(99),
        datastore: "main".into(),
        path: "/svc/reset".into(),
        timeout_ms: None,
        payload: None,
    };
    s.ask(c, Some(5), call);
    assert!(matches!(
        s.take(a),
        Message::Request {
            op: Operation::Call { reg: Some(7), .. },
            ..
        }
    ));
    let get = Operation::Get {
        datastore: "main".into(),
        path: "/svc".into(),
        timeout_ms: None,
        content: crate::ipc::op::Nodes::All,
    };
    s.ask(c, Some(6), get);
    assert!(matches!(
        s.take(a),
        Message::Request {
            op: Operation::Refresh { reg: Some(7), .. },
            ..
        }
    ));
}

#[test]
fn a_call_goes_past_an_owner_without_call_to_the_owner_above_it() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    let (c, _) = s.join("ui");
    let call = |path: &str| Operation::Call {
        reg: None,
        datastore: "main".into(),
        path: path.into(),
        timeout_ms: None,
        payload: None,
    };
    s.ask(
        a,
        Some(1),
        with(reg(1, "/a", OWNER), |f| f.handles = vec![Handle::Call]),
    );
    s.ack_ok(a, 1);
    s.ask(b, Some(1), reg(1, "/a/b", OWNER));
    s.ack_ok(b, 1);
    // the owner of `/a/b` has no `call`, so the owner of `/a` gets the call
    s.ask(c, Some(5), call("/a/b/x"));
    assert!(matches!(
        s.take(a),
        Message::Request {
            op: Operation::Call { reg: Some(1), .. },
            ..
        }
    ));
    s.none(b);
}

#[test]
fn a_call_has_no_owner_when_no_owner_at_or_above_it_has_call() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    let (c, _) = s.join("ui");
    s.ask(a, Some(1), reg(1, "/a", OWNER));
    s.ack_ok(a, 1);
    s.ask(b, Some(1), reg(1, "/a/b", OWNER));
    s.ack_ok(b, 1);
    let call = Operation::Call {
        reg: None,
        datastore: "main".into(),
        path: "/a/b/x".into(),
        timeout_ms: None,
        payload: None,
    };
    s.ask(c, Some(5), call);
    assert_eq!(s.ack_err(c, 5), Code::NoOwner);
    s.none(a);
    s.none(b);
}

#[test]
fn a_call_does_not_go_to_an_owner_registration_that_is_not_the_owner_of_its_path() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    let (c, _) = s.join("ui");
    // `a` is the owner of `/a`, and it has no `call`
    let first = with(reg(1, "/a", OWNER), |f| {
        (f.priority, f.group) = (10, Some("g".into()))
    });
    s.ask(a, Some(1), first);
    s.ack_ok(a, 1);
    // `b` is behind `a` on the path
    let second = with(reg(1, "/a", OWNER), |f| {
        (f.handles, f.group) = (vec![Handle::Call], Some("g".into()))
    });
    s.ask(b, Some(1), second);
    s.take(b);
    s.ack_ok(b, 1);
    let call = Operation::Call {
        reg: None,
        datastore: "main".into(),
        path: "/a/x".into(),
        timeout_ms: None,
        payload: None,
    };
    s.ask(c, Some(5), call);
    assert_eq!(s.ack_err(c, 5), Code::NoOwner);
    s.none(a);
    s.none(b);
}

/// The registrations of the peers called `name`, as `list_peers` gives them, as YAML.
fn listed(s: &mut Sim, c: u64, name: &str) -> String {
    let op = Operation::ListPeers {
        name: Some(name.into()),
    };
    s.ask(c, Some(90), op);
    match s.take(c) {
        Message::Reply {
            reply: Reply {
                result: Ok(Some(p)),
                ..
            },
            ..
        } => {
            let peers = p.get("peers").unwrap().as_list().unwrap();
            let regs: Vec<Value> = peers
                .iter()
                .map(|p| {
                    p.get("registrations")
                        .cloned()
                        .unwrap_or(Value::scalar("none"))
                })
                .collect();
            crate::ipc::wire::emit(&Value::List(regs))
                .trim_start()
                .to_owned()
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn list_peers_gives_the_registrations_of_each_peer() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (ui, _) = s.join("ui");
    let owner = with(reg(1, "/a", OWNER), |f| {
        f.handles = vec![Handle::Call];
        f.priority = 5;
    });
    s.ask(a, Some(1), owner);
    s.ack_ok(a, 1);
    s.ask(
        a,
        Some(2),
        with(reg(2, "/b/**", SUBSCRIBER), |f| f.initial = false),
    );
    s.ack_ok(a, 2);
    let both = with(reg(3, "/c", &[RegRole::Subscriber, RegRole::Owner]), |f| {
        f.initial = false
    });
    s.ask(a, Some(3), both);
    s.ack_ok(a, 3);
    let want = "\
- - reg: 1
    datastore: main
    paths:
      - /a
    roles:
      - owner
    handles:
      - call
    priority: 5
  - reg: 2
    datastore: main
    paths:
      - \"/b/**\"
    roles:
      - subscriber
  - reg: 3
    datastore: main
    paths:
      - /c
    roles:
      - subscriber
      - owner
    priority: 0
";
    assert_eq!(listed(&mut s, ui, "a"), want);
    // a peer without a registration has an empty list
    assert_eq!(listed(&mut s, ui, "ui"), "- []\n");
    // and a registration that ended is not in the list
    s.ask(a, Some(4), Operation::Unregister { reg: 2 });
    s.ack_ok(a, 4);
    assert!(!listed(&mut s, ui, "a").contains("/b/**"));
}

/// An owner registration of `path` with the group `group`.
fn in_group(n: u64, path: &str, group: Option<&str>) -> Operation {
    with(reg(n, path, OWNER), |f| f.group = group.map(str::to_owned))
}

#[test]
fn owners_of_different_groups_have_the_same_path_and_each_writes() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    let (c, _) = s.join("c");
    let (ui, _) = s.join("ui");
    // a group, another group, and no group
    s.ask(a, Some(1), in_group(1, "/svc", Some("x")));
    s.ack_ok(a, 1);
    s.ask(b, Some(1), in_group(1, "/svc", Some("y")));
    s.ack_ok(b, 1);
    s.ask(c, Some(1), in_group(1, "/svc", None));
    s.ack_ok(c, 1);
    assert!(s.owns(a) && s.owns(b) && s.owns(c));
    // a peer without a registration there does not write
    assert!(!s.owns(ui));
}

#[test]
fn a_second_owner_with_call_at_a_path_is_refused() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    let calls = |n: u64, path: &str, group: Option<&str>| {
        with(reg(n, path, OWNER), |f| {
            f.handles = vec![Handle::Call];
            f.group = group.map(str::to_owned);
        })
    };
    s.ask(a, Some(1), calls(1, "/svc", Some("x")));
    s.ack_ok(a, 1);
    // another group, and no group
    s.ask(b, Some(1), calls(1, "/svc", Some("y")));
    assert_eq!(s.ack_err(b, 1), Code::Denied);
    s.ask(b, Some(2), calls(2, "/svc", None));
    assert_eq!(s.ack_err(b, 2), Code::Denied);
    assert!(!s.owns(b));
    // without `call`, at another path, and in the same group
    s.ask(b, Some(3), in_group(3, "/svc", Some("y")));
    s.ack_ok(b, 3);
    s.ask(b, Some(4), calls(4, "/svc/part", None));
    s.ack_ok(b, 4);
    let (c, _) = s.join("c");
    s.ask(c, Some(5), calls(5, "/svc", Some("x")));
    assert_eq!(told(&mut s, c).1, OwnerState::Waiting);
    s.ack_ok(c, 5);
}

#[test]
fn on_lost_is_for_the_last_owner_of_a_path() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    let (ui, _) = s.join("ui");
    for c in [a, b] {
        s.ask(c, Some(1), reg(1, "/svc", OWNER));
        s.ack_ok(c, 1);
    }
    assert!(s.owns(a));
    s.closed_conn(a);
    // `b` has the path, so the data has no mark
    get(&mut s, ui, 5, "main", "/svc");
    assert_eq!(content(&mut s, ui).1, Vec::<String>::new());
    s.closed_conn(b);
    get(&mut s, ui, 6, "main", "/svc");
    assert_eq!(content(&mut s, ui).1, ["/svc"]);
}

#[test]
fn an_owner_of_the_same_group_at_the_same_path_waits() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    s.ask(a, Some(1), in_group(1, "/svc", Some("x")));
    s.ack_ok(a, 1);
    s.ask(b, Some(1), in_group(1, "/svc", Some("x")));
    assert!(matches!(
        s.take(b),
        Message::Notify {
            notice: Notice::Owner {
                state: OwnerState::Waiting,
                ..
            },
            ..
        }
    ));
    s.ack_ok(b, 1);
    assert!(s.owns(a));
    assert!(!s.owns(b));
}

#[test]
fn an_owner_of_another_group_takes_a_deeper_path_and_the_same_path() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    s.ask(a, Some(1), in_group(1, "/svc", Some("x")));
    s.ack_ok(a, 1);
    s.ask(b, Some(1), in_group(1, "/svc/part", Some("y")));
    s.ack_ok(b, 1);
    s.ask(b, Some(2), in_group(2, "/other", None));
    s.ack_ok(b, 2);
    // a peer without a group is a group of its own, and it takes the same path
    s.ask(a, Some(3), in_group(3, "/other", None));
    s.ack_ok(a, 3);
}

/// True if the hub accepts a write of `c` at `path`.
fn writes(s: &mut Sim, c: u64, path: &str) -> bool {
    s.writes_as_owner(c, path)
}

/// The next message for `c`: a notice `owner`. It gives the path and the state.
#[track_caller]
fn told(s: &mut Sim, c: u64) -> (String, OwnerState) {
    match s.take(c) {
        Message::Notify {
            notice: Notice::Owner { path, state, .. },
            ..
        } => (path, state),
        other => panic!("{other:?}"),
    }
}

/// A hub with the peers `a` and `b` of the group `g`. `a` owns `/x`, and `b` came later with
/// `/y` and `/x`.
fn two_of_a_group() -> (Sim, u64, u64) {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    s.ask(a, Some(1), in_group(1, "/x", Some("g")));
    s.ack_ok(a, 1);
    for (n, path) in [(1, "/y"), (2, "/x")] {
        s.ask(b, Some(n), in_group(n, path, Some("g")));
        assert_eq!(told(&mut s, b), (path.to_owned(), OwnerState::Waiting));
        s.ack_ok(b, n);
    }
    (s, a, b)
}

#[test]
fn the_first_peer_of_a_group_is_active_and_the_others_wait_at_each_path() {
    let (mut s, a, b) = two_of_a_group();
    assert!(writes(&mut s, a, "/x/v"));
    // `b` waits at `/y` too, where no other peer has a registration
    assert!(!writes(&mut s, b, "/x/v"));
    assert!(!writes(&mut s, b, "/y/v"));
    // and no other peer writes there
    assert!(!writes(&mut s, a, "/y/v"));
}

#[test]
fn a_higher_priority_does_not_make_a_peer_of_a_group_active() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    s.ask(a, Some(1), in_group(1, "/x", Some("g")));
    s.ack_ok(a, 1);
    let high = with(reg(1, "/x", OWNER), |f| {
        f.group = Some("g".into());
        f.priority = 9;
    });
    s.ask(b, Some(1), high);
    assert_eq!(told(&mut s, b), ("/x".to_owned(), OwnerState::Waiting));
    s.ack_ok(b, 1);
    s.none(a);
    assert!(writes(&mut s, a, "/x/v"));
    assert!(!writes(&mut s, b, "/x/v"));
}

#[test]
fn the_next_peer_of_a_group_is_active_when_the_active_peer_is_lost() {
    let (mut s, a, b) = two_of_a_group();
    let (c, _) = s.join("c");
    s.ask(c, Some(1), in_group(1, "/x", Some("g")));
    assert_eq!(told(&mut s, c).1, OwnerState::Waiting);
    s.ack_ok(c, 1);
    assert!(writes(&mut s, a, "/x/v"));
    s.closed_conn(a);
    // all the registrations of `b` start at the same time
    let mut started = [told(&mut s, b), told(&mut s, b)];
    started.sort_by(|x, y| x.0.cmp(&y.0));
    let first = |path: &str| (path.to_owned(), OwnerState::First);
    assert_eq!(started, [first("/x"), first("/y")]);
    s.none(b);
    s.none(c);
    assert!(writes(&mut s, b, "/x/v") && writes(&mut s, b, "/y/v"));
    assert!(!writes(&mut s, c, "/x/v"));
    // the data of the peer that was lost is not stale: the group has a peer
    get(&mut s, c, 5, "main", "/x");
    let (_, stale) = content(&mut s, c);
    assert_eq!(stale, Vec::<String>::new());
}

#[test]
fn on_lost_is_for_the_last_peer_of_a_group() {
    let (mut s, a, b) = two_of_a_group();
    let (ui, _) = s.join("ui");
    assert!(writes(&mut s, a, "/x/v"));
    s.closed_conn(a);
    told(&mut s, b);
    told(&mut s, b);
    s.closed_conn(b);
    get(&mut s, ui, 5, "main", "/x");
    let (_, stale) = content(&mut s, ui);
    assert_eq!(stale, ["/x"]);
}

#[test]
fn a_peer_that_ends_its_registrations_of_a_group_and_comes_back_waits() {
    let (mut s, a, b) = two_of_a_group();
    s.ask(a, Some(2), Operation::Unregister { reg: 1 });
    s.ack_ok(a, 2);
    let mut started = [told(&mut s, b), told(&mut s, b)];
    started.sort_by(|x, y| x.0.cmp(&y.0));
    assert_eq!(started[0], ("/x".to_owned(), OwnerState::First));
    assert!(writes(&mut s, b, "/x/v"));
    // `a` comes back: it does not take the group back
    s.ask(a, Some(3), in_group(3, "/x", Some("g")));
    assert_eq!(told(&mut s, a), ("/x".to_owned(), OwnerState::Waiting));
    s.ack_ok(a, 3);
    assert!(!writes(&mut s, a, "/x/v"));
    assert!(writes(&mut s, b, "/x/v"));
}

#[test]
fn a_peer_with_a_registration_left_in_the_group_stays_active() {
    let (mut s, a, b) = two_of_a_group();
    s.ask(a, Some(2), in_group(2, "/z", Some("g")));
    s.ack_ok(a, 2);
    s.ask(a, Some(3), Operation::Unregister { reg: 1 });
    s.ack_ok(a, 3);
    s.none(b);
    assert!(writes(&mut s, a, "/z/v"));
    assert!(!writes(&mut s, b, "/y/v"));
}

/// `op` with more paths.
fn paths(mut op: Operation, more: &[&str]) -> Operation {
    if let Operation::Register { more_paths, .. } = &mut op {
        *more_paths = more.iter().map(|p| (*p).to_owned()).collect();
    }
    op
}

#[test]
fn a_subscriber_registration_has_more_than_one_path() {
    let mut s = Sim::new();
    let (p, _) = s.join("p");
    let (ui, _) = s.join("ui");
    s.write(p, None, "/a", "{x: 1, y: 2, z: 3}");
    s.write(p, None, "/b", "k: 1");
    s.ask(
        ui,
        Some(3),
        paths(reg(3, "/a/x", SUBSCRIBER), &["/a/y", "/b/**"]),
    );
    s.ack_ok(ui, 3);
    // the content of each path, then one `synced`
    let first: Vec<String> = (0..3).map(|_| s.change(ui).1).collect();
    assert_eq!(first, ["/a/x", "/a/y", "/b"]);
    s.synced(ui, 3);
    s.write(p, None, "/a/y", "5");
    assert_eq!(s.change(ui).1, "/a/y");
    s.write(p, None, "/b/k", "2");
    assert_eq!(s.change(ui).1, "/b/k");
    // a change that no path matches does not come
    s.write(p, None, "/a/z", "9");
    s.none(ui);
    // the registration has all its paths in the list of the peers
    s.ask(ui, Some(9), Operation::ListPeers { name: None });
    let list = format!("{:?}", s.take(ui));
    assert!(list.contains("/a/y") && list.contains("/b/**"), "{list}");
    // the end of the registration ends each path
    s.ask(ui, Some(4), Operation::Unregister { reg: 3 });
    s.ack_ok(ui, 4);
    s.write(p, None, "/a/x", "7");
    s.write(p, None, "/b/k", "3");
    s.none(ui);
}

#[test]
fn paths_of_a_subscriber_that_have_the_same_data_get_a_change_one_time() {
    let mut s = Sim::new();
    let (p, _) = s.join("p");
    let (ui, _) = s.join("ui");
    s.write(p, None, "/a", "{x: 1, y: 2}");
    s.ask(ui, Some(3), paths(reg(3, "/a/**", SUBSCRIBER), &["/a/x"]));
    s.ack_ok(ui, 3);
    assert_eq!(s.change(ui).1, "/a");
    s.synced(ui, 3);
    s.write(p, None, "/a/x", "5");
    assert_eq!(s.change(ui).1, "/a/x");
    s.none(ui);
}

#[test]
fn an_owner_with_a_pattern_can_be_a_subscriber_of_its_paths() {
    let mut s = Sim::new();
    let (p, _) = s.join("p");
    s.ask(p, Some(1), paths(reg(1, "/a/*/x", BOTH), &["/b"]));
    s.ack_ok(p, 1);
    s.synced(p, 1);
    s.write(p, None, "/a/k/x", "1");
    assert_eq!(s.change(p).1, "/a/k/x");
    s.write(p, None, "/b/n", "1");
    assert_eq!(s.change(p).1, "/b/n");
}

#[test]
fn a_registration_that_is_refused_does_not_put_its_peer_in_the_group() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    let bad = with(reg(1, "/x", OWNER), |f| {
        f.group = Some("g".into());
        (f.handles, f.refresh_ms) = (vec![Handle::Refresh], Some(0));
    });
    s.ask(a, Some(1), bad);
    assert_eq!(s.ack_err(a, 1), Code::BadValue);
    // `a` is not the active peer of the group: `b` is the first peer of it
    s.ask(b, Some(1), in_group(1, "/x", Some("g")));
    s.ack_ok(b, 1);
    assert!(writes(&mut s, b, "/x/v"));
}

#[test]
fn a_group_without_a_name_is_refused() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    s.ask(a, Some(1), in_group(1, "/x", Some("")));
    assert_eq!(s.ack_err(a, 1), Code::BadValue);
    // a name is accepted
    s.ask(a, Some(1), in_group(1, "/x", Some("g")));
    s.ack_ok(a, 1);
}

#[test]
fn a_peer_that_waits_sends_no_event_at_its_path() {
    let (mut s, a, b) = two_of_a_group();
    // `/y` has only the registration of `b`, and that registration waits
    s.ask(b, Some(7), event("/y", Some("alarm")));
    assert_eq!(s.ack_err(b, 7), Code::NotOwner);
    s.ask(b, Some(8), event("/x", Some("alarm")));
    assert_eq!(s.ack_err(b, 8), Code::NotOwner);
    // the active peer sends one
    s.ask(a, Some(7), event("/x", Some("alarm")));
    s.ack_ok(a, 7);
}
