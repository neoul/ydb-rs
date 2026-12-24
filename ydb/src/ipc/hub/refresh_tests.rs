//! A `get` that asks the owner for fresh data first (docs/pull-read-design.md).

use super::*;

/// A refresh that the hub sent: (from, id, path, timeout_ms).
type Asked = (String, u64, String, u64);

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
        };
        self.ask(c, Some(id), op);
    }

    /// The next message, which must be a refresh.
    #[track_caller]
    fn refresh(&mut self, c: u64) -> Asked {
        match self.take(c) {
            Message::Request {
                id: Some(id),
                from: Some(from),
                op:
                    Operation::Refresh {
                        reg: _,
                        datastore,
                        path,
                        timeout_ms,
                    },
            } => {
                assert_eq!(datastore, "main");
                (from, id, path, timeout_ms)
            }
            other => panic!("expected a refresh, got {other:?}"),
        }
    }

    fn refreshed(&mut self, c: u64, asked: &Asked) {
        self.answer_with(c, &asked.0, asked.1, "");
    }

    /// The next message, which must be the content for `get` `id`: (payload, unrefreshed).
    #[track_caller]
    fn content_for(&mut self, c: u64, id: u64) -> (Option<Value>, Vec<String>) {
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

/// A provider of `/if` with `refresh_ms` 1000, and a consumer.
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
fn a_get_asks_the_owner_and_answers_after_its_edit() {
    let (mut s, p, c) = setup();
    s.get(c, 7, "/if/eth0", None);
    let asked = s.refresh(p);
    assert_eq!(asked.2, "/if/eth0");
    assert_eq!(asked.3, 5_000);
    s.none(c);
    s.write(p, None, "/if/eth0", "rx: 5");
    s.refreshed(p, &asked);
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
    s.write(p, None, "/if/eth0", "rx: 2");
    s.refreshed(p, &asked);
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
            handles: vec![Handle::Refresh],
            priority: 0,
            on_lost: vec![],
            refresh_ms: Some(1000),
            group: None,
            initial: true,
            tags: true,
            schema: None,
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
fn a_peer_cannot_send_a_refresh_to_the_hub() {
    let (mut s, _p, c) = setup();
    let op = Operation::Refresh {
        reg: None,
        datastore: "main".into(),
        path: "/if".into(),
        timeout_ms: 100,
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
