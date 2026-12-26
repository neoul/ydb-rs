//! A `get` that asks the owner for fresh data first (docs/pull-read-design.md).

use super::*;

/// A `get` that the hub sent because a peer reads: (from, id, path, timeout_ms).
pub(super) type Asked = (String, u64, String, u64);

impl Sim {
    /// An owner registration of `path` that the hub refreshes at most each `refresh_ms`.
    fn own_refresh(&mut self, c: u64, path: &str, prio: i64, refresh_ms: u64) {
        let op = own(Own {
            datastore: "main".into(),
            path: path.into(),
            priority: prio,
            on_lost: OnLost::Stale,
            refresh_ms: Some(refresh_ms),
            group: None,
        });
        self.ask(c, Some(1), op);
        self.ack_owner(c, 1);
    }

    fn get(&mut self, c: u64, id: u64, path: &str, timeout_ms: Option<u64>) {
        let op = Operation::Get {
            datastore: "main".into(),
            path: path.into(),
            timeout_ms,
            content: crate::ipc::op::Nodes::All,
            metadata: false,
        };
        self.ask(c, Some(id), op);
    }

    /// The next message, which must be the `get` of the hub for a read.
    #[track_caller]
    pub(super) fn refresh(&mut self, c: u64) -> Asked {
        match self.take(c) {
            Message::Request {
                id: Some(id),
                from: Some(from),
                op:
                    Operation::OwnerGet {
                        reg: _,
                        datastore: _,
                        paths,
                        timeout_ms,
                        initial: false,
                    },
            } => {
                assert_eq!(paths.len(), 1);
                (from, id, paths[0].clone(), timeout_ms)
            }
            other => panic!("expected a `get` for a read, got {other:?}"),
        }
    }

    /// `c` answers with the data that the hub has.
    fn refreshed(&mut self, c: u64, asked: &Asked) {
        let data = self.hub.stores["main"].content();
        self.send(c, &answer(Some(&asked.0), asked.1, Some(data)));
    }

    /// `c` answers with `yaml`, one tree from the root.
    pub(super) fn read_gives(&mut self, c: u64, asked: &Asked, yaml: &str) {
        self.answer_with(c, &asked.0, asked.1, yaml);
    }

    /// The next message, which must be the content for `get` `id`: (payload, unrefreshed).
    #[track_caller]
    pub(super) fn content_for(&mut self, c: u64, id: u64) -> (Option<Value>, Vec<String>) {
        match self.take(c) {
            Message::Reply {
                reply:
                    Reply {
                        id: i,
                        result: Ok(payload),
                        unrefreshed,
                        ..
                    },
                ..
            } => {
                assert_eq!(i, id);
                (payload, unrefreshed)
            }
            other => panic!("expected content, got {other:?}"),
        }
    }
}

/// An owner of `/if` with `refresh_ms` 1000, and a reader.
fn setup() -> (Sim, u64, u64) {
    let mut s = Sim::new();
    let (p, _) = s.join("stats");
    s.own_refresh(p, "/if", 0, 1000);
    let (c, _) = s.join("reader");
    (s, p, c)
}

#[test]
fn a_get_without_a_refresh_owner_reads_the_store_at_once() {
    let mut s = Sim::new();
    let (p, _) = s.join("stats");
    s.add_owner(p, 1, "/if", 0, OnLost::Stale);
    s.ack_owner(p, 1);
    s.write(p, None, "/if/eth0", "rx: 1");
    let (c, _) = s.join("reader");
    s.get(c, 7, "/if/eth0", None);
    let (payload, unrefreshed) = s.content_for(c, 7);
    assert_eq!(payload, Some(v("rx: 1")));
    assert!(unrefreshed.is_empty());
    s.none(p);
}

#[test]
fn a_get_asks_the_owner_and_answers_with_its_data() {
    let (mut s, p, c) = setup();
    s.get(c, 7, "/if/eth0", None);
    let asked = s.refresh(p);
    assert_eq!(asked.2, "/if/eth0");
    assert_eq!(asked.3, 5_000);
    s.none(c);
    s.read_gives(p, &asked, "if: {eth0: {rx: 5}}");
    let (payload, unrefreshed) = s.content_for(c, 7);
    assert_eq!(payload, Some(v("rx: 5")));
    assert!(unrefreshed.is_empty());
}

#[test]
fn a_get_above_the_owner_asks_for_the_path_of_the_owner() {
    let (mut s, p, c) = setup();
    s.get(c, 7, "/", None);
    assert_eq!(s.refresh(p).2, "/if");
}

#[test]
fn a_get_in_the_interval_reads_the_store_and_one_after_it_asks_again() {
    let (mut s, p, c) = setup();
    s.get(c, 7, "/if/eth0", None);
    let asked = s.refresh(p);
    s.refreshed(p, &asked);
    s.content_for(c, 7);
    s.advance(999);
    s.get(c, 8, "/if/eth0", None);
    s.content_for(c, 8);
    s.none(p);
    s.advance(1);
    s.get(c, 9, "/if/eth0", None);
    s.refresh(p);
}

#[test]
fn a_refresh_of_a_path_above_covers_the_paths_below_it() {
    let (mut s, p, c) = setup();
    s.get(c, 7, "/if", None);
    let asked = s.refresh(p);
    s.refreshed(p, &asked);
    s.content_for(c, 7);
    s.get(c, 8, "/if/eth0", None);
    s.content_for(c, 8);
    s.none(p);
}

#[test]
fn a_get_joins_a_refresh_in_flight() {
    let (mut s, p, c) = setup();
    let (c2, _) = s.join("other");
    s.get(c, 7, "/if", None);
    s.get(c2, 3, "/if/eth0", None);
    let asked = s.refresh(p);
    s.none(p);
    s.read_gives(p, &asked, "if: {eth0: {rx: 2}}");
    assert_eq!(s.content_for(c, 7).1, Vec::<String>::new());
    assert_eq!(s.content_for(c2, 3).0, Some(v("rx: 2")));
}

#[test]
fn a_refresh_that_ends_in_time_out_marks_the_path() {
    let (mut s, p, c) = setup();
    s.write(p, None, "/if/eth0", "rx: 1");
    s.get(c, 7, "/if/eth0", Some(100));
    let asked = s.refresh(p);
    assert_eq!(asked.3, 100);
    s.advance(100);
    let (payload, unrefreshed) = s.content_for(c, 7);
    assert_eq!(payload, Some(v("rx: 1")));
    assert_eq!(unrefreshed, vec!["/if/eth0".to_string()]);
    match s.take(p) {
        Message::Request {
            op: Operation::Cancel { target },
            ..
        } => assert_eq!(target, asked.1),
        other => panic!("expected a cancel, got {other:?}"),
    }
    // a failure starts the interval too
    s.get(c, 8, "/if/eth0", None);
    s.content_for(c, 8);
    s.none(p);
}

#[test]
fn a_refresh_that_the_owner_refuses_marks_the_path() {
    let (mut s, p, c) = setup();
    s.get(c, 7, "/if/eth0", None);
    let asked = s.refresh(p);
    let reply = Reply {
        version: None,
        detail: None,
        id: asked.1,
        result: Err((Code::Denied, "no counters".into())),
        stale: Vec::new(),
        unrefreshed: Vec::new(),
        warnings: Vec::new(),
        metadata: None,
    };
    s.send(
        p,
        &Message::Reply {
            to: Some(asked.0.clone()),
            reply,
        },
    );
    assert_eq!(s.content_for(c, 7).1, vec!["/if/eth0".to_string()]);
}

#[test]
fn a_get_that_joins_answers_at_its_own_time_out() {
    let (mut s, p, c) = setup();
    s.get(c, 7, "/if", Some(1000));
    let asked = s.refresh(p);
    s.get(c, 8, "/if/eth0", Some(100));
    s.advance(100);
    assert_eq!(s.content_for(c, 8).1, vec!["/if/eth0".to_string()]);
    s.none(c);
    s.refreshed(p, &asked);
    assert!(s.content_for(c, 7).1.is_empty());
}

#[test]
fn a_lost_owner_marks_the_path() {
    let (mut s, p, c) = setup();
    s.get(c, 7, "/if/eth0", None);
    s.refresh(p);
    s.closed_conn(p);
    assert_eq!(s.content_for(c, 7).1, vec!["/if/eth0".to_string()]);
}

#[test]
fn a_get_asks_each_owner_below_it_and_waits_for_all() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    s.own_refresh(a, "/a", 0, 1000);
    let (b, _) = s.join("b");
    s.own_refresh(b, "/b", 0, 1000);
    let (n, _) = s.join("n");
    s.add_owner(n, 1, "/n", 0, OnLost::Stale);
    s.ack_owner(n, 1);
    let (c, _) = s.join("reader");
    s.get(c, 7, "/", None);
    let qa = s.refresh(a);
    let qb = s.refresh(b);
    assert_eq!((qa.2.as_str(), qb.2.as_str()), ("/a", "/b"));
    s.none(n);
    s.refreshed(a, &qa);
    s.none(c);
    s.refreshed(b, &qb);
    assert!(s.content_for(c, 7).1.is_empty());
}

#[test]
fn a_get_asks_each_owner_of_the_path_and_waits_for_all() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    for c in [a, b] {
        let op = Operation::Register {
            reg: 1,
            datastore: "main".into(),
            path: "/if".into(),
            more_paths: Vec::new(),
            roles: vec![RegRole::Owner],
            handles: vec![],
            priority: 0,
            on_lost: vec![],
            refresh_ms: Some(1000),
            group: None,
            initial: true,
            tags: true,
            schema: None,
            loads: false,
            config_only: false,
        };
        s.ask(c, Some(1), op);
        s.ack_ok(c, 1);
    }
    let (c, _) = s.join("reader");
    s.get(c, 7, "/if", None);
    let qa = s.refresh(a);
    let qb = s.refresh(b);
    s.refreshed(a, &qa);
    s.none(c);
    s.refreshed(b, &qb);
    assert!(s.content_for(c, 7).1.is_empty());
}

#[test]
fn a_owner_that_is_not_the_owner_is_not_asked() {
    let mut s = Sim::new();
    let (hi, _) = s.join("hi");
    s.add_copy(hi, 1, "/if", OnLost::Stale);
    s.ack_owner(hi, 1);
    // a copy of the program that waits
    let (lo, _) = s.join("lo");
    let op = own(Own {
        datastore: "main".into(),
        path: "/if".into(),
        priority: 1,
        on_lost: OnLost::Stale,
        refresh_ms: Some(1000),
        group: Some("copies".into()),
    });
    s.ask(lo, Some(1), op);
    s.ack_owner(lo, 1);
    s.owner_notice(lo, "/if", false);
    let (c, _) = s.join("reader");
    s.get(c, 7, "/if", None);
    s.content_for(c, 7);
    s.none(lo);
    s.none(hi);
}

#[test]
fn the_hub_keeps_the_shortest_interval() {
    let mut s = Sim::new();
    let (p, _) = s.join("stats");
    s.own_refresh(p, "/if", 0, 1);
    let (c, _) = s.join("reader");
    s.get(c, 7, "/if", None);
    let asked = s.refresh(p);
    s.refreshed(p, &asked);
    s.content_for(c, 7);
    s.advance(99);
    s.get(c, 8, "/if", None);
    s.content_for(c, 8);
    s.none(p);
    s.advance(1);
    s.get(c, 9, "/if", None);
    s.refresh(p);
}

#[test]
fn a_owner_with_refresh_ms_zero_is_refused() {
    let mut s = Sim::new();
    let (p, _) = s.join("stats");
    let op = own(Own {
        datastore: "main".into(),
        path: "/if".into(),
        priority: 0,
        on_lost: OnLost::Stale,
        refresh_ms: Some(0),
        group: None,
    });
    s.ask(p, Some(1), op);
    assert_eq!(s.ack_err(p, 1), Code::BadValue);
}

#[test]
fn a_get_with_a_timeout_out_of_range_is_refused() {
    let (mut s, p, c) = setup();
    s.get(c, 7, "/if", Some(0));
    assert_eq!(s.ack_err(c, 7), Code::BadValue);
    s.get(c, 8, "/if", Some(60_001));
    assert_eq!(s.ack_err(c, 8), Code::BadValue);
    s.none(p);
}

#[test]
fn a_peer_cannot_send_the_get_of_the_hub() {
    let (mut s, _p, c) = setup();
    let op = Operation::OwnerGet {
        reg: 1,
        datastore: "main".into(),
        paths: vec!["/if".into()],
        timeout_ms: 100,
        initial: false,
    };
    s.ask(c, Some(7), op);
    assert_eq!(s.ack_err(c, 7), Code::BadRequest);
}

#[test]
fn an_answer_from_another_connection_is_dropped() {
    let (mut s, p, c) = setup();
    s.get(c, 7, "/if", None);
    let asked = s.refresh(p);
    s.refreshed(c, &asked);
    s.none(c);
    s.refreshed(p, &asked);
    s.content_for(c, 7);
}

#[test]
fn a_requester_that_leaves_does_not_stop_the_refresh() {
    let (mut s, p, c) = setup();
    let (c2, _) = s.join("other");
    s.get(c, 7, "/if", None);
    let asked = s.refresh(p);
    s.closed_conn(c);
    s.get(c2, 3, "/if", None);
    s.none(p);
    s.refreshed(p, &asked);
    s.content_for(c2, 3);
}

#[test]
fn the_hub_does_not_ask_the_peer_that_reads() {
    let (mut s, p, _c) = setup();
    s.write(p, None, "/if/eth0", "rx: 1");
    s.get(p, 7, "/if/eth0", None);
    let (payload, unrefreshed) = s.content_for(p, 7);
    assert_eq!(payload, Some(v("rx: 1")));
    assert!(unrefreshed.is_empty());
}

#[test]
fn the_end_of_a_short_interval_keeps_the_time_of_a_long_one() {
    let mut s = Sim::new();
    let (a, _) = s.join("a");
    s.own_refresh(a, "/a", 0, 60_000);
    let (b, _) = s.join("b");
    s.own_refresh(b, "/b", 0, 100);
    let (c, _) = s.join("reader");
    s.get(c, 7, "/a", None);
    let qa = s.refresh(a);
    s.refreshed(a, &qa);
    s.content_for(c, 7);
    s.advance(200);
    s.get(c, 8, "/b", None);
    let qb = s.refresh(b);
    s.refreshed(b, &qb);
    s.content_for(c, 8);
    // 200 ms of the 60 s of `a` passed
    s.get(c, 9, "/a", None);
    s.content_for(c, 9);
    s.none(a);
}

#[test]
fn a_list_entry_in_another_spelling_is_the_same_path() {
    let (mut s, p, c) = setup();
    let (c2, _) = s.join("other");
    s.get(c, 7, "/if/eth[name=e0]", None);
    // in flight: the other spelling waits for it
    s.get(c2, 3, "/if/eth/e0", None);
    let asked = s.refresh(p);
    s.none(p);
    s.refreshed(p, &asked);
    s.content_for(c, 7);
    s.content_for(c2, 3);
    // ended: the other spelling is in the interval
    s.get(c, 8, "/if/eth[name='e0']/rx", None);
    s.content_for(c, 8);
    s.none(p);
}

/// A hub with an owner in `running`, which has a schema: the owner of `/if` that gives `first`, and a
/// reader. The registration is number 7.
fn with_schema(refresh_ms: u64, first: &str) -> (Sim, u64, u64) {
    // `running` also takes state, so it has no candidate
    let all = |cfg: &mut HubConfig| {
        cfg.datastores.retain(|d| d.name != "candidate");
        cfg.datastores[0].content = "all".into();
    };
    let mut s = super::txn::sim_with(all);
    let (p, _) = s.join("ifd");
    s.manual_load = true;
    let op = owner_at(&["/if"], refresh_ms);
    s.ask(p, Some(1), op);
    s.ack_ok(p, 1);
    let asked = s.load(p);
    s.manual_load = false;
    s.answer_with(p, &asked.0, asked.1, first);
    assert_eq!(s.loaded(p), (None, vec![]));
    let (c, _) = s.join("reader");
    (s, p, c)
}

pub(super) fn owner_at(paths: &[&str], refresh_ms: u64) -> Operation {
    Operation::Register {
        reg: 7,
        datastore: "running".into(),
        path: paths[0].into(),
        more_paths: paths[1..].iter().map(|p| (*p).to_owned()).collect(),
        roles: vec![RegRole::Owner],
        handles: vec![],
        priority: 0,
        on_lost: vec![],
        refresh_ms: Some(refresh_ms),
        group: None,
        initial: true,
        tags: true,
        schema: None,
        loads: false,
        config_only: false,
    }
}

impl Sim {
    /// `c` reads `path` in `running` with the kind `content`.
    pub(super) fn read(&mut self, c: u64, id: u64, path: &str, content: crate::ipc::op::Nodes) {
        let op = Operation::Get {
            datastore: "running".into(),
            path: path.into(),
            timeout_ms: None,
            content,
            metadata: false,
        };
        self.ask(c, Some(id), op);
    }
}

pub(super) const ALL: crate::ipc::op::Nodes = crate::ipc::op::Nodes::All;

#[test]
fn a_read_takes_the_configuration_and_the_state() {
    let first = "if: {eth: [{name: b, mtu: 1500, stats: {rx: 1, tx: 2}}, \
                 {name: a, mtu: 9000, stats: {rx: 3}}]}";
    let (mut s, p, c) = with_schema(1000, first);
    s.read(c, 7, "/if", ALL);
    let asked = s.refresh(p);
    // another `mtu`, no `tx`, no entry `a`, and a new entry
    let given = "if: {eth: [{name: b, mtu: 1, stats: {rx: 5}}, {name: z, mtu: 2}]}";
    s.read_gives(p, &asked, given);
    let (payload, unrefreshed) = s.content_for(c, 7);
    let want = "{eth: [{mtu: 1, name: b, stats: {rx: 5}}, {mtu: 2, name: z}]}";
    assert_eq!(payload, Some(v(want)));
    assert!(unrefreshed.is_empty());
    s.none(p);
}

#[test]
fn a_read_without_data_removes_the_configuration_and_the_state() {
    let first = "if: {eth: [{name: b, mtu: 1500, stats: {rx: 1}}], port: [{name: b, rx: 1}]}";
    let (mut s, p, c) = with_schema(1000, first);
    s.read(c, 7, "/if", ALL);
    let asked = s.refresh(p);
    s.send(p, &answer(Some(&asked.0), asked.1, None));
    let (payload, unrefreshed) = s.content_for(c, 7);
    assert_eq!((payload, unrefreshed), (None, vec![]));
}

#[test]
fn configuration_of_a_read_that_breaks_a_rule_stays_and_is_a_warning() {
    let (mut s, p, c) = with_schema(1000, "if: {port: [{name: a, rx: 1}]}");
    s.read(c, 7, "/if", ALL);
    let asked = s.refresh(p);
    // the reference has no target
    s.read_gives(p, &asked, "if: {port: [{name: a, rx: 1, peer: none}]}");
    let (error, warnings) = s.loaded(p);
    assert_eq!((error, warnings.len()), (None, 1));
    let (payload, unrefreshed) = s.content_for(c, 7);
    assert_eq!(payload, Some(v("{port: [{name: a, peer: none, rx: 1}]}")));
    assert!(unrefreshed.is_empty());
    // the next read changes only state, so the hub does not tell it again
    s.advance(1100);
    s.read(c, 8, "/if", ALL);
    let asked = s.refresh(p);
    s.read_gives(p, &asked, "if: {port: [{name: a, rx: 2, peer: none}]}");
    s.content_for(c, 8);
    s.none(p);
}

#[test]
fn a_read_while_a_change_is_in_work_does_not_take_data_of_the_owner() {
    let (mut s, p, c) = with_schema(1000, "if: {port: [{name: a, mtu: 1, rx: 1}]}");
    let (r, _) = s.join("other");
    // the owner applied the change, and the change did not end
    s.read(r, 6, "/if", ALL);
    let early = s.refresh(p);
    s.put(c, 7, "running", "/if/port[name=a]/mtu", "2");
    let apply = s.asked_to(p, "apply");
    s.read_gives(p, &early, "if: {port: [{name: a, mtu: 2, rx: 5}]}");
    let old = v("{port: [{mtu: 1, name: a, rx: 1}]}");
    let marked = vec!["/d:if".to_owned()];
    assert_eq!(s.content_for(r, 6), (Some(old.clone()), marked.clone()));
    // a read that starts now asks nobody
    s.advance(1100);
    s.read(r, 8, "/if", ALL);
    assert_eq!(s.content_for(r, 8), (Some(old.clone()), marked));
    s.none(p);
    // the change fails, and nothing of it is in the datastore
    s.says(p, &apply, Err((Code::Denied, "no")));
    let end = s.take(c);
    let failed = matches!(&end, Message::Reply { reply, .. } if reply.result.is_err());
    assert!(failed, "{end:?}");
    let store = s.hub.stores.get_mut("running").unwrap();
    assert_eq!(store.get(&["d:if".to_owned()]), Some(old));
}

#[test]
fn a_read_asks_each_registration_of_one_owner() {
    let mut s = Sim::new();
    let (p, _) = s.join("stats");
    for (reg, path) in [(1, "/if"), (2, "/if/stat")] {
        let op = own(Own {
            datastore: "main".into(),
            path: path.into(),
            priority: 0,
            on_lost: OnLost::Stale,
            refresh_ms: Some(1000),
            group: None,
        });
        s.ask(p, Some(reg), op);
        s.ack_owner(p, reg);
    }
    s.write(p, None, "/if", "{a: 1, stat: {rx: 1}}");
    let (c, _) = s.join("reader");
    s.get(c, 7, "/if", None);
    let (first, second) = (s.refresh(p), s.refresh(p));
    assert_eq!((first.2.as_str(), second.2.as_str()), ("/if", "/if/stat"));
    // the data of the other registration stays: each one gives the data of its paths
    s.read_gives(p, &second, "if: {stat: {rx: 2}}");
    s.read_gives(p, &first, "if: {a: 2}");
    let (payload, unrefreshed) = s.content_for(c, 7);
    assert_eq!(payload, Some(v("{a: 2, stat: {rx: 2}}")));
    assert!(unrefreshed.is_empty());
}

#[test]
fn a_read_leaves_the_stale_data_of_a_lost_owner_below() {
    let (mut s, p, c) = setup();
    let (q, _) = s.join("below");
    s.add_owner(q, 1, "/if/eth0/ospf", 0, OnLost::Stale);
    s.ack_owner(q, 1);
    s.write(q, None, "/if/eth0/ospf", "cost: 1");
    // an owner above has the node too: it gets the write as a fact
    s.agree();
    s.closed_conn(q);
    s.get(c, 7, "/if/eth0", None);
    let asked = s.refresh(p);
    s.read_gives(p, &asked, "if: {eth0: {rx: 2}}");
    assert_eq!(s.content_for(c, 7).0, Some(v("{ospf: {cost: 1}, rx: 2}")));
}

#[test]
fn a_late_answer_with_the_tag_of_a_list_is_dropped() {
    let (mut s, p, c) = setup();
    s.get(c, 7, "/if", Some(100));
    let asked = s.refresh(p);
    s.advance(100);
    s.content_for(c, 7);
    s.take(p); // the cancel
    let data = super::load::eth(Some("!ydb!list:name"), "[{name: a}]");
    s.send(p, &answer(Some(&asked.0), asked.1, Some(data)));
    s.none(p);
}

#[test]
fn a_read_tells_a_subscriber_one_change_for_one_leaf() {
    let (mut s, p, c) = with_schema(1000, "if: {eth: [{name: a, stats: {rx: 1, tx: 1}}]}");
    let (w, _) = s.join("watcher");
    s.ask(w, Some(2), watch("running", "/**", false, true, None));
    s.ack_ok(w, 2);
    s.read(c, 7, "/if/eth[name=a]", ALL);
    let asked = s.refresh(p);
    s.read_gives(p, &asked, "if: {eth: [{name: a, stats: {rx: 2, tx: 1}}]}");
    s.content_for(c, 7);
    let at = "/d:if/eth[name=a]/stats/rx".to_owned();
    assert_eq!(drain(&mut s, w).0, [(at, false)]);
}

#[test]
fn a_read_of_one_kind_of_nodes_asks_too() {
    use crate::ipc::op::Nodes;
    for (content, want) in [
        (Nodes::Config, "{port: [{mtu: 2, name: a}]}"),
        (Nodes::State, "{port: [{name: a, rx: 2}]}"),
    ] {
        let (mut s, p, c) = with_schema(1000, "if: {port: [{name: a, mtu: 1, rx: 1}]}");
        s.read(c, 7, "/if", content);
        let asked = s.refresh(p);
        s.read_gives(p, &asked, "if: {port: [{name: a, mtu: 2, rx: 2}]}");
        assert_eq!(s.content_for(c, 7).0, Some(v(want)));
    }
}

#[test]
fn data_that_the_hub_refuses_keeps_the_old_data_and_tells_the_owner() {
    let (mut s, p, c) = with_schema(1000, "if: {port: [{name: a, rx: 1}]}");
    s.read(c, 7, "/if", ALL);
    let asked = s.refresh(p);
    s.read_gives(p, &asked, "if: {port: [{name: a, rx: many}]}");
    assert!(s.loaded(p).0.is_some());
    let (payload, unrefreshed) = s.content_for(c, 7);
    assert_eq!(payload, Some(v("{port: [{name: a, rx: 1}]}")));
    assert_eq!(unrefreshed, ["/d:if".to_owned()]);
    // the paths of the registration stay open
    s.put(c, 8, "running", "/if/port[name=a]/mtu", "7");
    let apply = s.asked_to(p, "apply");
    s.says(p, &apply, Ok(()));
    s.ack_ok(c, 8);
}

#[test]
fn a_read_before_the_first_data_asks_nobody_and_marks_the_path() {
    let (mut s, c) = super::txn::base();
    let (p, _) = s.join("late");
    s.manual_load = true;
    s.ask(p, Some(1), owner_at(&["/sys"], 1000));
    s.ack_ok(p, 1);
    let asked = s.load(p);
    s.read(c, 7, "/sys/mtu", ALL);
    let (payload, unrefreshed) = s.content_for(c, 7);
    assert_eq!(payload, Some(v("1500")));
    assert_eq!(unrefreshed, ["/d:sys/mtu".to_owned()]);
    s.none(p);
    // after the first data, the read asks
    s.answer_with(p, &asked.0, asked.1, "sys: {name: r1, mtu: 1500}");
    assert_eq!(s.loaded(p).0, None);
    s.read(c, 8, "/sys/mtu", ALL);
    s.refresh(p);
}

#[test]
fn data_outside_the_path_of_a_read_is_not_used() {
    let (mut s, p, c) = setup();
    s.write(p, None, "/if", "{eth0: {rx: 1}, eth1: {rx: 1}}");
    s.get(c, 7, "/if/eth0", None);
    let asked = s.refresh(p);
    s.read_gives(p, &asked, "{if: {eth0: {rx: 2}, eth1: {rx: 2}}, other: 1}");
    assert_eq!(s.content_for(c, 7).0, Some(v("rx: 2")));
    assert_eq!(s.now_at(c, "main", "/other"), None);
    assert_eq!(
        s.hub
            .stores
            .get_mut("main")
            .unwrap()
            .get(&["if".into(), "eth1".into()]),
        Some(v("rx: 1"))
    );
}

#[test]
fn a_read_above_a_pattern_takes_only_the_nodes_of_the_pattern() {
    let mut s = Sim::new();
    let (p, _) = s.join("stats");
    s.own_refresh(p, "/if/*/stats", 0, 1000);
    s.write(p, None, "/if/eth0/stats", "rx: 1");
    let (c, _) = s.join("reader");
    s.get(c, 7, "/", None);
    let asked = s.refresh(p);
    assert_eq!(asked.2, "/if");
    s.read_gives(p, &asked, "if: {eth1: {stats: {rx: 2}, mtu: 9}}");
    assert_eq!(
        s.content_for(c, 7).0,
        Some(v("if: {eth0: {}, eth1: {stats: {rx: 2}}}"))
    );
}

#[test]
fn a_read_leaves_the_data_of_an_owner_below() {
    let (mut s, p, c) = setup();
    let (q, _) = s.join("below");
    s.add_owner(q, 1, "/if/eth0/ospf", 0, OnLost::Stale);
    s.ack_owner(q, 1);
    s.write(q, None, "/if/eth0/ospf", "cost: 1");
    // an owner above has the node too: it gets the write as a fact
    s.agree();
    s.get(c, 7, "/if/eth0", None);
    let asked = s.refresh(p);
    s.read_gives(p, &asked, "if: {eth0: {rx: 2, ospf: {cost: 9}}}");
    assert_eq!(s.content_for(c, 7).0, Some(v("{ospf: {cost: 1}, rx: 2}")));
}

#[test]
fn a_read_without_a_schema_and_without_data_removes_the_path() {
    let (mut s, p, c) = setup();
    s.write(p, None, "/if/eth0", "rx: 1");
    s.get(c, 7, "/if/eth0", None);
    let asked = s.refresh(p);
    s.send(p, &answer(Some(&asked.0), asked.1, None));
    let (payload, unrefreshed) = s.content_for(c, 7);
    assert_eq!((payload, unrefreshed), (None, vec![]));
}

#[test]
fn a_read_leaves_the_configuration_of_another_owner_below() {
    let (mut s, p, c) = with_schema(1000, "if: {port: [{name: a, mtu: 1}]}");
    let (q, _) = s.join("portd");
    s.manual_load = true;
    s.ask(
        q,
        Some(1),
        super::txn::owner(7, "running", "/if/port[name=b]", &[]),
    );
    s.ack_ok(q, 1);
    let asked = s.load(q);
    s.answer_with(q, &asked.0, asked.1, "if: {port: [{name: b, mtu: 5}]}");
    assert_eq!(s.loaded(q), (None, vec![]));
    let told = s.asked_to(p, "apply");
    s.says(p, &told, Ok(()));
    // the answer does not have the entry of the other owner, then it has another value
    for (id, given) in [
        (7, "{name: a, mtu: 2}"),
        (8, "{name: a, mtu: 2}, {name: b, mtu: 6}"),
    ] {
        s.read(c, id, "/if", ALL);
        let asked = s.refresh(p);
        s.read_gives(p, &asked, &format!("if: {{port: [{given}]}}"));
        let want = v("{port: [{mtu: 2, name: a}, {mtu: 5, name: b}]}");
        assert_eq!(s.content_for(c, id), (Some(want), vec![]));
        s.none(q);
        s.advance(1100);
    }
}

#[test]
fn a_read_after_a_change_that_failed_asks_the_owner_again() {
    let (mut s, p, c) = with_schema(60_000, "if: {port: [{name: a, mtu: 1}]}");
    let (r, _) = s.join("other");
    s.read(r, 6, "/if", ALL);
    let early = s.refresh(p);
    s.put(c, 7, "running", "/if/port[name=a]/mtu", "2");
    let apply = s.asked_to(p, "apply");
    s.read_gives(p, &early, "if: {port: [{name: a, mtu: 2}]}");
    assert_eq!(s.content_for(r, 6).1, ["/d:if"]);
    s.says(p, &apply, Err((Code::Denied, "no")));
    s.take(c);
    // the hub did not use the answer, so the interval did not start
    s.read(r, 8, "/if", ALL);
    let asked = s.refresh(p);
    s.read_gives(p, &asked, "if: {port: [{name: a, mtu: 1, rx: 3}]}");
    let want = v("{port: [{mtu: 1, name: a, rx: 3}]}");
    assert_eq!(s.content_for(r, 8), (Some(want), vec![]));
}

#[test]
fn an_answer_from_before_a_change_does_not_take_the_change_back() {
    let (mut s, p, c) = with_schema(60_000, "if: {port: [{name: a, mtu: 1}]}");
    let (r, _) = s.join("other");
    s.read(r, 6, "/if", ALL);
    let early = s.refresh(p);
    // the change starts and ends while the owner makes its answer
    s.put(c, 7, "running", "/if/port[name=a]/mtu", "2");
    let apply = s.asked_to(p, "apply");
    s.says(p, &apply, Ok(()));
    s.ack_ok(c, 7);
    s.read_gives(p, &early, "if: {port: [{name: a, mtu: 1}]}");
    let want = v("{port: [{mtu: 2, name: a}]}");
    assert_eq!(s.content_for(r, 6), (Some(want), vec!["/d:if".to_owned()]));
    s.read(r, 8, "/if", ALL);
    s.refresh(p);
}
