use super::*;
use crate::ipc::message::Ack;
use crate::ipc::session::{Datastore, Hello, Range};
use crate::ipc::wire::parse;
use std::collections::VecDeque;

struct Sim {
    hub: Hub,
    now: Instant,
    inbox: HashMap<u64, VecDeque<Message>>,
    closed: Vec<u64>,
    next: u64,
}

fn v(s: &str) -> Value {
    parse(s, &Limits::default()).unwrap()
}

impl Sim {
    fn new() -> Sim {
        Sim::with(HubConfig {
            datastores: vec![Datastore {
                name: "main".into(),
                write_mode: "provider".into(),
                schema: None,
            }],
            ..HubConfig::default()
        })
    }

    fn with(cfg: HubConfig) -> Sim {
        Sim {
            hub: Hub::new(cfg).unwrap(),
            now: Instant::now(),
            inbox: HashMap::new(),
            closed: vec![],
            next: 1,
        }
    }

    fn absorb(&mut self, outs: Vec<Out>) {
        for o in outs {
            match o {
                Out::Send(c, b) => {
                    let text = std::str::from_utf8(&b).unwrap();
                    let m = Message::from_text(text, &Limits::default())
                        .unwrap_or_else(|e| panic!("hub sent {text:?}: {}", e.message));
                    self.inbox.entry(c).or_default().push_back(m);
                }
                Out::Close(c) => self.closed.push(c),
            }
        }
    }

    fn open(&mut self) -> u64 {
        let c = self.next;
        self.next += 1;
        let r = Remote {
            transport: "unix",
            address: "unix".into(),
            credentials: None,
        };
        self.hub.connected(c, r, self.now);
        c
    }

    fn send_raw(&mut self, c: u64, bytes: &[u8]) {
        let outs = self.hub.message(c, bytes, self.now);
        self.absorb(outs);
    }

    fn send(&mut self, c: u64, m: &Message) {
        let b = m.to_bytes();
        self.send_raw(c, &b);
    }

    fn say(&mut self, c: u64, text: &str) {
        self.send_raw(c, text.as_bytes());
    }

    /// A peer that has said hello; returns the connection and the peer id.
    fn join(&mut self, name: &str, roles: &[Role]) -> (u64, String) {
        let c = self.open();
        let h = Hello {
            proto: Range { min: 1, max: 1 },
            name: name.into(),
            roles: roles.to_vec(),
            codecs: vec!["yaml".into()],
            lease_ms: Some(2_000),
            max_frame: 1 << 20,
            features: vec![],
        };
        self.send(c, &Message::Session(Session::Hello(h)));
        match self.take(c) {
            Message::Session(Session::Welcome(w)) => (c, w.peer_id),
            other => panic!("{other:?}"),
        }
    }

    fn provider(&mut self, name: &str) -> (u64, String) {
        self.join(name, &[Role::Provider])
    }

    fn consumer(&mut self, name: &str) -> (u64, String) {
        self.join(name, &[Role::Consumer])
    }

    fn take(&mut self, c: u64) -> Message {
        self.inbox
            .get_mut(&c)
            .and_then(|q| q.pop_front())
            .unwrap_or_else(|| panic!("nothing for connection {c}"))
    }

    fn none(&mut self, c: u64) {
        let left = self.inbox.get(&c).map(|q| q.len()).unwrap_or(0);
        assert_eq!(left, 0, "unexpected: {:?}", self.inbox.get(&c));
    }

    fn advance(&mut self, ms: u64) -> Vec<Out> {
        self.now += Duration::from_millis(ms);
        let outs = self.hub.tick(self.now);
        let copy: Vec<Out> = outs
            .iter()
            .map(|o| match o {
                Out::Send(c, b) => Out::Send(*c, b.clone()),
                Out::Close(c) => Out::Close(*c),
            })
            .collect();
        self.absorb(outs);
        copy
    }

    fn closed_conn(&mut self, c: u64) {
        let outs = self.hub.closed(c, self.now);
        self.absorb(outs);
    }

    fn ack_ok(&mut self, c: u64, id: u64) {
        match self.take(c) {
            Message::Ack(Reply {
                id: i,
                result: Ok(_),
                ..
            }) => assert_eq!(i, id),
            other => panic!("expected ack ok, got {other:?}"),
        }
    }

    fn ack_err(&mut self, c: u64, id: u64) -> Code {
        match self.take(c) {
            Message::Ack(Reply {
                id: i,
                result: Err((code, _)),
                ..
            }) => {
                assert_eq!(i, id);
                code
            }
            other => panic!("expected ack error, got {other:?}"),
        }
    }

    fn claim(&mut self, c: u64, id: u64, path: &str, prio: i64, on_lost: OnLost) {
        self.send(
            c,
            &Message::Claim {
                id: Some(id),
                datastore: "main".into(),
                path: path.into(),
                priority: prio,
                on_lost,
            },
        );
    }

    fn write(&mut self, c: u64, id: Option<u64>, path: &str, yaml: &str) {
        self.send(
            c,
            &Message::State {
                id,
                ack: Ack::Back2Back,
                datastore: "main".into(),
                path: path.into(),
                op: Op::Merge,
                payload: Some(v(yaml)),
                sub: None,
                ignore: false,
            },
        );
    }

    fn subscribe(&mut self, c: u64, id: u64, pat: &str) {
        self.send(
            c,
            &Message::Subscribe {
                id,
                datastore: "main".into(),
                path: pat.into(),
                initial: true,
            },
        );
    }

    fn request(&mut self, c: u64, id: u64, path: &str, timeout: Option<u64>) {
        self.send(
            c,
            &Message::Request {
                id,
                from: Some("forged.0000".into()),
                datastore: "main".into(),
                path: path.into(),
                timeout_ms: timeout,
                payload: Some(v("action: reset")),
            },
        );
    }
}

fn response_code(m: Message) -> (u64, Code) {
    match m {
        Message::Response {
            reply:
                Reply {
                    id,
                    result: Err((c, _)),
                    ..
                },
            ..
        } => (id, c),
        other => panic!("expected an error response, got {other:?}"),
    }
}

#[test]
fn a_hub_needs_provider_datastores_with_distinct_names() {
    let inst = |n: &str, k: &str| Datastore {
        name: n.into(),
        write_mode: k.into(),
        schema: None,
    };
    let with_schema = Datastore {
        name: "a".into(),
        write_mode: "provider".into(),
        schema: Some("device".into()),
    };
    let cfg = |i| HubConfig {
        datastores: i,
        ..HubConfig::default()
    };
    assert!(Hub::new(cfg(vec![inst("a", "provider"), inst("b", "provider")])).is_ok());
    assert!(Hub::new(cfg(vec![])).is_ok());
    assert!(Hub::new(cfg(vec![inst("a", "session")])).is_err());
    assert!(Hub::new(cfg(vec![with_schema])).is_err());
    assert!(Hub::new(cfg(vec![inst("a", "provider"), inst("a", "provider")])).is_err());
}

#[test]
fn hello_gets_welcome_and_the_peer_is_listed() {
    let mut s = Sim::new();
    let (c, id) = s.provider("fan");
    assert!(id.starts_with("fan."));
    assert_eq!(s.hub.peers().len(), 1);
    assert_eq!(s.hub.peer_id_of(c).as_deref(), Some(id.as_str()));
    assert_eq!(s.hub.frame_limit(c), 1 << 20);
}

#[test]
fn a_first_message_that_is_not_hello_is_refused_and_the_connection_closed() {
    let mut s = Sim::new();
    let c = s.open();
    assert_eq!(s.hub.frame_limit(c), HANDSHAKE_MAX_FRAME);
    s.send(c, &Message::Session(Session::Ping { mid: None }));
    assert!(
        matches!(s.take(c), Message::Session(Session::Error(e)) if e.code == ErrorCode::BadHello)
    );
    assert_eq!(s.closed, [c]);
    assert_eq!(s.hub.peers().len(), 0);
    // the connection is forgotten: nothing more is accepted from it
    s.send(c, &Message::Session(Session::Ping { mid: None }));
    s.none(c);
}

#[test]
fn a_connection_that_never_says_hello_is_closed() {
    let mut s = Sim::new();
    let c = s.open();
    assert!(s.advance(4_000).is_empty());
    let outs = s.advance(1_001);
    assert!(outs.iter().any(|o| matches!(o, Out::Close(x) if *x == c)));
    assert!(matches!(s.take(c), Message::Session(Session::Error(_))));
}

#[test]
fn bad_and_unknown_messages_get_an_error_and_the_connection_stays() {
    let mut s = Sim::new();
    let (c, _) = s.provider("fan");
    s.say(c, "type: dance\n");
    assert!(
        matches!(s.take(c), Message::Session(Session::Error(e)) if e.code == ErrorCode::UnknownType)
    );
    s.say(c, "[not a map");
    assert!(
        matches!(s.take(c), Message::Session(Session::Error(e)) if e.code == ErrorCode::BadRequest)
    );
    s.send_raw(c, &[0xff, 0xfe]);
    assert!(matches!(s.take(c), Message::Session(Session::Error(_))));
    s.say(c, "type: hello\n");
    assert!(matches!(s.take(c), Message::Session(Session::Error(_))));
    s.say(c, "type: synced\nsub: 1\n");
    assert!(matches!(s.take(c), Message::Session(Session::Error(_))));
    assert!(s.closed.is_empty());
    // and it still works
    s.claim(c, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(c, 1);
}

#[test]
fn a_silent_peer_is_dropped_after_its_lease_and_an_idle_one_is_pinged() {
    let mut s = Sim::with(HubConfig {
        heartbeat_ms: 500,
        ..HubConfig::default()
    });
    let (c, _) = s.provider("fan");
    s.advance(499);
    s.none(c);
    s.advance(2);
    assert!(
        matches!(s.take(c), Message::Session(Session::Ping { .. })),
        "heartbeat_ms is 500"
    );
    // any message from the peer renews the lease (2000 ms)
    s.advance(1_400);
    s.send(c, &Message::Session(Session::Ping { mid: None }));
    s.advance(1_900);
    assert!(s.closed.is_empty());
    s.advance(200);
    assert_eq!(s.closed, [c], "more than 2000 ms of silence");
    assert_eq!(s.hub.peers().len(), 0);
}

#[test]
fn only_providers_may_claim_and_paths_must_be_valid() {
    let mut s = Sim::new();
    let (c, _) = s.consumer("ui");
    s.claim(c, 1, "/a", 0, OnLost::Stale);
    assert_eq!(s.ack_err(c, 1), Code::Denied);
    let (p, _) = s.provider("fan");
    s.claim(p, 1, "a/b", 0, OnLost::Stale);
    assert_eq!(s.ack_err(p, 1), Code::BadRequest);
    s.claim(p, 2, "/a/*", 0, OnLost::Stale);
    assert_eq!(s.ack_err(p, 2), Code::BadRequest);
    s.send(
        p,
        &Message::Claim {
            id: Some(3),
            datastore: "nope".into(),
            path: "/a".into(),
            priority: 0,
            on_lost: OnLost::Stale,
        },
    );
    assert_eq!(s.ack_err(p, 3), Code::BadRequest);
    s.claim(p, 4, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 4);
    assert_eq!(s.hub.claim_count(), 1);
}

#[test]
fn only_the_owner_may_write_and_a_refused_write_changes_nothing() {
    let mut s = Sim::new();
    let (p1, _) = s.provider("p1");
    let (p2, _) = s.provider("p2");
    let (ui, _) = s.consumer("ui");
    s.write(p1, Some(1), "/fan", "speed: 1");
    assert_eq!(s.ack_err(p1, 1), Code::NotOwner, "nobody claimed it");
    s.claim(p1, 2, "/fan", 0, OnLost::Stale);
    s.ack_ok(p1, 2);
    s.write(p2, Some(1), "/fan", "speed: 99");
    assert_eq!(s.ack_err(p2, 1), Code::NotOwner);
    s.write(ui, Some(1), "/fan", "speed: 99");
    assert_eq!(s.ack_err(ui, 1), Code::NotOwner);
    s.write(p1, Some(3), "/fan", "speed: 5");
    s.ack_ok(p1, 3);
    s.subscribe(ui, 1, "/fan/**");
    s.ack_ok(ui, 1);
    match s.take(ui) {
        Message::State {
            payload: Some(p),
            path,
            sub: Some(1),
            ..
        } => {
            assert_eq!(path, "/fan");
            assert_eq!(p.get("speed").unwrap().as_str(), Some("5"));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(s.take(ui), Message::Synced { sub: 1 }));
}

#[test]
fn a_write_by_a_non_owner_can_be_ignored_instead_of_refused() {
    let mut s = Sim::new();
    let (p1, _) = s.provider("p1");
    let (p2, _) = s.provider("p2");
    s.claim(p1, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p1, 1);
    s.send(
        p2,
        &Message::State {
            id: Some(1),
            ack: Ack::Back2Back,
            datastore: "main".into(),
            path: "/fan".into(),
            op: Op::Merge,
            payload: Some(v("speed: 9")),
            sub: None,
            ignore: true,
        },
    );
    s.ack_ok(p2, 1);
    let (ui, _) = s.consumer("ui");
    s.subscribe(ui, 1, "/**");
    s.ack_ok(ui, 1);
    assert!(
        matches!(s.take(ui), Message::Synced { .. }),
        "nothing was stored"
    );
}

#[test]
fn a_write_needs_a_payload_and_a_valid_path_and_datastore() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    s.claim(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.send(
        p,
        &Message::State {
            id: Some(2),
            ack: Ack::Back2Back,
            datastore: "main".into(),
            path: "/a".into(),
            op: Op::Merge,
            payload: None,
            sub: None,
            ignore: false,
        },
    );
    assert_eq!(s.ack_err(p, 2), Code::BadRequest);
    s.write(p, Some(3), "a", "x: 1");
    assert_eq!(s.ack_err(p, 3), Code::BadRequest);
    s.send(
        p,
        &Message::State {
            id: Some(4),
            ack: Ack::Back2Back,
            datastore: "zzz".into(),
            path: "/a".into(),
            op: Op::Merge,
            payload: Some(v("x: 1")),
            sub: None,
            ignore: false,
        },
    );
    assert_eq!(s.ack_err(p, 4), Code::BadRequest);
    // no id: nothing comes back, even for an error
    s.write(p, None, "/a/*", "x: 1");
    s.none(p);
}

#[test]
fn subscribers_get_the_content_then_synced_then_changes_and_deletes() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.claim(p, 1, "/sys", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, None, "/sys/fan", "speed: 10");
    s.subscribe(ui, 7, "/sys/**");
    s.ack_ok(ui, 7);
    assert!(matches!(s.take(ui), Message::State { sub: Some(7), .. }));
    assert!(matches!(s.take(ui), Message::Synced { sub: 7 }));
    s.write(p, None, "/sys/fan", "speed: 20");
    match s.take(ui) {
        Message::State {
            sub: Some(7),
            path,
            payload: Some(pl),
            op: Op::Merge,
            ..
        } => {
            assert_eq!(path, "/sys/fan");
            assert_eq!(pl.get("speed").unwrap().as_str(), Some("20"));
        }
        other => panic!("{other:?}"),
    }
    s.send(
        p,
        &Message::State {
            id: Some(5),
            ack: Ack::Back2Back,
            datastore: "main".into(),
            path: "/sys/fan".into(),
            op: Op::Delete,
            payload: None,
            sub: None,
            ignore: false,
        },
    );
    s.ack_ok(p, 5);
    assert!(matches!(
        s.take(ui),
        Message::State {
            op: Op::Delete,
            sub: Some(7),
            ..
        }
    ));
    // a change outside the pattern is not sent; unsubscribe stops everything
    s.claim(p, 2, "/other", 0, OnLost::Stale);
    s.ack_ok(p, 2);
    s.write(p, None, "/other/x", "1");
    s.none(ui);
    s.send(
        ui,
        &Message::Unsubscribe {
            id: Some(8),
            sub: 7,
        },
    );
    s.ack_ok(ui, 8);
    s.write(p, None, "/sys/fan", "speed: 30");
    s.none(ui);
    s.send(
        ui,
        &Message::Unsubscribe {
            id: Some(9),
            sub: 7,
        },
    );
    assert_eq!(s.ack_err(ui, 9), Code::BadRequest);
}

#[test]
fn a_subscription_can_skip_the_initial_content_and_ids_and_patterns_are_checked() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.claim(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, None, "/a/x", "1");
    s.send(
        ui,
        &Message::Subscribe {
            id: 1,
            datastore: "main".into(),
            path: "/a/**".into(),
            initial: false,
        },
    );
    s.ack_ok(ui, 1);
    assert!(matches!(s.take(ui), Message::Synced { sub: 1 }));
    s.none(ui);
    s.subscribe(ui, 1, "/b");
    assert_eq!(s.ack_err(ui, 1), Code::BadRequest, "id in use");
    s.subscribe(ui, 2, "b");
    assert_eq!(s.ack_err(ui, 2), Code::BadRequest);
    s.send(
        ui,
        &Message::Subscribe {
            id: 3,
            datastore: "zzz".into(),
            path: "/b".into(),
            initial: true,
        },
    );
    assert_eq!(s.ack_err(ui, 3), Code::BadRequest);
}

fn get(s: &mut Sim, c: u64, id: u64, datastore: &str, path: &str) {
    s.send(
        c,
        &Message::Get {
            id,
            datastore: datastore.into(),
            path: path.into(),
        },
    );
}

fn content(s: &mut Sim, c: u64) -> (Option<Value>, Vec<String>) {
    match s.take(c) {
        Message::Response {
            reply: Reply { result: Ok(p), .. },
            stale,
            ..
        } => (p, stale),
        other => panic!("expected a response, got {other:?}"),
    }
}

#[test]
fn get_reads_what_the_hub_holds_once_and_any_peer_may_ask() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.claim(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, Some(2), "/a", "x: 1");
    s.ack_ok(p, 2);
    get(&mut s, ui, 1, "main", "/a");
    assert_eq!(content(&mut s, ui), (Some(v("x: \"1\"")), vec![]));
    get(&mut s, ui, 2, "main", "/nothing");
    assert_eq!(content(&mut s, ui), (None, vec![]));
    // no subscription is left behind
    s.write(p, Some(3), "/a", "x: 2");
    s.ack_ok(p, 3);
    s.none(ui);
}

#[test]
fn get_of_an_unknown_datastore_or_a_bad_path_is_refused() {
    let mut s = Sim::new();
    let (ui, _) = s.consumer("ui");
    for (id, ds, path) in [(1, "zzz", "/a"), (2, "main", "a"), (3, "main", "/a/*")] {
        get(&mut s, ui, id, ds, path);
        match s.take(ui) {
            Message::Response {
                reply:
                    Reply {
                        id: i,
                        result: Err((Code::BadRequest, _)),
                        ..
                    },
                ..
            } => assert_eq!(i, id),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn an_answer_larger_than_the_frame_limit_is_an_error() {
    let mut s = Sim::with(HubConfig {
        datastores: vec![Datastore {
            name: "main".into(),
            write_mode: "provider".into(),
            schema: None,
        }],
        max_frame: 200,
        ..HubConfig::default()
    });
    let (p, _) = s.provider("p");
    s.claim(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    for i in 0..20 {
        s.write(p, None, "/a", &format!("key{i}: value-{i}"));
    }
    get(&mut s, p, 9, "main", "/a");
    assert!(matches!(
        s.take(p),
        Message::Response {
            reply: Reply {
                result: Err((Code::BadRequest, _)),
                ..
            },
            ..
        }
    ));
    get(&mut s, p, 10, "main", "/a/key1");
    assert!(content(&mut s, p).0.is_some(), "a small part still fits");
}

#[test]
fn get_and_a_new_subscription_say_which_data_is_stale() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.claim(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, Some(2), "/a", "x: 1");
    s.ack_ok(p, 2);
    s.closed_conn(p);
    // the path itself, a path below it and a path above it
    for (id, path) in [(1, "/a"), (2, "/a/x"), (3, "/")] {
        get(&mut s, ui, id, "main", path);
        assert_eq!(content(&mut s, ui).1, ["/a"], "{path}");
    }
    get(&mut s, ui, 4, "main", "/other");
    assert!(content(&mut s, ui).1.is_empty());

    // a subscription gets the content, then `stale`, then `synced`
    s.subscribe(ui, 5, "/**");
    s.ack_ok(ui, 5);
    assert!(matches!(s.take(ui), Message::State { .. }));
    assert!(matches!(s.take(ui), Message::Stale { path, sub: 5, .. } if path == "/a"));
    assert!(matches!(s.take(ui), Message::Synced { sub: 5 }));
    s.none(ui);
}

#[test]
fn stale_is_not_sent_without_initial_content_or_outside_the_pattern_or_after_a_write() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.claim(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, Some(2), "/a", "x: 1");
    s.ack_ok(p, 2);
    s.closed_conn(p);
    s.send(
        ui,
        &Message::Subscribe {
            id: 1,
            datastore: "main".into(),
            path: "/**".into(),
            initial: false,
        },
    );
    s.ack_ok(ui, 1);
    assert!(matches!(s.take(ui), Message::Synced { sub: 1 }));
    s.subscribe(ui, 2, "/b/**");
    s.ack_ok(ui, 2);
    assert!(matches!(s.take(ui), Message::Synced { sub: 2 }));
    s.none(ui);
    // a new owner writes: the data is current again
    let (q, _) = s.provider("q");
    s.claim(q, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(q, 1);
    s.write(q, Some(2), "/a", "x: 2");
    s.ack_ok(q, 2);
    while s.inbox.get(&ui).is_some_and(|i| !i.is_empty()) {
        s.take(ui);
    }
    get(&mut s, ui, 3, "main", "/a");
    assert_eq!(content(&mut s, ui).1, Vec::<String>::new());
}

#[test]
fn events_reach_subscribers_but_are_not_stored() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    let (other, _) = s.provider("o");
    s.claim(p, 1, "/ev", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.subscribe(ui, 1, "/ev/*");
    s.ack_ok(ui, 1);
    assert!(matches!(s.take(ui), Message::Synced { .. }));
    s.send(
        p,
        &Message::Event {
            id: Some(2),
            datastore: "main".into(),
            path: "/ev/link".into(),
            payload: Some(v("up")),
            sub: None,
        },
    );
    s.ack_ok(p, 2);
    assert!(matches!(s.take(ui), Message::Event { sub: Some(1), .. }));
    s.send(
        other,
        &Message::Event {
            id: Some(2),
            datastore: "main".into(),
            path: "/ev/link".into(),
            payload: None,
            sub: None,
        },
    );
    assert_eq!(s.ack_err(other, 2), Code::NotOwner);
    s.none(ui);
    // a later subscriber does not see the event
    let (late, _) = s.consumer("late");
    s.subscribe(late, 1, "/ev/**");
    s.ack_ok(late, 1);
    assert!(matches!(s.take(late), Message::Synced { .. }));
}

#[test]
fn a_higher_priority_takes_the_path_over_and_the_old_owner_is_refused() {
    let mut s = Sim::new();
    let (p1, _) = s.provider("p1");
    let (p2, _) = s.provider("p2");
    s.claim(p1, 1, "/a", 1, OnLost::Stale);
    s.ack_ok(p1, 1);
    s.claim(p2, 1, "/a", 1, OnLost::Stale);
    s.ack_ok(p2, 1);
    s.write(p2, Some(2), "/a", "x: 1");
    assert_eq!(
        s.ack_err(p2, 2),
        Code::NotOwner,
        "equal priority: the first keeps it"
    );
    s.claim(p2, 3, "/a", 5, OnLost::Stale);
    s.ack_ok(p2, 3);
    s.write(p2, Some(4), "/a", "x: 1");
    s.ack_ok(p2, 4);
    s.write(p1, Some(2), "/a", "x: 2");
    assert_eq!(s.ack_err(p1, 2), Code::NotOwner);
}

#[test]
fn a_write_over_the_data_of_another_provider_is_refused() {
    let mut s = Sim::new();
    let (p1, _) = s.provider("p1");
    let (p2, _) = s.provider("p2");
    s.claim(p1, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p1, 1);
    s.claim(p2, 1, "/a/b", 0, OnLost::Stale);
    s.ack_ok(p2, 1);
    s.write(p1, Some(2), "/a", "b: {c: 1}");
    assert_eq!(s.ack_err(p1, 2), Code::NotOwner);
    s.write(p1, Some(3), "/a/x", "1");
    s.ack_ok(p1, 3);
}

#[test]
fn a_lost_provider_leaves_its_data_stale_and_subscribers_are_told() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.claim(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, None, "/a/x", "1");
    s.subscribe(ui, 1, "/**");
    s.ack_ok(ui, 1);
    s.take(ui);
    s.take(ui);
    s.closed_conn(p);
    assert!(matches!(s.take(ui), Message::Stale { path, sub: 1, .. } if path == "/a"));
    assert_eq!(s.hub.claim_count(), 0);
    assert_eq!(s.hub.peers().len(), 1);
    // the data is still there for a new subscriber
    let (late, _) = s.consumer("late");
    s.subscribe(late, 1, "/a/x");
    s.ack_ok(late, 1);
    assert!(matches!(s.take(late), Message::State { .. }));
}

#[test]
fn on_lost_remove_deletes_the_data_but_not_what_another_provider_owns_below() {
    let mut s = Sim::new();
    let (p1, _) = s.provider("p1");
    let (p2, _) = s.provider("p2");
    let (ui, _) = s.consumer("ui");
    s.claim(p1, 1, "/a", 0, OnLost::Remove);
    s.ack_ok(p1, 1);
    s.write(p1, None, "/a/mine", "1");
    s.claim(p2, 1, "/a/deep", 0, OnLost::Keep);
    s.ack_ok(p2, 1);
    s.write(p2, None, "/a/deep", "v: 2");
    s.subscribe(ui, 1, "/a/**");
    s.ack_ok(ui, 1);
    s.take(ui);
    s.take(ui);
    s.closed_conn(p1);
    assert!(matches!(s.take(ui), Message::State { op: Op::Delete, path, .. } if path == "/a"));
    match s.take(ui) {
        Message::State {
            op: Op::Merge,
            path,
            payload: Some(pl),
            ..
        } => {
            assert_eq!(path, "/a/deep");
            assert_eq!(pl.get("v").unwrap().as_str(), Some("2"));
        }
        other => panic!("{other:?}"),
    }
    // on_lost keep, and a takeover, leave the data alone
    s.closed_conn(p2);
    s.none(ui);
    let (q1, _) = s.provider("q1");
    let (q2, _) = s.provider("q2");
    s.claim(q1, 1, "/k", 0, OnLost::Remove);
    s.ack_ok(q1, 1);
    s.claim(q2, 1, "/k", 0, OnLost::Remove);
    s.ack_ok(q2, 1);
    let (u2, _) = s.consumer("u2");
    s.subscribe(u2, 1, "/k/**");
    s.ack_ok(u2, 1);
    s.take(u2);
    s.write(q1, None, "/k/x", "1");
    assert!(matches!(s.take(u2), Message::State { .. }));
    s.closed_conn(q1);
    s.none(u2);
}

#[test]
fn unclaiming_releases_like_losing_the_peer() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.claim(p, 1, "/a", 0, OnLost::Remove);
    s.ack_ok(p, 1);
    s.write(p, None, "/a/x", "1");
    s.subscribe(ui, 1, "/**");
    s.ack_ok(ui, 1);
    s.take(ui);
    s.take(ui);
    s.send(
        p,
        &Message::Unclaim {
            id: Some(2),
            datastore: "main".into(),
            path: "/a".into(),
        },
    );
    s.ack_ok(p, 2);
    assert!(matches!(s.take(ui), Message::State { op: Op::Delete, .. }));
    s.send(
        p,
        &Message::Unclaim {
            id: Some(3),
            datastore: "main".into(),
            path: "/a".into(),
        },
    );
    assert_eq!(s.ack_err(p, 3), Code::BadRequest, "not claimed any more");
}

#[test]
fn a_request_goes_to_the_owner_and_the_response_comes_back() {
    let mut s = Sim::new();
    let (p, pid) = s.provider("p");
    let (ui, uid) = s.consumer("ui");
    s.claim(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.request(ui, 7, "/fan/reset", None);
    match s.take(p) {
        Message::Request {
            id: 7,
            from: Some(f),
            timeout_ms: Some(5000),
            payload: Some(_),
            ..
        } => {
            assert_eq!(f, uid, "`from` is set by the hub, a forged one is ignored");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(s.hub.pending_requests(), 1);
    s.send(
        p,
        &Message::Response {
            stale: Vec::new(),
            to: Some(uid.clone()),
            reply: Reply {
                id: 7,
                response: true,
                result: Ok(Some(v("state: reset"))),
            },
        },
    );
    match s.take(ui) {
        Message::Response {
            stale: _,
            to: None,
            reply:
                Reply {
                    id: 7,
                    result: Ok(Some(pl)),
                    ..
                },
        } => {
            assert_eq!(pl.get("state").unwrap().as_str(), Some("reset"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(s.hub.pending_requests(), 0);
    let _ = pid;
}

#[test]
fn requests_that_cannot_be_forwarded_get_an_error_response() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.request(ui, 1, "/nobody", None);
    assert_eq!(response_code(s.take(ui)), (1, Code::NoOwner));
    s.claim(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    for (id, t) in [(2, Some(0)), (3, Some(60_001))] {
        s.request(ui, id, "/fan", t);
        assert_eq!(response_code(s.take(ui)), (id, Code::BadRequest));
    }
    s.request(ui, 4, "fan", None);
    assert_eq!(response_code(s.take(ui)), (4, Code::BadRequest));
    s.send(
        ui,
        &Message::Request {
            id: 5,
            from: None,
            datastore: "zzz".into(),
            path: "/fan".into(),
            timeout_ms: None,
            payload: None,
        },
    );
    assert_eq!(response_code(s.take(ui)), (5, Code::BadRequest));
    s.request(ui, 6, "/fan", Some(60_000));
    assert!(matches!(s.take(p), Message::Request { .. }));
    s.request(ui, 6, "/fan", None);
    assert_eq!(
        response_code(s.take(ui)),
        (6, Code::BadRequest),
        "id already pending"
    );
    s.none(p);
}

#[test]
fn a_peer_with_too_many_pending_requests_gets_busy() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.claim(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    for i in 1..=requests::MAX_PENDING as u64 {
        s.request(ui, i, "/fan", None);
    }
    if let Some(q) = s.inbox.get_mut(&ui) {
        q.clear();
    }
    s.request(ui, 99_999, "/fan", None);
    assert_eq!(response_code(s.take(ui)), (99_999, Code::Busy));
    assert_eq!(s.hub.pending_requests(), requests::MAX_PENDING);
}

#[test]
fn a_response_from_anyone_but_the_owner_is_dropped() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (evil, _) = s.provider("evil");
    let (ui, uid) = s.consumer("ui");
    s.claim(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.request(ui, 7, "/fan", None);
    s.take(p);
    let forged = Message::Response {
        stale: Vec::new(),
        to: Some(uid.clone()),
        reply: Reply {
            id: 7,
            response: true,
            result: Ok(None),
        },
    };
    s.send(evil, &forged);
    s.none(ui);
    assert_eq!(
        s.hub.pending_requests(),
        1,
        "the request is still waiting for its owner"
    );
    // a response with no matching request, or without `to`, is dropped too
    s.send(
        p,
        &Message::Response {
            stale: Vec::new(),
            to: Some(uid.clone()),
            reply: Reply {
                id: 8,
                response: true,
                result: Ok(None),
            },
        },
    );
    s.send(
        p,
        &Message::Response {
            stale: Vec::new(),
            to: None,
            reply: Reply {
                id: 7,
                response: true,
                result: Ok(None),
            },
        },
    );
    s.none(ui);
    s.send(p, &forged);
    assert!(matches!(s.take(ui), Message::Response { .. }));
    s.send(p, &forged);
    s.none(ui);
}

#[test]
fn a_request_that_gets_no_answer_times_out_and_the_owner_is_told_to_stop() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, uid) = s.consumer("ui");
    s.claim(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.request(ui, 7, "/fan", Some(1000));
    s.take(p);
    s.send(ui, &Message::Session(Session::Ping { mid: None }));
    s.advance(999);
    s.none(ui);
    s.send(ui, &Message::Session(Session::Ping { mid: None }));
    s.send(p, &Message::Session(Session::Ping { mid: None }));
    s.advance(2);
    assert_eq!(response_code(s.take(ui)), (7, Code::Timeout));
    assert!(matches!(s.take(p), Message::Cancel { id: 7, from: Some(f) } if f == uid));
    assert_eq!(s.hub.pending_requests(), 0);
}

#[test]
fn losing_the_owner_answers_pending_requests_with_owner_lost() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.claim(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.request(ui, 7, "/fan", None);
    s.take(p);
    s.closed_conn(p);
    assert_eq!(response_code(s.take(ui)), (7, Code::OwnerLost));
    assert_eq!(s.hub.pending_requests(), 0);
}

#[test]
fn cancel_and_a_lost_requester_tell_the_owner() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, uid) = s.consumer("ui");
    s.claim(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.request(ui, 1, "/fan", None);
    s.take(p);
    s.send(ui, &Message::Cancel { id: 1, from: None });
    assert!(matches!(s.take(p), Message::Cancel { id: 1, from: Some(f) } if f == uid));
    s.none(ui);
    // cancelling what is not pending does nothing
    s.send(ui, &Message::Cancel { id: 1, from: None });
    s.none(p);
    s.request(ui, 2, "/fan", None);
    s.take(p);
    s.closed_conn(ui);
    assert!(matches!(s.take(p), Message::Cancel { id: 2, .. }));
    assert_eq!(s.hub.pending_requests(), 0);
}

#[test]
fn peers_can_be_listed_and_found_by_name() {
    let mut s = Sim::new();
    let (a, _) = s.provider("fan");
    s.provider("fan");
    s.provider("led");
    s.send(
        a,
        &Message::Peers {
            id: 1,
            name: Some("fan".into()),
        },
    );
    match s.take(a) {
        Message::Response {
            reply:
                Reply {
                    id: 1,
                    result: Ok(Some(p)),
                    ..
                },
            ..
        } => {
            assert_eq!(p.get("peers").unwrap().as_list().unwrap().len(), 2);
        }
        other => panic!("{other:?}"),
    }
    s.send(a, &Message::Peers { id: 2, name: None });
    match s.take(a) {
        Message::Response {
            reply: Reply {
                result: Ok(Some(p)),
                ..
            },
            ..
        } => {
            assert_eq!(p.get("peers").unwrap().as_list().unwrap().len(), 3);
        }
        other => panic!("{other:?}"),
    }
    s.send(
        a,
        &Message::Peers {
            id: 3,
            name: Some("nobody".into()),
        },
    );
    match s.take(a) {
        Message::Response {
            reply: Reply {
                result: Ok(Some(p)),
                ..
            },
            ..
        } => {
            assert!(p.get("peers").unwrap().as_list().unwrap().is_empty());
        }
        other => panic!("{other:?}"),
    }
}
