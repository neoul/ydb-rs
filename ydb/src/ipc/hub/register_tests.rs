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
        preempt: true,
        restore: false,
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
        preempt,
        restore,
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
            preempt: true,
            restore: false,
            refresh_ms: None,
            initial: true,
            datastore: "main".into(),
            group: None,
        };
        change(&mut f);
        (*handles, *priority, *on_lost) = (f.handles, f.priority, f.on_lost);
        (*preempt, *restore, *refresh_ms) = (f.preempt, f.restore, f.refresh_ms);
        (*initial, *datastore, *group) = (f.initial, f.datastore, f.group);
    }
    op
}

struct Fields {
    handles: Vec<Handle>,
    priority: i64,
    on_lost: Vec<LostMark>,
    preempt: bool,
    restore: bool,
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
fn an_owner_writes_its_path_and_another_peer_does_not() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    s.ask(a, Some(1), reg(1, "/svc", OWNER));
    s.ack_ok(a, 1);
    assert!(s.owns(a));
    s.write(b, Some(9), "/svc/x", "2");
    assert_eq!(s.ack_err(b, 9), Code::NotOwner);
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
    assert!(!s.owns(a));
    s.none(a);
    // the registration is gone
    s.ask(a, Some(4), Operation::Unregister { reg: 3 });
    assert_eq!(s.ack_err(a, 4), Code::BadValue);
}

#[test]
fn a_registration_that_breaks_a_rule_is_refused_and_changes_nothing() {
    let mut s = Sim::with(HubConfig {
        datastores: vec![
            Sim::new().hub.cfg.datastores[0].clone(),
            Datastore {
                name: "cfg".into(),
                write_permission: "any".into(),
                ..Sim::new().hub.cfg.datastores[0].clone()
            },
        ],
        ..Sim::new().hub.cfg.clone()
    });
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
        // an owner has a fixed path
        reg(2, "/a/*", OWNER),
        reg(2, "/a/**", BOTH),
        // a datastore that the hub does not have
        reg(2, "/a", OWNER).tap_datastore("nowhere"),
        // the fields for the data of an owner, in a datastore that each peer writes
        with(reg(2, "/a", OWNER), |f| {
            f.datastore = "cfg".into();
            f.preempt = false;
        }),
        // the fields of an owner, without `owner`
        with(reg(2, "/a", SUBSCRIBER), |f| f.handles = vec![Handle::Call]),
        with(reg(2, "/a", SUBSCRIBER), |f| f.priority = 1),
        with(reg(2, "/a", SUBSCRIBER), |f| {
            f.on_lost = vec![LostMark::Keep]
        }),
        with(reg(2, "/a", SUBSCRIBER), |f| f.preempt = false),
        with(reg(2, "/a", SUBSCRIBER), |f| f.restore = true),
        with(reg(2, "/a", SUBSCRIBER), |f| f.refresh_ms = Some(5)),
        // `check` and `apply` are not for a datastore that only the owner writes
        with(reg(2, "/a", OWNER), |f| f.handles = vec![Handle::Check]),
        with(reg(2, "/a", OWNER), |f| f.handles = vec![Handle::Apply]),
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
    s.write(a, Some(9), "/a/x", "1");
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
    // nothing came of them
    s.write(c, Some(5), "/a/x", "1");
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
fn an_owner_of_another_group_at_the_same_path_is_refused() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    let (c, _) = s.join("c");
    s.ask(a, Some(1), in_group(1, "/svc", Some("x")));
    s.ack_ok(a, 1);
    // another group, and no group
    s.ask(b, Some(1), in_group(1, "/svc", Some("y")));
    assert_eq!(s.ack_err(b, 1), Code::Denied);
    s.ask(c, Some(1), in_group(1, "/svc", None));
    assert_eq!(s.ack_err(c, 1), Code::Denied);
    // the refused peer owns nothing
    assert!(!s.owns(b));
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
fn an_owner_of_another_group_takes_a_deeper_path_and_the_path_of_no_group() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    s.ask(a, Some(1), in_group(1, "/svc", Some("x")));
    s.ack_ok(a, 1);
    s.ask(b, Some(1), in_group(1, "/svc/part", Some("y")));
    s.ack_ok(b, 1);
    s.ask(b, Some(2), in_group(2, "/other", None));
    s.ack_ok(b, 2);
    // a peer without a group is a group of its own
    s.ask(a, Some(3), in_group(3, "/other", None));
    assert_eq!(s.ack_err(a, 3), Code::Denied);
}
