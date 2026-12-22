use super::*;
use crate::ipc::message::{Message, Notice, Reply};
use crate::ipc::op::Role as RegRole;
use crate::ipc::op::{Ack, Change, EditKind, Handle, LostMark, Operation, OwnerState};
use crate::ipc::session::{Datastore, Hello, Range};
use crate::ipc::wire::parse;
use crate::{ErrorDetail, Layer};
use std::collections::VecDeque;

#[path = "later_tests.rs"]
mod later;

#[path = "refresh_tests.rs"]
mod refresh;

#[path = "register_tests.rs"]
mod register;

struct Sim {
    hub: Hub,
    now: Instant,
    inbox: HashMap<u64, VecDeque<Message>>,
    closed: Vec<u64>,
    next: u64,
    /// The connections after the handshake, with their largest message, if the hub works
    /// as with threads for the sockets.
    active: HashMap<u64, usize>,
}

/// `outs` with the bytes of each [`Out::Make`].
fn plain(outs: Vec<Out>) -> Vec<Out> {
    let mut all = Vec::new();
    for o in outs {
        match o {
            Out::Make(c, make) => all.extend(make().into_iter().map(|b| Out::Send(c, b))),
            o => all.push(o),
        }
    }
    all
}

/// Do the tests run the hub as with threads for the sockets (docs/hub-threads-design.md)?
/// `make test-rust` runs the tests one more time with this.
fn threads() -> bool {
    std::env::var("YDB_HUB_IO_THREADS").is_ok_and(|v| v != "0")
}

/// The number of the registration of the owner of `path`, in these tests.
fn reg_of(datastore: &str, path: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (datastore, path).hash(&mut h);
    // not a number of a request, which a subscriber has
    h.finish() >> 24 | 1 << 40
}

/// The registration of an owner that answers calls, and gives fresh data if it has
/// `refresh_ms`.
struct Own {
    datastore: String,
    path: String,
    priority: i64,
    on_lost: OnLost,
    preempt: bool,
    restore: bool,
    refresh_ms: Option<u64>,
}

fn own(o: Own) -> Operation {
    let mut handles = vec![Handle::Call];
    handles.extend(o.refresh_ms.map(|_| Handle::Refresh));
    Operation::Register {
        reg: reg_of(&o.datastore, &o.path),
        datastore: o.datastore,
        path: o.path,
        roles: vec![RegRole::Owner],
        handles,
        priority: o.priority,
        on_lost: match o.on_lost {
            OnLost::Stale => vec![],
            OnLost::Remove => vec![LostMark::Remove],
            OnLost::Keep => vec![LostMark::Keep],
        },
        preempt: o.preempt,
        restore: o.restore,
        refresh_ms: o.refresh_ms,
        initial: true,
        tags: true,
        schema: None,
    }
}

/// The end of the registration of [`own`].
fn disown(datastore: &str, path: &str) -> Operation {
    Operation::Unregister {
        reg: reg_of(datastore, path),
    }
}

/// The registration of a subscriber. [`Sim::ask`] gives it the id of the request as its
/// number.
fn watch(
    datastore: &str,
    pattern: &str,
    initial: bool,
    tags: bool,
    schema: Option<&str>,
) -> Operation {
    Operation::Register {
        reg: 0,
        datastore: datastore.into(),
        path: pattern.into(),
        roles: vec![RegRole::Subscriber],
        handles: vec![],
        priority: 0,
        on_lost: vec![],
        preempt: true,
        restore: false,
        refresh_ms: None,
        initial,
        tags,
        schema: schema.map(str::to_owned),
    }
}

fn v(s: &str) -> Value {
    parse(s, &Limits::default()).unwrap()
}

impl Sim {
    fn new() -> Sim {
        Sim::with(HubConfig {
            datastores: vec![Datastore {
                name: "main".into(),
                write_permission: "owner".into(),
                schema: None,
                content: "all".into(),
                config_from: None,
                message_defaults: "keep".into(),
                commit_to: None,
            }],
            // the hub of a test is new, and the tests of an owner registration that waits need an
            // old one
            preempt_grace_ms: 0,
            ..HubConfig::default()
        })
    }

    /// A hub that started a short time ago, with the time of `preempt_grace_ms`.
    fn young(preempt_grace_ms: u64) -> Sim {
        let mut cfg = Sim::new().hub.cfg.clone();
        cfg.preempt_grace_ms = preempt_grace_ms;
        Sim::with(cfg)
    }

    fn with(cfg: HubConfig) -> Sim {
        let mut hub = Hub::new(cfg).unwrap();
        if threads() {
            hub.make_later();
        }
        Sim {
            hub,
            now: Instant::now(),
            inbox: HashMap::new(),
            closed: vec![],
            next: 1,
            active: HashMap::new(),
        }
    }

    fn absorb(&mut self, outs: Vec<Out>) {
        for o in outs {
            match o {
                Out::Send(c, b) => {
                    let text = std::str::from_utf8(&b).unwrap();
                    let m = Message::from_text(text, &Limits::default().with_tags())
                        .unwrap_or_else(|e| panic!("hub sent {text:?}: {}", e.message));
                    self.inbox.entry(c).or_default().push_back(m);
                }
                Out::Make(c, make) => {
                    self.absorb(make().into_iter().map(|b| Out::Send(c, b)).collect())
                }
                Out::Active(c, max) => {
                    self.active.insert(c, max);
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
        // as a thread for the sockets does it
        let outs = match self.active.get(&c) {
            Some(max) => {
                let read = Arrived::Read(read_message(bytes, *max));
                self.hub.arrived(c, read, self.now)
            }
            None if threads() => self
                .hub
                .arrived(c, Arrived::Bytes(bytes.to_vec()), self.now),
            None => self.hub.message(c, bytes, self.now),
        };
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
        self.join_with(name, roles, 1 << 20)
    }

    /// [`Sim::join`] for a peer that reads no message larger than `max_frame`.
    fn join_with(&mut self, name: &str, roles: &[Role], max_frame: usize) -> (u64, String) {
        let c = self.open();
        let h = Hello {
            proto: Range { min: 1, max: 1 },
            name: name.into(),
            roles: roles.to_vec(),
            codecs: vec!["yaml".into()],
            lease_ms: Some(2_000),
            max_frame,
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
        let outs = plain(self.hub.tick(self.now));
        let copy: Vec<Out> = outs
            .iter()
            .map(|o| match o {
                Out::Send(c, b) => Out::Send(*c, b.clone()),
                Out::Active(c, max) => Out::Active(*c, *max),
                Out::Close(c) => Out::Close(*c),
                Out::Make(..) => unreachable!("made above"),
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
            Message::Reply {
                reply:
                    Reply {
                        id: i,
                        result: Ok(_),
                        ..
                    },
                ..
            } => assert_eq!(i, id),
            other => panic!("expected ack ok, got {other:?}"),
        }
    }

    fn ack_err(&mut self, c: u64, id: u64) -> Code {
        match self.take(c) {
            Message::Reply {
                reply:
                    Reply {
                        id: i,
                        result: Err((code, _)),
                        ..
                    },
                ..
            } => {
                assert_eq!(i, id);
                code
            }
            other => panic!("expected ack error, got {other:?}"),
        }
    }

    fn ask(&mut self, c: u64, id: Option<u64>, mut op: Operation) {
        if let Operation::Register { reg, .. } = &mut op {
            if *reg == 0 {
                *reg = id.unwrap_or_default();
            }
        }
        self.send(c, &Message::Request { id, from: None, op });
    }

    fn add_owner(&mut self, c: u64, id: u64, path: &str, prio: i64, on_lost: OnLost) {
        let op = own(Own {
            datastore: "main".into(),
            path: path.into(),
            priority: prio,
            on_lost,
            preempt: true,
            restore: false,
            refresh_ms: None,
        });
        self.ask(c, Some(id), op);
    }

    /// The owner registration of a peer that connected again, on `/svc`. The hub accepts it.
    fn again(&mut self, c: u64, prio: i64, preempt: bool) {
        let op = own(Own {
            datastore: "main".into(),
            path: "/svc".into(),
            priority: prio,
            on_lost: OnLost::Stale,
            preempt,
            restore: true,
            refresh_ms: None,
        });
        self.ask(c, Some(1), op);
        self.ack_owner(c, 1);
    }

    /// The first owner registration of a program on `/svc`. The hub accepts it.
    fn first(&mut self, c: u64, prio: i64, preempt: bool) {
        let op = own(Own {
            datastore: "main".into(),
            path: "/svc".into(),
            priority: prio,
            on_lost: OnLost::Stale,
            preempt,
            restore: false,
            refresh_ms: None,
        });
        self.ask(c, Some(1), op);
        self.ack_owner(c, 1);
    }

    /// The hub accepted the owner registration `id`. The state of the owner registration comes
    /// before the reply: it
    /// stays for the test to take.
    fn ack_owner(&mut self, c: u64, id: u64) {
        let first = self.take(c);
        let state = matches!(
            first,
            Message::Notify {
                notice: Notice::Owner { .. },
                ..
            }
        );
        self.inbox.get_mut(&c).unwrap().push_front(first);
        if !state {
            return self.ack_ok(c, id);
        }
        let first = self.take(c);
        self.ack_ok(c, id);
        self.inbox.get_mut(&c).unwrap().push_front(first);
    }

    /// The hub tells `c` that it is, or is not, the owner of `/svc`.
    #[track_caller]
    fn owner(&mut self, c: u64, owner: bool) {
        self.owner_notice(c, "/svc", owner);
    }

    #[track_caller]
    fn owner_notice(&mut self, c: u64, path: &str, owner: bool) {
        let notice = Notice::Owner {
            datastore: "main".into(),
            path: path.into(),
            state: match owner {
                true => OwnerState::First,
                false => OwnerState::Waiting,
            },
        };
        let reg = reg_of("main", path);
        assert_eq!(self.take(c), Message::Notify { reg, notice });
    }

    /// True if the hub accepts a write of `c` at `/svc`.
    fn owns(&mut self, c: u64) -> bool {
        self.write(c, Some(9), "/svc/x", "1");
        match self.take(c) {
            Message::Reply { reply, .. } => reply.result.is_ok(),
            other => panic!("{other:?}"),
        }
    }

    fn write(&mut self, c: u64, id: Option<u64>, path: &str, yaml: &str) {
        self.ask(c, id, edit("main", vec![merge(path, yaml)], false));
    }

    fn subscribe(&mut self, c: u64, id: u64, pat: &str) {
        self.ask(c, Some(id), subscribe("main", pat, true));
    }

    fn call(&mut self, c: u64, id: u64, path: &str, timeout: Option<u64>) {
        let op = Operation::Call {
            reg: None,
            datastore: "main".into(),
            path: path.into(),
            timeout_ms: timeout,
            payload: Some(v("action: reset")),
        };
        // the hub ignores a `from` that a peer writes
        let from = Some("forged.0000".into());
        self.send(
            c,
            &Message::Request {
                id: Some(id),
                from,
                op,
            },
        );
    }

    /// The next message, which must be a change: (sub, path, delete, payload).
    fn change(&mut self, c: u64) -> (u64, String, bool, Option<Value>) {
        match self.take(c) {
            Message::Notify {
                reg,
                notice:
                    Notice::Change {
                        path,
                        delete,
                        payload,
                        ..
                    },
            } => (reg, path, delete, payload),
            other => panic!("expected a change, got {other:?}"),
        }
    }

    /// The next message, which must be `synced` for `sub`.
    fn synced(&mut self, c: u64, sub: u64) {
        assert_eq!(
            self.take(c),
            Message::Notify {
                reg: sub,
                notice: Notice::Synced
            }
        );
    }
}

fn change(kind: EditKind, path: &str, yaml: Option<&str>) -> Change {
    Change {
        kind,
        path: path.into(),
        payload: yaml.map(v),
    }
}

fn merge(path: &str, yaml: &str) -> Change {
    change(EditKind::Merge, path, Some(yaml))
}

fn edit(datastore: &str, edits: Vec<Change>, ignore: bool) -> Operation {
    Operation::Edit {
        before: false,
        if_version: None,
        datastore: datastore.into(),
        edits,
        ack: Ack::Back2Back,
        ignore,
    }
}

fn subscribe(datastore: &str, pattern: &str, initial: bool) -> Operation {
    watch(datastore, pattern, initial, false, None)
}

/// A subscription that gets the tags of the lists, as a peer asks for it.
fn subscribe_tagged(pattern: &str) -> Operation {
    watch("main", pattern, true, true, None)
}

#[test]
fn a_subscription_gets_the_tags_of_the_lists_if_it_does_not_refuse_them() {
    let list = |v: &str| Value::Tagged("!ydb!list:name".into(), Box::new(self::v(v)));
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    let (plain, _) = s.consumer("plain");
    s.add_owner(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, None, "/a/if[name=e0]/mtu", "1500");
    s.ask(ui, Some(1), subscribe_tagged("/a/**"));
    s.ack_ok(ui, 1);
    let (_, path, _, payload) = s.change(ui);
    assert_eq!(path, "/a");
    let first = Value::Map(vec![("if".into(), list("[{mtu: 1500, name: e0}]"))]);
    assert_eq!(payload, Some(first));
    s.synced(ui, 1);
    s.ask(plain, Some(1), subscribe("main", "/a/**", true));
    s.ack_ok(plain, 1);
    assert_eq!(s.change(plain).3, Some(v("if: [{mtu: 1500, name: e0}]")));
    s.synced(plain, 1);
    // a change: the list of the payload has its tag, and a list in it too
    s.write(p, None, "/a/if[name=e0]/addr[ip=1]/len", "8");
    s.change(ui);
    s.change(plain);
    s.write(p, None, "/a", "if: [{name: e0, addr: [{ip: 2}]}]");
    let inner = Value::Tagged("!ydb!list:ip".into(), Box::new(v("[{ip: 2}]")));
    let entry = Value::Map(vec![
        ("name".into(), Value::scalar("e0")),
        ("addr".into(), inner),
    ]);
    let tagged = Value::Map(vec![(
        "if".into(),
        Value::Tagged("!ydb!list:name".into(), Box::new(Value::List(vec![entry]))),
    )]);
    assert_eq!(s.change(ui).3, Some(tagged));
    assert_eq!(
        s.change(plain).3,
        Some(v("if: [{name: e0, addr: [{ip: 2}]}]"))
    );
    // a payload without a list has no tag
    s.write(p, None, "/a/if[name=e0]/mtu", "9000");
    assert_eq!(s.change(ui).3, Some(v("9000")));
}

fn event(path: &str, yaml: Option<&str>) -> Operation {
    Operation::Event {
        datastore: "main".into(),
        path: path.into(),
        payload: yaml.map(v),
    }
}

/// The reply of an owner to a call.
fn answer(to: Option<&str>, id: u64, payload: Option<Value>) -> Message {
    Message::Reply {
        to: to.map(str::to_owned),
        reply: Reply {
            version: None,
            detail: None,
            id,
            result: Ok(payload),
            stale: Vec::new(),
            unrefreshed: Vec::new(),
        },
    }
}

fn response_code(m: Message) -> (u64, Code) {
    match m {
        Message::Reply {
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
fn a_hub_needs_owner_datastores_with_distinct_names() {
    let inst = |n: &str, k: &str| Datastore {
        name: n.into(),
        write_permission: k.into(),
        schema: None,
        content: "all".into(),
        config_from: None,
        message_defaults: "keep".into(),
        commit_to: None,
    };
    let with_schema = Datastore {
        name: "a".into(),
        write_permission: "owner".into(),
        schema: Some("device".into()),
        content: "all".into(),
        config_from: None,
        message_defaults: "keep".into(),
        commit_to: None,
    };
    let cfg = |i| HubConfig {
        datastores: i,
        ..HubConfig::default()
    };
    assert!(Hub::new(cfg(vec![inst("a", "owner"), inst("b", "owner")])).is_ok());
    assert!(Hub::new(cfg(vec![])).is_ok());
    assert!(Hub::new(cfg(vec![inst("a", "any")])).is_ok());
    assert!(Hub::new(cfg(vec![inst("a", "mine")])).is_err());
    assert!(Hub::new(cfg(vec![with_schema])).is_err());
    assert!(Hub::new(cfg(vec![inst("a", "owner"), inst("a", "owner")])).is_err());
}

#[test]
fn hello_gets_welcome_and_the_peer_is_listed() {
    let mut s = Sim::new();
    let (c, id) = s.provider("fan");
    assert!(id.starts_with("fan."));
    assert_eq!(s.hub.peers().len(), 1);
    assert_eq!(s.hub.peer_id_for(c).as_deref(), Some(id.as_str()));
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
    s.say(c, "type: notify\nsub: 1\nkind: synced\n");
    assert!(matches!(s.take(c), Message::Session(Session::Error(_))));
    assert!(s.closed.is_empty());
    // and it still works
    s.add_owner(c, 1, "/a", 0, OnLost::Stale);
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
fn only_providers_may_owner_and_paths_must_be_valid() {
    let mut s = Sim::new();
    let (c, _) = s.consumer("ui");
    s.add_owner(c, 1, "/a", 0, OnLost::Stale);
    assert_eq!(s.ack_err(c, 1), Code::Denied);
    let (p, _) = s.provider("fan");
    s.add_owner(p, 1, "a/b", 0, OnLost::Stale);
    assert_eq!(s.ack_err(p, 1), Code::BadValue);
    s.add_owner(p, 2, "/a/*", 0, OnLost::Stale);
    assert_eq!(s.ack_err(p, 2), Code::BadValue);
    s.ask(
        p,
        Some(3),
        own(Own {
            datastore: "nope".into(),
            path: "/a".into(),
            priority: 0,
            on_lost: OnLost::Stale,
            preempt: true,
            restore: false,
            refresh_ms: None,
        }),
    );
    assert_eq!(s.ack_err(p, 3), Code::BadValue);
    s.add_owner(p, 4, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 4);
    assert_eq!(s.hub.owner_count(), 1);
}

#[test]
fn only_the_owner_may_write_and_a_refused_write_changes_nothing() {
    let mut s = Sim::new();
    let (p1, _) = s.provider("p1");
    let (p2, _) = s.provider("p2");
    let (ui, _) = s.consumer("ui");
    s.write(p1, Some(1), "/fan", "speed: 1");
    assert_eq!(s.ack_err(p1, 1), Code::NotOwner, "nobody owns it");
    s.add_owner(p1, 2, "/fan", 0, OnLost::Stale);
    s.ack_ok(p1, 2);
    s.write(p2, Some(1), "/fan", "speed: 99");
    assert_eq!(s.ack_err(p2, 1), Code::NotOwner);
    s.write(ui, Some(1), "/fan", "speed: 99");
    assert_eq!(s.ack_err(ui, 1), Code::NotOwner);
    s.write(p1, Some(3), "/fan", "speed: 5");
    s.ack_ok(p1, 3);
    s.subscribe(ui, 1, "/fan/**");
    s.ack_ok(ui, 1);
    let (sub, path, _, p) = s.change(ui);
    assert_eq!((sub, path.as_str()), (1, "/fan"));
    assert_eq!(p.unwrap().get("speed").unwrap().as_str(), Some("5"));
    assert!(matches!(
        s.take(ui),
        Message::Notify {
            reg: 1,
            notice: Notice::Synced
        }
    ));
}

#[test]
fn a_write_by_a_non_owner_can_be_ignored_instead_of_refused() {
    let mut s = Sim::new();
    let (p1, _) = s.provider("p1");
    let (p2, _) = s.provider("p2");
    s.add_owner(p1, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p1, 1);
    s.ask(
        p2,
        Some(1),
        edit("main", vec![merge("/fan", "speed: 9")], true),
    );
    s.ack_ok(p2, 1);
    let (ui, _) = s.consumer("ui");
    s.subscribe(ui, 1, "/**");
    s.ack_ok(ui, 1);
    assert!(
        matches!(
            s.take(ui),
            Message::Notify {
                notice: Notice::Synced,
                ..
            }
        ),
        "nothing was stored"
    );
}

#[test]
fn a_write_needs_a_payload_and_a_valid_path_and_datastore() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    s.add_owner(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.ask(
        p,
        Some(2),
        edit("main", vec![change(EditKind::Merge, "/a", None)], false),
    );
    assert_eq!(s.ack_err(p, 2), Code::BadValue);
    s.write(p, Some(3), "a", "x: 1");
    assert_eq!(s.ack_err(p, 3), Code::BadValue);
    s.ask(p, Some(4), edit("zzz", vec![merge("/a", "x: 1")], false));
    assert_eq!(s.ack_err(p, 4), Code::BadValue);
    // no id: nothing comes back, even for an error
    s.write(p, None, "/a/*", "x: 1");
    s.none(p);
}

#[test]
fn subscribers_get_the_content_then_synced_then_changes_and_deletes() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.add_owner(p, 1, "/sys", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, None, "/sys/fan", "speed: 10");
    s.subscribe(ui, 7, "/sys/**");
    s.ack_ok(ui, 7);
    assert_eq!(s.change(ui).0, 7);
    assert!(matches!(
        s.take(ui),
        Message::Notify {
            reg: 7,
            notice: Notice::Synced
        }
    ));
    s.write(p, None, "/sys/fan", "speed: 20");
    let (sub, path, delete, pl) = s.change(ui);
    assert_eq!((sub, path.as_str(), delete), (7, "/sys/fan", false));
    assert_eq!(pl.unwrap().get("speed").unwrap().as_str(), Some("20"));
    s.ask(
        p,
        Some(5),
        edit(
            "main",
            vec![change(EditKind::Delete, "/sys/fan", None)],
            false,
        ),
    );
    s.ack_ok(p, 5);
    let (sub, _, delete, _) = s.change(ui);
    assert_eq!((sub, delete), (7, true));
    // a change outside the pattern is not sent; unsubscribe stops everything
    s.add_owner(p, 2, "/other", 0, OnLost::Stale);
    s.ack_ok(p, 2);
    s.write(p, None, "/other/x", "1");
    s.none(ui);
    s.ask(ui, Some(8), Operation::Unregister { reg: 7 });
    s.ack_ok(ui, 8);
    s.write(p, None, "/sys/fan", "speed: 30");
    s.none(ui);
    s.ask(ui, Some(9), Operation::Unregister { reg: 7 });
    assert_eq!(s.ack_err(ui, 9), Code::BadValue);
}

#[test]
fn a_subscription_can_skip_the_initial_content_and_ids_and_patterns_are_checked() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.add_owner(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, None, "/a/x", "1");
    s.ask(ui, Some(1), subscribe("main", "/a/**", false));
    s.ack_ok(ui, 1);
    // no content of now, so no `synced`
    s.none(ui);
    s.subscribe(ui, 1, "/b");
    assert_eq!(s.ack_err(ui, 1), Code::BadValue, "id in use");
    s.subscribe(ui, 2, "b");
    assert_eq!(s.ack_err(ui, 2), Code::BadValue);
    s.ask(ui, Some(3), subscribe("zzz", "/b", true));
    assert_eq!(s.ack_err(ui, 3), Code::BadValue);
}

fn get(s: &mut Sim, c: u64, id: u64, datastore: &str, path: &str) {
    let op = Operation::Get {
        datastore: datastore.into(),
        path: path.into(),
        timeout_ms: None,
    };
    s.ask(c, Some(id), op);
}

fn content(s: &mut Sim, c: u64) -> (Option<Value>, Vec<String>) {
    match s.take(c) {
        Message::Reply {
            reply:
                Reply {
                    result: Ok(p),
                    stale,
                    ..
                },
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
    s.add_owner(p, 1, "/a", 0, OnLost::Stale);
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
            Message::Reply {
                reply:
                    Reply {
                        id: i,
                        result: Err((Code::BadValue, _)),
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
            write_permission: "owner".into(),
            schema: None,
            content: "all".into(),
            config_from: None,
            message_defaults: "keep".into(),
            commit_to: None,
        }],
        max_frame: 200,
        ..HubConfig::default()
    });
    let (p, _) = s.provider("p");
    s.add_owner(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    for i in 0..20 {
        s.write(p, None, "/a", &format!("key{i}: value-{i}"));
    }
    get(&mut s, p, 9, "main", "/a");
    assert!(matches!(
        s.take(p),
        Message::Reply {
            reply: Reply {
                result: Err((Code::BadValue, _)),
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
    s.add_owner(p, 1, "/a", 0, OnLost::Stale);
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
    s.change(ui);
    assert!(
        matches!(s.take(ui), Message::Notify { reg: 5, notice: Notice::Stale { path, .. } } if path == "/a")
    );
    assert!(matches!(
        s.take(ui),
        Message::Notify {
            reg: 5,
            notice: Notice::Synced
        }
    ));
    s.none(ui);
}

#[test]
fn stale_is_not_sent_without_initial_content_or_outside_the_pattern_or_after_a_write() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.add_owner(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, Some(2), "/a", "x: 1");
    s.ack_ok(p, 2);
    s.closed_conn(p);
    s.ask(ui, Some(1), subscribe("main", "/**", false));
    s.ack_ok(ui, 1);
    s.subscribe(ui, 2, "/b/**");
    s.ack_ok(ui, 2);
    assert!(matches!(
        s.take(ui),
        Message::Notify {
            reg: 2,
            notice: Notice::Synced
        }
    ));
    s.none(ui);
    // a new owner writes: the data is current again
    let (q, _) = s.provider("q");
    s.add_owner(q, 1, "/a", 0, OnLost::Stale);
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
    s.add_owner(p, 1, "/ev", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.subscribe(ui, 1, "/ev/*");
    s.ack_ok(ui, 1);
    assert!(matches!(
        s.take(ui),
        Message::Notify {
            notice: Notice::Synced,
            ..
        }
    ));
    s.ask(p, Some(2), event("/ev/link", Some("up")));
    s.ack_ok(p, 2);
    assert!(matches!(
        s.take(ui),
        Message::Notify {
            reg: 1,
            notice: Notice::Event { .. }
        }
    ));
    s.ask(other, Some(2), event("/ev/link", None));
    assert_eq!(s.ack_err(other, 2), Code::NotOwner);
    s.none(ui);
    // a later subscriber does not see the event
    let (late, _) = s.consumer("late");
    s.subscribe(late, 1, "/ev/**");
    s.ack_ok(late, 1);
    assert!(matches!(
        s.take(late),
        Message::Notify {
            notice: Notice::Synced,
            ..
        }
    ));
}

#[test]
fn a_higher_priority_takes_the_path_over_and_the_old_owner_is_refused() {
    let mut s = Sim::new();
    let (p1, _) = s.provider("p1");
    let (p2, _) = s.provider("p2");
    s.add_owner(p1, 1, "/a", 1, OnLost::Stale);
    s.ack_ok(p1, 1);
    s.add_owner(p2, 1, "/a", 1, OnLost::Stale);
    s.ack_owner(p2, 1);
    s.owner_notice(p2, "/a", false);
    s.write(p2, Some(2), "/a", "x: 1");
    assert_eq!(
        s.ack_err(p2, 2),
        Code::NotOwner,
        "equal priority: the first keeps it"
    );
    // to change its priority, an owner registers again
    s.ask(p2, Some(3), disown("main", "/a"));
    s.ack_ok(p2, 3);
    s.add_owner(p2, 3, "/a", 5, OnLost::Stale);
    s.ack_ok(p2, 3);
    s.owner_notice(p1, "/a", false);
    s.none(p2);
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
    s.add_owner(p1, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p1, 1);
    s.add_owner(p2, 1, "/a/b", 0, OnLost::Stale);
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
    s.add_owner(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, None, "/a/x", "1");
    s.subscribe(ui, 1, "/**");
    s.ack_ok(ui, 1);
    s.take(ui);
    s.take(ui);
    s.closed_conn(p);
    assert!(
        matches!(s.take(ui), Message::Notify { reg: 1, notice: Notice::Stale { path, .. } } if path == "/a")
    );
    assert_eq!(s.hub.owner_count(), 0);
    assert_eq!(s.hub.peers().len(), 1);
    // the data is still there for a new subscriber
    let (late, _) = s.consumer("late");
    s.subscribe(late, 1, "/a/x");
    s.ack_ok(late, 1);
    s.change(late);
}

#[test]
fn on_lost_remove_deletes_the_data_but_not_what_another_provider_owns_below() {
    let mut s = Sim::new();
    let (p1, _) = s.provider("p1");
    let (p2, _) = s.provider("p2");
    let (ui, _) = s.consumer("ui");
    s.add_owner(p1, 1, "/a", 0, OnLost::Remove);
    s.ack_ok(p1, 1);
    s.write(p1, None, "/a/mine", "1");
    s.add_owner(p2, 1, "/a/deep", 0, OnLost::Keep);
    s.ack_ok(p2, 1);
    s.write(p2, None, "/a/deep", "v: 2");
    s.subscribe(ui, 1, "/a/**");
    s.ack_ok(ui, 1);
    s.take(ui);
    s.take(ui);
    s.closed_conn(p1);
    let (_, path, delete, _) = s.change(ui);
    assert_eq!((path.as_str(), delete), ("/a", true));
    let (_, path, delete, pl) = s.change(ui);
    assert_eq!((path.as_str(), delete), ("/a/deep", false));
    assert_eq!(pl.unwrap().get("v").unwrap().as_str(), Some("2"));
    // on_lost keep, and a takeover, leave the data alone
    s.closed_conn(p2);
    s.none(ui);
    let (q1, _) = s.provider("q1");
    let (q2, _) = s.provider("q2");
    s.add_owner(q1, 1, "/k", 0, OnLost::Remove);
    s.ack_ok(q1, 1);
    s.add_owner(q2, 1, "/k", 0, OnLost::Remove);
    s.ack_owner(q2, 1);
    s.owner_notice(q2, "/k", false);
    let (u2, _) = s.consumer("u2");
    s.subscribe(u2, 1, "/k/**");
    s.ack_ok(u2, 1);
    s.take(u2);
    s.write(q1, None, "/k/x", "1");
    s.change(u2);
    s.closed_conn(q1);
    s.none(u2);
    s.owner_notice(q2, "/k", true);
}

#[test]
fn unregistering_releases_like_losing_the_peer() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.add_owner(p, 1, "/a", 0, OnLost::Remove);
    s.ack_ok(p, 1);
    s.write(p, None, "/a/x", "1");
    s.subscribe(ui, 1, "/**");
    s.ack_ok(ui, 1);
    s.take(ui);
    s.take(ui);
    s.ask(p, Some(2), disown("main", "/a"));
    s.ack_ok(p, 2);
    assert!(s.change(ui).2);
    s.ask(p, Some(3), disown("main", "/a"));
    assert_eq!(s.ack_err(p, 3), Code::BadValue, "not owned any more");
}

#[test]
fn a_request_goes_to_the_owner_and_the_response_comes_back() {
    let mut s = Sim::new();
    let (p, pid) = s.provider("p");
    let (ui, uid) = s.consumer("ui");
    s.add_owner(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.call(ui, 7, "/fan/reset", None);
    match s.take(p) {
        Message::Request {
            id: Some(7),
            from: Some(f),
            op:
                Operation::Call {
                    timeout_ms: Some(5000),
                    payload: Some(_),
                    ..
                },
        } => {
            assert_eq!(f, uid, "`from` is set by the hub, a forged one is ignored");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(s.hub.pending_requests(), 1);
    s.send(p, &answer(Some(&uid), 7, Some(v("state: reset"))));
    match s.take(ui) {
        Message::Reply {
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
    s.call(ui, 1, "/nobody", None);
    assert_eq!(response_code(s.take(ui)), (1, Code::NoOwner));
    s.add_owner(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    for (id, t) in [(2, Some(0)), (3, Some(60_001))] {
        s.call(ui, id, "/fan", t);
        assert_eq!(response_code(s.take(ui)), (id, Code::BadValue));
    }
    s.call(ui, 4, "fan", None);
    assert_eq!(response_code(s.take(ui)), (4, Code::BadValue));
    let op = Operation::Call {
        reg: None,
        datastore: "zzz".into(),
        path: "/fan".into(),
        timeout_ms: None,
        payload: None,
    };
    s.ask(ui, Some(5), op);
    assert_eq!(response_code(s.take(ui)), (5, Code::BadValue));
    s.call(ui, 6, "/fan", Some(60_000));
    assert!(matches!(
        s.take(p),
        Message::Request {
            op: Operation::Call { .. },
            ..
        }
    ));
    s.call(ui, 6, "/fan", None);
    assert_eq!(
        response_code(s.take(ui)),
        (6, Code::BadValue),
        "id already pending"
    );
    s.none(p);
}

#[test]
fn a_peer_with_too_many_pending_requests_gets_busy() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.add_owner(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    for i in 1..=requests::MAX_PENDING as u64 {
        s.call(ui, i, "/fan", None);
    }
    if let Some(q) = s.inbox.get_mut(&ui) {
        q.clear();
    }
    s.call(ui, 99_999, "/fan", None);
    assert_eq!(response_code(s.take(ui)), (99_999, Code::Busy));
    assert_eq!(s.hub.pending_requests(), requests::MAX_PENDING);
}

#[test]
fn a_response_from_anyone_but_the_owner_is_dropped() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (evil, _) = s.provider("evil");
    let (ui, uid) = s.consumer("ui");
    s.add_owner(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.call(ui, 7, "/fan", None);
    s.take(p);
    let forged = answer(Some(&uid), 7, None);
    s.send(evil, &forged);
    s.none(ui);
    assert_eq!(
        s.hub.pending_requests(),
        1,
        "the request is still waiting for its owner"
    );
    // a response with no matching request, or without `to`, is dropped too
    s.send(p, &answer(Some(&uid), 8, None));
    s.send(p, &answer(None, 7, None));
    s.none(ui);
    assert!(matches!(s.take(p), Message::Session(Session::Error(_))));
    s.send(p, &forged);
    assert!(matches!(s.take(ui), Message::Reply { .. }));
    s.send(p, &forged);
    s.none(ui);
}

#[test]
fn a_request_that_gets_no_answer_times_out_and_the_owner_is_told_to_stop() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, uid) = s.consumer("ui");
    s.add_owner(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.call(ui, 7, "/fan", Some(1000));
    s.take(p);
    s.send(ui, &Message::Session(Session::Ping { mid: None }));
    s.advance(999);
    s.none(ui);
    s.send(ui, &Message::Session(Session::Ping { mid: None }));
    s.send(p, &Message::Session(Session::Ping { mid: None }));
    s.advance(2);
    assert_eq!(response_code(s.take(ui)), (7, Code::Timeout));
    assert!(
        matches!(s.take(p), Message::Request { op: Operation::Cancel { target: 7 }, from: Some(f), .. } if f == uid)
    );
    assert_eq!(s.hub.pending_requests(), 0);
}

#[test]
fn losing_the_owner_answers_pending_requests_with_owner_lost() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.add_owner(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.call(ui, 7, "/fan", None);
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
    s.add_owner(p, 1, "/fan", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.call(ui, 1, "/fan", None);
    s.take(p);
    s.ask(ui, None, Operation::Cancel { target: 1 });
    assert!(
        matches!(s.take(p), Message::Request { op: Operation::Cancel { target: 1 }, from: Some(f), .. } if f == uid)
    );
    s.none(ui);
    // cancelling what is not pending does nothing
    s.ask(ui, None, Operation::Cancel { target: 1 });
    s.none(p);
    s.call(ui, 2, "/fan", None);
    s.take(p);
    s.closed_conn(ui);
    assert!(matches!(
        s.take(p),
        Message::Request {
            op: Operation::Cancel { target: 2 },
            ..
        }
    ));
    assert_eq!(s.hub.pending_requests(), 0);
}

#[test]
fn peers_can_be_listed_and_found_by_name() {
    let mut s = Sim::new();
    let (a, _) = s.provider("fan");
    s.provider("fan");
    s.provider("led");
    s.ask(
        a,
        Some(1),
        Operation::ListPeers {
            name: Some("fan".into()),
        },
    );
    match s.take(a) {
        Message::Reply {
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
    s.ask(a, Some(2), Operation::ListPeers { name: None });
    match s.take(a) {
        Message::Reply {
            reply:
                Reply {
                    detail: None,
                    result: Ok(Some(p)),
                    ..
                },
            ..
        } => {
            assert_eq!(p.get("peers").unwrap().as_list().unwrap().len(), 3);
        }
        other => panic!("{other:?}"),
    }
    s.ask(
        a,
        Some(3),
        Operation::ListPeers {
            name: Some("nobody".into()),
        },
    );
    match s.take(a) {
        Message::Reply {
            reply:
                Reply {
                    detail: None,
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

/// A hub where `p` owns `/a`, and `ui` watches everything.
fn watched() -> (Sim, u64, u64) {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.add_owner(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, Some(2), "/a", "x: 1\ny: 2");
    s.ack_ok(p, 2);
    s.subscribe(ui, 1, "/**");
    s.ack_ok(ui, 1);
    s.change(ui);
    s.synced(ui, 1);
    (s, p, ui)
}

fn content_of(s: &mut Sim, c: u64, path: &str) -> Option<Value> {
    get(s, c, 900, "main", path);
    content(s, c).0
}

#[test]
fn an_edit_applies_all_its_entries_and_tells_each_change() {
    let (mut s, p, ui) = watched();
    let edits = vec![
        change(EditKind::Create, "/a/z", Some("3")),
        change(EditKind::Delete, "/a/x", None),
        change(EditKind::Replace, "/a/y", Some("9")),
        change(EditKind::Remove, "/a/none", None),
    ];
    s.ask(p, Some(3), edit("main", edits, false));
    s.ack_ok(p, 3);
    let told: Vec<(String, bool)> = std::iter::from_fn(|| {
        s.inbox[&ui].front()?;
        let (_, path, delete, _) = s.change(ui);
        Some((path, delete))
    })
    .collect();
    let want = [
        ("/a/z", false),
        ("/a/x", true),
        ("/a/y", true),
        ("/a/y", false),
    ];
    assert_eq!(told, want.map(|(a, b)| (a.to_owned(), b)));
    assert_eq!(content_of(&mut s, p, "/a"), Some(v("y: \"9\"\nz: \"3\"")));
}

#[test]
fn an_edit_with_one_bad_entry_changes_nothing_and_tells_nobody() {
    let (mut s, p, ui) = watched();
    let before = content_of(&mut s, p, "/a");
    for (id, last, code) in [
        (3, change(EditKind::Create, "/a/y", Some("5")), Code::Exists),
        (4, change(EditKind::Delete, "/a/none", None), Code::Missing),
    ] {
        let edits = vec![
            merge("/a/z", "3"),
            change(EditKind::Remove, "/a/x", None),
            last,
        ];
        s.ask(p, Some(id), edit("main", edits, false));
        assert_eq!(s.ack_err(p, id), code);
        assert_eq!(content_of(&mut s, p, "/a"), before);
        s.none(ui);
    }
}

#[test]
fn a_none_entry_changes_nothing_and_needs_the_node() {
    let (mut s, p, ui) = watched();
    let before = content_of(&mut s, p, "/a");
    s.ask(
        p,
        Some(3),
        edit("main", vec![change(EditKind::None, "/a/x", None)], false),
    );
    s.ack_ok(p, 3);
    s.none(ui);
    assert_eq!(content_of(&mut s, p, "/a"), before);
    // a missing node refuses the whole edit
    let edits = vec![merge("/a/z", "3"), change(EditKind::None, "/a/none", None)];
    s.ask(p, Some(4), edit("main", edits, false));
    assert_eq!(s.ack_err(p, 4), Code::Missing);
    assert_eq!(content_of(&mut s, p, "/a"), before);
    s.none(ui);
    // as `delete`, a `none` entry has no payload
    s.ask(
        p,
        Some(5),
        edit(
            "main",
            vec![change(EditKind::None, "/a/x", Some("1"))],
            false,
        ),
    );
    assert_eq!(s.ack_err(p, 5), Code::BadValue);
}

#[test]
fn an_edit_needs_entries_with_the_right_fields_and_one_owner_for_all_paths() {
    let (mut s, p, ui) = watched();
    for (id, edits) in [
        (3, vec![]),
        (4, vec![change(EditKind::Delete, "/a/x", Some("1"))]),
        (5, vec![change(EditKind::Replace, "/a/x", None)]),
    ] {
        s.ask(p, Some(id), edit("main", edits, false));
        assert_eq!(s.ack_err(p, id), Code::BadValue);
    }
    // one path outside the owner registration refuses, or with `ignore` drops, the whole edit
    let edits = vec![merge("/a/x", "7"), merge("/other", "1")];
    s.ask(p, Some(6), edit("main", edits.clone(), false));
    assert_eq!(s.ack_err(p, 6), Code::NotOwner);
    s.ask(p, Some(7), edit("main", edits, true));
    s.ack_ok(p, 7);
    s.none(ui);
    assert_eq!(content_of(&mut s, p, "/a/x"), Some(Value::scalar("1")));
}

#[test]
fn an_unknown_operation_is_answered_only_with_an_id() {
    let mut s = Sim::new();
    let (c, _) = s.consumer("ui");
    s.say(c, "type: request\nid: 4\nop: dance\n");
    assert_eq!(response_code(s.take(c)), (4, Code::UnknownOp));
    s.say(c, "type: request\nop: dance\n");
    s.none(c);
}

#[test]
fn a_peer_may_not_send_what_only_the_hub_sends() {
    let mut s = Sim::new();
    let (c, _) = s.provider("p");
    for text in [
        "type: notify\nsub: 1\nkind: synced\n",
        "type: reply\nid: 1\nstatus: ok\n",
    ] {
        s.say(c, text);
        assert!(
            matches!(s.take(c), Message::Session(Session::Error(e)) if e.code == ErrorCode::BadRequest)
        );
    }
}

/// A hub with the `owner` datastore `main` and the `any` datastore `running`, and two peers.
fn shared() -> (Sim, u64, u64) {
    let ds = |name: &str, permission: &str| Datastore {
        name: name.into(),
        write_permission: permission.into(),
        schema: None,
        content: "all".into(),
        config_from: None,
        message_defaults: "keep".into(),
        commit_to: None,
    };
    let mut s = Sim::with(HubConfig {
        datastores: vec![ds("main", "owner"), ds("running", "any")],
        ..HubConfig::default()
    });
    // no role is needed to write an `any` datastore
    let (a, _) = s.consumer("a");
    let (b, _) = s.consumer("b");
    (s, a, b)
}

fn put(s: &mut Sim, c: u64, id: u64, path: &str, yaml: &str) {
    s.ask(c, Some(id), edit("running", vec![merge(path, yaml)], false));
}

fn lock(s: &mut Sim, c: u64, id: u64, datastore: &str) {
    let datastore = datastore.into();
    s.ask(c, Some(id), Operation::Lock { datastore });
}

fn unlock(s: &mut Sim, c: u64, id: u64, datastore: &str) {
    let datastore = datastore.into();
    s.ask(c, Some(id), Operation::Unlock { datastore });
}

fn read(s: &mut Sim, c: u64, path: &str) -> Option<Value> {
    let op = Operation::Get {
        datastore: "running".into(),
        path: path.into(),
        timeout_ms: None,
    };
    s.ask(c, Some(99), op);
    match s.take(c) {
        Message::Reply {
            reply: Reply { result: Ok(v), .. },
            ..
        } => v,
        other => panic!("{other:?}"),
    }
}

#[test]
fn each_peer_writes_an_any_datastore_and_the_others_see_it() {
    let (mut s, a, b) = shared();
    s.ask(b, Some(1), subscribe("running", "/", false));
    s.ack_ok(b, 1);
    put(&mut s, a, 2, "/sys/name", "r1");
    s.ack_ok(a, 2);
    assert_eq!(s.change(b).1, "/sys/name");
    put(&mut s, b, 3, "/sys/name", "r2");
    assert_eq!(s.change(b).3, Some(Value::scalar("r2")));
    s.ack_ok(b, 3);
    assert_eq!(read(&mut s, a, "/sys/name"), Some(Value::scalar("r2")));
    // all entries or none, and `on_not_owner` has no effect here
    let edits = vec![
        merge("/sys/name", "r3"),
        change(EditKind::Delete, "/none", None),
    ];
    s.ask(a, Some(4), edit("running", edits, true));
    assert_eq!(s.ack_err(a, 4), Code::Missing);
    assert_eq!(read(&mut s, a, "/sys/name"), Some(Value::scalar("r2")));
}

#[test]
fn owner_event_and_call_are_only_for_owner_datastores() {
    let (mut s, a, _) = shared();
    let owner_reg = own(Own {
        datastore: "running".into(),
        path: "/sys".into(),
        priority: 0,
        on_lost: OnLost::Stale,
        preempt: true,
        restore: false,
        refresh_ms: None,
    });
    let end_owner = disown("running", "/sys");
    let event = Operation::Event {
        datastore: "running".into(),
        path: "/sys".into(),
        payload: None,
    };
    let call = Operation::Call {
        reg: None,
        datastore: "running".into(),
        path: "/sys".into(),
        timeout_ms: None,
        payload: None,
    };
    for (id, op) in [(1, owner_reg), (2, end_owner), (3, event), (4, call)] {
        s.ask(a, Some(id), op);
        assert_eq!(s.ack_err(a, id), Code::BadValue);
    }
}

#[test]
fn only_the_holder_of_a_lock_writes_until_it_unlocks() {
    let (mut s, a, b) = shared();
    lock(&mut s, a, 1, "running");
    s.ack_ok(a, 1);
    put(&mut s, b, 2, "/x", "1");
    assert_eq!(s.ack_err(b, 2), Code::InUse);
    assert_eq!(read(&mut s, b, "/x"), None); // reading is free
    put(&mut s, a, 3, "/x", "2");
    s.ack_ok(a, 3);
    unlock(&mut s, a, 4, "running");
    s.ack_ok(a, 4);
    put(&mut s, b, 5, "/x", "3");
    s.ack_ok(b, 5);
}

#[test]
fn a_lock_is_given_once_and_freed_only_by_its_holder() {
    let (mut s, a, b) = shared();
    unlock(&mut s, a, 1, "running"); // no lock exists
    assert_eq!(s.ack_err(a, 1), Code::LockDenied);
    lock(&mut s, a, 2, "running");
    s.ack_ok(a, 2);
    lock(&mut s, a, 3, "running"); // also not for the holder again
    assert_eq!(s.ack_err(a, 3), Code::LockDenied);
    lock(&mut s, b, 4, "running");
    assert_eq!(s.ack_err(b, 4), Code::LockDenied);
    unlock(&mut s, b, 5, "running");
    assert_eq!(s.ack_err(b, 5), Code::LockDenied);
    // an `owner` datastore has no lock, and the datastore must exist
    lock(&mut s, a, 6, "main");
    assert_eq!(s.ack_err(a, 6), Code::BadValue);
    unlock(&mut s, a, 7, "main");
    assert_eq!(s.ack_err(a, 7), Code::BadValue);
    lock(&mut s, a, 8, "nowhere");
    assert_eq!(s.ack_err(a, 8), Code::BadValue);
}

#[test]
fn a_lock_ends_with_the_connection_of_its_holder() {
    let (mut s, a, b) = shared();
    lock(&mut s, a, 1, "running");
    s.ack_ok(a, 1);
    s.closed_conn(a);
    lock(&mut s, b, 2, "running");
    s.ack_ok(b, 2);
    // and with the lease of a holder that is silent
    let (c, _) = s.consumer("c");
    s.advance(1_500);
    s.say(c, "type: ping\n");
    s.advance(1_000);
    s.inbox.remove(&c);
    lock(&mut s, c, 3, "running");
    s.ack_ok(c, 3);
}

// -- schema checks of `call` and `event` (docs/call-event-design.md) ------------------

const OPS: &str = "module o { yang-version 1.1; namespace urn:o; prefix o;
  rpc reboot {
    input { leaf delay { type uint8 { range 0..60; } mandatory true; }
      leaf port { type leafref { path '/ports/port/name'; } } }
    output { leaf at { type uint32; mandatory true; } }
  }
  notification restarted { leaf reason { type string; mandatory true; } }
  container ports {
    leaf limit { type uint8; }
    list port {
      key name; leaf name { type string; }
      action reset {
        input { leaf hard { type boolean; } leaf wait { type uint8; must \". <= /ports/limit\"; } }
        output { leaf done { type boolean; mandatory true; } }
      }
      notification down { leaf code { type uint8; } }
    }
  }
}";

/// A hub whose datastore `main` has the schema `OPS`, with an owner of everything and the
/// entry `a`.
fn ops() -> (Sim, u64, String, u64) {
    ops_with(HubConfig::default().max_frame)
}

/// [`ops`] with the largest message `max_frame`.
fn ops_with(max_frame: usize) -> (Sim, u64, String, u64) {
    let dir = std::env::temp_dir().join(format!(
        "ydb-hub-ops-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("o.yang"), OPS).unwrap();
    let mut set = crate::schema::SchemaSet::new();
    set.load_file(dir.join("o.yang")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let mut schemas = schemas::Schemas::default();
    schemas.sets.insert("o".into(), std::sync::Arc::new(set));
    let cfg = HubConfig {
        datastores: vec![Datastore {
            name: "main".into(),
            write_permission: "owner".into(),
            schema: Some("o".into()),
            content: "all".into(),
            config_from: None,
            message_defaults: "keep".into(),
            commit_to: None,
        }],
        max_frame,
        ..HubConfig::default()
    };
    let mut s = Sim::with(HubConfig::default());
    s.hub = Hub::with_schemas(cfg, &schemas).unwrap();
    let (fan, fan_id) = s.provider("fan");
    s.add_owner(fan, 1, "/", 0, OnLost::Stale);
    s.write(fan, Some(2), "/ports", "{limit: 5, port: [{name: a}]}");
    s.inbox.clear();
    let (ui, _) = s.consumer("ui");
    (s, fan, fan_id, ui)
}

impl Sim {
    fn call_with(&mut self, c: u64, id: u64, path: &str, payload: &str) {
        let op = Operation::Call {
            reg: None,
            datastore: "main".into(),
            path: path.into(),
            timeout_ms: None,
            payload: (!payload.is_empty()).then(|| v(payload)),
        };
        self.ask(c, Some(id), op);
    }

    fn answer_with(&mut self, c: u64, to: &str, id: u64, payload: &str) {
        let reply = Reply {
            version: None,
            detail: None,
            id,
            result: Ok((!payload.is_empty()).then(|| v(payload))),
            stale: Vec::new(),
            unrefreshed: Vec::new(),
        };
        self.send(
            c,
            &Message::Reply {
                to: Some(to.into()),
                reply,
            },
        );
    }

    fn refusal(&mut self, c: u64) -> String {
        match self.take(c) {
            Message::Reply { reply, .. } => match reply.result {
                Err((Code::Invalid | Code::Missing, m)) => {
                    match reply.detail.and_then(|d| d.error_path) {
                        Some(p) => format!("{p}: {m}"),
                        None => m,
                    }
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn the_input_of_a_call_is_checked() {
    let (mut s, fan, _, ui) = ops();
    for (id, (path, payload)) in [
        ("/reboot", "{delay: 3}"),
        ("/reboot", "{delay: 3, port: a}"),
        ("/ports/port[name=a]/reset", ""),
        ("/ports/port[name=a]/reset", "{hard: true, wait: 5}"),
    ]
    .into_iter()
    .enumerate()
    {
        s.call_with(ui, id as u64, path, payload);
        assert!(
            matches!(s.take(fan), Message::Request { .. }),
            "{path} {payload}"
        );
        s.none(ui);
    }
    for (path, payload, why) in [
        ("/reboot", "", "delay"),
        ("/reboot", "{delay: 99}", "delay"),
        ("/reboot", "{delay: 1, nope: 2}", "nope"),
        ("/reboot", "{delay: 1, port: z}", "port"),
        ("/reboot", "[1]", "mapping"),
        ("/ports/port[name=a]/reset", "{wait: 6}", "must"),
        ("/ports/port[name=z]/reset", "", "data tree"),
        ("/ports/limit", "", "not an rpc"),
        ("/nothing", "", "not an rpc"),
        ("/ports/port/reset", "", ""),
        ("/ports/port[name=a]", "", "not an rpc"),
        ("/ports/port[name=a]/down", "", "not an rpc"),
    ] {
        s.call_with(ui, 1, path, payload);
        let m = s.refusal(ui);
        assert!(m.contains(why), "{path} {payload}: {m}");
        s.none(fan);
    }
}

#[test]
fn the_output_of_a_call_is_checked() {
    let (mut s, fan, _, ui) = ops();
    let ask = |s: &mut Sim, id| {
        s.call_with(ui, id, "/reboot", "{delay: 1}");
        match s.take(fan) {
            Message::Request { from, .. } => from.unwrap(),
            other => panic!("{other:?}"),
        }
    };
    let from = ask(&mut s, 1);
    s.answer_with(fan, &from, 1, "{at: 7}");
    assert!(matches!(
        s.take(ui),
        Message::Reply { reply, .. } if reply.result.is_ok()
    ));
    for (id, output) in [(2, ""), (3, "{at: x}"), (4, "{at: 1, more: 2}")] {
        let from = ask(&mut s, id);
        s.answer_with(fan, &from, id, output);
        let m = s.refusal(ui);
        assert!(m.contains("reply of the owner"), "{output}: {m}");
    }
    // an error of the owner goes through as it is
    let from = ask(&mut s, 5);
    let reply = Reply {
        version: None,
        detail: None,
        id: 5,
        result: Err((Code::Denied, "no".into())),
        stale: Vec::new(),
        unrefreshed: Vec::new(),
    };
    s.send(
        fan,
        &Message::Reply {
            to: Some(from),
            reply,
        },
    );
    assert!(matches!(
        s.take(ui),
        Message::Reply { reply, .. } if reply.result == Err((Code::Denied, "no".into()))
    ));
}

#[test]
fn an_action_that_removed_its_node_still_gets_its_reply() {
    let (mut s, fan, _, ui) = ops();
    s.call_with(ui, 1, "/ports/port[name=a]/reset", "");
    let from = match s.take(fan) {
        Message::Request { from, .. } => from.unwrap(),
        other => panic!("{other:?}"),
    };
    let gone = change(EditKind::Delete, "/ports/port[name=a]", None);
    s.ask(fan, Some(2), edit("main", vec![gone], false));
    s.inbox.clear();
    s.answer_with(fan, &from, 1, "{done: true}");
    assert!(matches!(
        s.take(ui),
        Message::Reply { reply, .. } if reply.result.is_ok()
    ));
}

#[test]
fn an_event_is_checked() {
    let (mut s, fan, _, ui) = ops();
    s.subscribe(ui, 1, "/");
    s.inbox.clear();
    let event = |path: &str, payload: &str| Operation::Event {
        datastore: "main".into(),
        path: path.into(),
        payload: (!payload.is_empty()).then(|| v(payload)),
    };
    for (path, payload) in [
        ("/restarted", "{reason: power}"),
        ("/ports/port[name=a]/down", "{code: 1}"),
    ] {
        s.ask(fan, Some(2), event(path, payload));
        assert!(matches!(s.take(fan), Message::Reply { .. }));
        assert!(
            matches!(s.take(ui), Message::Notify { .. }),
            "{path} {payload}"
        );
        s.inbox.clear();
    }
    for (path, payload) in [
        ("/restarted", ""),
        ("/ports/port[name=a]/down", "{code: x}"),
        ("/ports/port[name=z]/down", ""),
        ("/reboot", "{delay: 1}"),
        ("/ports/limit", ""),
    ] {
        s.ask(fan, Some(3), event(path, payload));
        s.refusal(fan);
        s.none(ui);
    }
}

#[test]
#[ignore = "a measurement, not a check"]
fn measure_call_check_cost() {
    for n in [100usize, 10_000] {
        let (mut s, fan, _, ui) = ops();
        for part in (0..n).collect::<Vec<_>>().chunks(2_000) {
            let items: Vec<String> = part.iter().map(|i| format!("{{name: p{i}}}")).collect();
            s.write(
                fan,
                Some(9),
                "/ports/port",
                &format!("[{}]", items.join(", ")),
            );
            s.inbox.clear();
        }
        let mut id = 100;
        for (what, path, payload) in [
            ("no XPath", "/reboot", "{delay: 1}"),
            ("one must", "/ports/port[name=a]/reset", "{wait: 1}"),
            ("one leafref", "/reboot", "{delay: 1, port: p5}"),
        ] {
            let t = std::time::Instant::now();
            for _ in 0..20 {
                id += 1;
                s.call_with(ui, id, path, payload);
                assert!(matches!(s.take(fan), Message::Request { .. }), "{what}");
            }
            println!("{n:>6} entries: call with {what} {:?}", t.elapsed() / 20);
        }
    }
}

/// The fields of a refusal (docs/errors.md).
#[test]
fn a_refusal_says_which_constraint_failed_and_where() {
    let (mut s, fan, _, ui) = ops();
    let detail = |m: Message| match m {
        Message::Reply { reply, .. } => {
            assert!(reply.result.is_err(), "{reply:?}");
            let d = reply.detail.expect("a detail");
            (
                d.error_tag.unwrap_or_default(),
                d.error_app_tag.unwrap_or_default(),
                d.error_path.unwrap_or_default(),
            )
        }
        other => panic!("{other:?}"),
    };
    let is = |a: (String, String, String), tag: &str, app: &str, path: &str| {
        assert_eq!((a.0.as_str(), a.1.as_str(), a.2.as_str()), (tag, app, path));
    };
    // edit
    for (kind, path, payload, want) in [
        (
            EditKind::Merge,
            "/ports/limit",
            Some("x"),
            ("invalid-value", "", "/ports/limit"),
        ),
        (
            EditKind::Create,
            "/ports/limit",
            Some("1"),
            ("data-exists", "", "/ports/limit"),
        ),
        (
            EditKind::Delete,
            "/ports/port[name=z]",
            None,
            ("data-missing", "", "/ports/port[name=z]"),
        ),
        (
            EditKind::Merge,
            "/ports/nope",
            Some("1"),
            ("unknown-element", "", "/ports/nope"),
        ),
    ] {
        let c = change(kind, path, payload);
        s.ask(fan, Some(5), edit("main", vec![c], false));
        let d = detail(s.take(fan));
        is(d, want.0, want.1, want.2);
    }
    // the input of a call, and an event
    s.call_with(ui, 1, "/ports/port[name=a]/reset", "{wait: 6}");
    let d = detail(s.take(ui));
    is(
        d,
        "operation-failed",
        "must-violation",
        "/ports/port[name=a]/reset/wait",
    );
    s.ask(
        fan,
        Some(6),
        Operation::Event {
            datastore: "main".into(),
            path: "/restarted".into(),
            payload: None,
        },
    );
    let d = detail(s.take(fan));
    is(d, "data-missing", "", "/restarted/reason");
    // the output of a call
    s.call_with(ui, 2, "/reboot", "{delay: 1}");
    let from = match s.take(fan) {
        Message::Request { from, .. } => from.unwrap(),
        other => panic!("{other:?}"),
    };
    s.answer_with(fan, &from, 2, "{at: x}");
    let d = detail(s.take(ui));
    is(d, "invalid-value", "", "/reboot/at");
    // an id that is in use: the layer and the tag, but no path
    s.call_with(ui, 3, "/reboot", "{delay: 1}");
    s.take(fan);
    s.call_with(ui, 3, "/reboot", "{delay: 1}");
    assert!(matches!(
        s.take(ui),
        Message::Reply { reply, .. } if reply.detail.as_ref().is_some_and(|d| {
            d.layer == Some(Layer::Protocol) && d.error_path.is_none()
        })
    ));
}

#[test]
fn every_refusal_has_a_layer_and_a_tag() {
    let mut s = Sim::with(HubConfig {
        datastores: vec![Datastore {
            name: "running".into(),
            write_permission: "any".into(),
            schema: None,
            content: "all".into(),
            config_from: None,
            message_defaults: "keep".into(),
            commit_to: None,
        }],
        ..HubConfig::default()
    });
    let (a, a_id) = s.provider("a");
    let (b, _) = s.provider("b");
    let detail = |m: Message| match m {
        Message::Reply { reply, .. } => *reply.detail.expect("a refusal has a detail"),
        other => panic!("{other:?}"),
    };
    let is = |d: ErrorDetail, layer, tag: &str| {
        assert_eq!(
            (d.layer, d.error_tag.as_deref()),
            (Some(layer), Some(tag)),
            "{d:?}"
        );
        d
    };
    lock(&mut s, a, 1, "running");
    s.take(a);
    lock(&mut s, b, 2, "running");
    let d = is(detail(s.take(b)), Layer::Protocol, "lock-denied");
    assert_eq!(d.error_info, vec![("session-id".to_owned(), a_id)]);
    s.ask(b, Some(3), edit("running", vec![merge("/x", "1")], false));
    let d = is(detail(s.take(b)), Layer::Protocol, "in-use");
    assert_eq!(d.error_app_tag.as_deref(), Some("locked"));
    lock(&mut s, b, 4, "nowhere");
    is(detail(s.take(b)), Layer::Protocol, "invalid-value");
    let c = change(EditKind::Delete, "/x", None);
    s.ask(a, Some(5), edit("running", vec![c], false));
    is(detail(s.take(a)), Layer::Data, "data-missing");
}

// A write changes only the data of its owner (docs/write-ownership-design.md).

/// `p1` owns `/a` with `x` and `y`. `p2` owns `/a/b` with `z`. `ui` watches all.
fn nested() -> (Sim, u64, u64, u64) {
    let mut s = Sim::new();
    let (p1, _) = s.provider("p1");
    let (p2, _) = s.provider("p2");
    let (ui, _) = s.consumer("ui");
    s.add_owner(p1, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p1, 1);
    s.add_owner(p2, 1, "/a/b", 0, OnLost::Stale);
    s.ack_ok(p2, 1);
    s.write(p1, None, "/a/x", "1");
    s.write(p1, None, "/a/y", "2");
    s.write(p2, None, "/a/b/z", "9");
    s.subscribe(ui, 1, "/**");
    s.ack_ok(ui, 1);
    s.change(ui);
    s.synced(ui, 1);
    (s, p1, p2, ui)
}

/// The messages that wait for `c`: each change as (path, delete), and each stale path.
fn drain(s: &mut Sim, c: u64) -> (Vec<(String, bool)>, Vec<String>) {
    let (mut changes, mut stale) = (Vec::new(), Vec::new());
    while let Some(m) = s.inbox.get_mut(&c).and_then(|q| q.pop_front()) {
        match m {
            Message::Notify {
                notice: Notice::Change { path, delete, .. },
                ..
            } => changes.push((path, delete)),
            Message::Notify {
                notice: Notice::Stale { path, .. },
                ..
            } => stale.push(path),
            other => panic!("not a change: {other:?}"),
        }
    }
    (changes, stale)
}

fn one(s: &mut Sim, c: u64, id: u64, kind: EditKind, path: &str, yaml: Option<&str>, ignore: bool) {
    s.ask(
        c,
        Some(id),
        edit("main", vec![change(kind, path, yaml)], ignore),
    );
}

#[test]
fn a_merge_above_the_data_of_another_owner_changes_only_its_own_data() {
    let (mut s, p1, _, ui) = nested();
    one(&mut s, p1, 5, EditKind::Merge, "/a", Some("x: 5"), false);
    s.ack_ok(p1, 5);
    assert_eq!(
        content_of(&mut s, p1, "/a"),
        Some(v("{b: {z: 9}, x: 5, y: 2}"))
    );
    assert_eq!(drain(&mut s, ui).0, [("/a".to_owned(), false)]);
    // the same value of the other owner is no change, so it is no error
    one(
        &mut s,
        p1,
        6,
        EditKind::Merge,
        "/a",
        Some("{x: 6, b: {z: 9}}"),
        false,
    );
    s.ack_ok(p1, 6);
    assert_eq!(content_of(&mut s, p1, "/a/x"), Some(v("6")));
}

#[test]
fn a_replace_and_a_delete_keep_the_data_of_another_owner() {
    let (mut s, p1, _, ui) = nested();
    one(&mut s, p1, 5, EditKind::Replace, "/a", Some("x: 5"), false);
    s.ack_ok(p1, 5);
    assert_eq!(content_of(&mut s, p1, "/a"), Some(v("{b: {z: 9}, x: 5}")));
    let (changes, _) = drain(&mut s, ui);
    assert!(
        changes.iter().all(|(p, _)| !p.starts_with("/a/b")),
        "{changes:?}"
    );
    assert!(changes.contains(&("/a/y".to_owned(), true)), "{changes:?}");
    for (id, kind) in [(6, EditKind::Delete), (7, EditKind::Remove)] {
        one(&mut s, p1, id, kind, "/a", None, false);
        s.ack_ok(p1, id);
        assert_eq!(content_of(&mut s, p1, "/a"), Some(v("b: {z: 9}")));
    }
    let (changes, _) = drain(&mut s, ui);
    assert_eq!(changes, [("/a/x".to_owned(), true)]);
    // a create still finds data at the path
    one(&mut s, p1, 8, EditKind::Create, "/a", Some("x: 1"), false);
    assert_eq!(s.ack_err(p1, 8), Code::Exists);
}

#[test]
fn a_write_that_changes_the_data_of_another_owner_is_refused_and_changes_nothing() {
    let (mut s, p1, _, ui) = nested();
    let bad = [
        (EditKind::Merge, "{x: 5, b: {z: 0}}"),
        (EditKind::Merge, "{b: {new: 1}}"),
        (EditKind::Replace, "{x: 5, b: {z: 0}}"),
        (EditKind::Replace, "{x: 5, b: {w: 1}}"),
    ];
    for (i, (kind, yaml)) in bad.into_iter().enumerate() {
        one(&mut s, p1, 10 + i as u64, kind, "/a", Some(yaml), false);
        match s.take(p1) {
            Message::Reply { reply, .. } => {
                let (code, _) = reply.result.expect_err(yaml);
                assert_eq!(code, Code::NotOwner, "{yaml}");
                let detail = reply.detail.expect("detail");
                assert_eq!(detail.error_path.as_deref(), Some("/a/b"), "{yaml}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            content_of(&mut s, p1, "/a"),
            Some(v("{b: {z: 9}, x: 1, y: 2}")),
            "{yaml}"
        );
    }
    // an empty mapping changes nothing of the other owner
    one(
        &mut s,
        p1,
        19,
        EditKind::Replace,
        "/a",
        Some("{x: 1, y: 2, b: {}}"),
        false,
    );
    s.ack_ok(p1, 19);
    assert_eq!(
        content_of(&mut s, p1, "/a"),
        Some(v("{b: {z: 9}, x: 1, y: 2}"))
    );
    drain(&mut s, ui);
    // one bad entry refuses the edit
    let edits = vec![merge("/a/x", "7"), merge("/a", "b: {z: 0}")];
    s.ask(p1, Some(20), edit("main", edits, false));
    assert_eq!(s.ack_err(p1, 20), Code::NotOwner);
    assert_eq!(content_of(&mut s, p1, "/a/x"), Some(v("1")));
    // a path of another owner is refused, as before
    one(&mut s, p1, 21, EditKind::Merge, "/a/b/z", Some("0"), false);
    assert_eq!(s.ack_err(p1, 21), Code::NotOwner);
    assert_eq!(drain(&mut s, ui).0, []);
}

#[test]
fn with_ignore_the_hub_drops_only_the_part_of_another_owner() {
    let (mut s, p1, _, ui) = nested();
    one(
        &mut s,
        p1,
        5,
        EditKind::Merge,
        "/a",
        Some("{x: 5, b: {z: 0, w: 1}}"),
        true,
    );
    s.ack_ok(p1, 5);
    assert_eq!(
        content_of(&mut s, p1, "/a"),
        Some(v("{b: {z: 9}, x: 5, y: 2}"))
    );
    // a subscriber that applies the messages has the content of the hub
    let (changes, _) = drain(&mut s, ui);
    assert_eq!(changes.first(), Some(&("/a".to_owned(), false)));
    assert_eq!(
        changes.last(),
        Some(&("/a/b".to_owned(), false)),
        "{changes:?}"
    );
    // the restore of a peer: all that it has, with the data of the other owner
    one(
        &mut s,
        p1,
        6,
        EditKind::Replace,
        "/a",
        Some("{x: 7, b: {z: 9}}"),
        true,
    );
    s.ack_ok(p1, 6);
    assert_eq!(content_of(&mut s, p1, "/a"), Some(v("{b: {z: 9}, x: 7}")));
    let (changes, _) = drain(&mut s, ui);
    assert!(
        changes.iter().all(|(p, _)| !p.starts_with("/a/b")),
        "{changes:?}"
    );
    // the path of another owner: the hub drops the edit, as before
    one(&mut s, p1, 7, EditKind::Merge, "/a/b/z", Some("0"), true);
    s.ack_ok(p1, 7);
    assert_eq!(content_of(&mut s, p1, "/a/b/z"), Some(v("9")));
    assert_eq!(drain(&mut s, ui).0, []);
}

#[test]
fn an_entry_of_a_list_and_a_owner_in_the_part_of_another_owner_are_kept_apart() {
    let mut s = Sim::new();
    let (p1, _) = s.provider("p1");
    let (p2, _) = s.provider("p2");
    for (id, path) in [(1, "/ifs"), (2, "/a"), (3, "/a/b/mine")] {
        s.add_owner(p1, id, path, 0, OnLost::Stale);
        s.ack_ok(p1, id);
    }
    for (id, path) in [(1, "/ifs/if[name=e1]"), (2, "/a/b")] {
        s.add_owner(p2, id, path, 0, OnLost::Stale);
        s.ack_ok(p2, id);
    }
    s.write(p1, None, "/ifs/if[name=e0]/mtu", "1");
    s.write(p2, None, "/ifs/if[name=e1]/mtu", "2");
    one(
        &mut s,
        p1,
        5,
        EditKind::Replace,
        "/ifs",
        Some("if: [{name: e0, up: true}]"),
        false,
    );
    s.ack_ok(p1, 5);
    assert_eq!(
        content_of(&mut s, p1, "/ifs/if[name=e0]"),
        Some(v("{name: e0, up: true}"))
    );
    assert_eq!(content_of(&mut s, p1, "/ifs/if[name=e1]/mtu"), Some(v("2")));
    one(
        &mut s,
        p1,
        6,
        EditKind::Merge,
        "/ifs",
        Some("if: [{name: e1, mtu: 3}]"),
        false,
    );
    assert_eq!(s.ack_err(p1, 6), Code::NotOwner);
    // the owner registration of p1 in the part of p2 is the data of p1
    s.write(p1, None, "/a/x", "1");
    s.write(p1, None, "/a/b/mine", "m");
    s.write(p2, None, "/a/b/z", "9");
    one(&mut s, p1, 7, EditKind::Delete, "/a", None, false);
    s.ack_ok(p1, 7);
    assert_eq!(content_of(&mut s, p1, "/a"), Some(v("b: {z: 9}")));
}

#[test]
fn a_stale_mark_in_the_part_of_another_owner_stays() {
    let (mut s, p1, p2, ui) = nested();
    s.closed_conn(p2);
    assert_eq!(drain(&mut s, ui).1, ["/a/b"]);
    // a new provider has the path, and did not write yet
    let (p3, _) = s.provider("p3");
    s.add_owner(p3, 1, "/a/b", 0, OnLost::Stale);
    s.ack_ok(p3, 1);
    one(&mut s, p1, 5, EditKind::Replace, "/a", Some("x: 5"), false);
    s.ack_ok(p1, 5);
    get(&mut s, p1, 6, "main", "/a");
    assert_eq!(
        content(&mut s, p1),
        (Some(v("{b: {z: 9}, x: 5}")), vec!["/a/b".to_owned()])
    );
    // a subscriber clears its marks below a change, so the hub tells it again
    assert_eq!(drain(&mut s, ui).1, ["/a/b"]);
    // the data of p1 is not stale after its write
    s.closed_conn(p1);
    drain(&mut s, ui);
    let (q, _) = s.provider("q");
    s.add_owner(q, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(q, 1);
    one(&mut s, q, 2, EditKind::Merge, "/a", Some("x: 6"), false);
    s.ack_ok(q, 2);
    get(&mut s, q, 3, "main", "/a/x");
    assert_eq!(content(&mut s, q).1, Vec::<String>::new());
}

#[test]
fn a_owner_of_a_third_peer_in_the_part_of_another_owner_is_kept_from_both() {
    let (mut s, p1, p2, ui) = nested();
    let (p3, _) = s.provider("p3");
    s.add_owner(p3, 1, "/a/b/c", 0, OnLost::Stale);
    s.ack_ok(p3, 1);
    s.write(p3, None, "/a/b/c/k", "7");
    drain(&mut s, ui);
    // the owner of /a/b replaces its data: the data of p3 below it stays
    one(
        &mut s,
        p2,
        5,
        EditKind::Replace,
        "/a/b",
        Some("w: 3"),
        false,
    );
    s.ack_ok(p2, 5);
    // the owner of /a replaces its data: the data of p2 and of p3 stays
    one(&mut s, p1, 5, EditKind::Replace, "/a", Some("x: 5"), false);
    s.ack_ok(p1, 5);
    get(&mut s, p1, 6, "main", "/a");
    assert_eq!(
        content(&mut s, p1).0,
        Some(v("{b: {c: {k: 7}, w: 3}, x: 5}"))
    );
    // a change of the data of p3 is refused for both, and changes nothing
    for (p, path, payload) in [
        (p2, "/a/b", "{w: 4, c: {k: 8}}"),
        (p1, "/a", "{x: 6, b: {c: {k: 8}}}"),
    ] {
        one(&mut s, p, 7, EditKind::Merge, path, Some(payload), false);
        assert_eq!(s.ack_err(p, 7), Code::NotOwner);
    }
    // with `ignore`, p1 changes only its own data
    one(
        &mut s,
        p1,
        8,
        EditKind::Replace,
        "/a",
        Some("{x: 7, b: {w: 0, c: {k: 0}}}"),
        true,
    );
    s.ack_ok(p1, 8);
    get(&mut s, p1, 9, "main", "/a");
    assert_eq!(
        content(&mut s, p1).0,
        Some(v("{b: {c: {k: 7}, w: 3}, x: 7}"))
    );
    // p3 changes its own data
    one(
        &mut s,
        p3,
        5,
        EditKind::Replace,
        "/a/b/c",
        Some("k: 9"),
        false,
    );
    s.ack_ok(p3, 5);
}

// An owner registration that does not take the ownership back (docs/preempt-design.md).

#[test]
fn a_owner_made_again_without_preempt_waits_for_the_owner_that_is_alive() {
    let mut s = Sim::new();
    let (backup, _) = s.provider("backup");
    let (primary, _) = s.provider("primary");
    s.first(backup, 5, true);
    s.again(primary, 10, false);
    s.owner(primary, false);
    assert!(s.owns(backup) && !s.owns(primary));
    s.none(backup);
    // the owner is lost: the owner registration that waits takes over
    s.closed_conn(backup);
    s.owner(primary, true);
    assert!(s.owns(primary));
    // the other one comes again with the lower priority
    let (backup, _) = s.provider("backup");
    s.again(backup, 5, false);
    s.owner(backup, false);
    assert!(s.owns(primary) && !s.owns(backup));
    s.none(primary);
}

#[test]
fn a_owner_made_again_with_preempt_takes_the_ownership_by_its_priority() {
    let mut s = Sim::new();
    let (backup, _) = s.provider("backup");
    let (primary, _) = s.provider("primary");
    s.first(backup, 5, true);
    s.again(primary, 10, true);
    s.owner(backup, false);
    assert!(s.owns(primary) && !s.owns(backup));
    s.none(primary);
}

#[test]
fn without_the_mark_of_a_restore_a_owner_follows_its_priority() {
    let mut s = Sim::new();
    let (backup, _) = s.provider("backup");
    let (primary, _) = s.provider("primary");
    s.first(backup, 5, true);
    // `preempt: false` does nothing for the first owner registration of a program
    s.first(primary, 10, false);
    s.owner(backup, false);
    assert!(s.owns(primary));
    // a first owner registration with a lower priority learns that it is not the owner, and when it
    // is
    let (low, _) = s.provider("low");
    s.first(low, 1, true);
    s.owner(low, false);
    s.closed_conn(primary);
    s.owner(backup, true);
    s.none(low);
    s.ask(backup, Some(2), disown("main", "/svc"));
    s.ack_ok(backup, 2);
    s.owner(low, true);
    s.none(backup);
}

#[test]
fn a_owner_that_waits_stays_behind_each_owner_that_does_not_wait() {
    let mut s = Sim::new();
    let (backup, _) = s.provider("backup");
    let (primary, _) = s.provider("primary");
    let (third, _) = s.provider("third");
    s.first(backup, 5, true);
    s.again(primary, 10, false);
    s.owner(primary, false);
    // a first owner registration with a priority between the two takes the path from the owner
    s.first(third, 7, true);
    s.owner(backup, false);
    assert!(s.owns(third) && !s.owns(primary));
    s.none(primary);
    // the owner registration that waits takes over when no other owner registration is the owner
    s.closed_conn(third);
    s.owner(backup, true);
    s.closed_conn(backup);
    s.owner(primary, true);
    assert!(s.owns(primary));
    // it does not wait again: a first owner registration with a lower priority stays behind it
    let (low, _) = s.provider("low");
    s.first(low, 9, true);
    s.owner(low, false);
    assert!(s.owns(primary));
}

#[test]
fn a_hub_that_started_a_short_time_ago_follows_the_priority_of_each_owner() {
    // Each peer connects again after the hub starts. The order of the connections does
    // not decide the owner then.
    let mut s = Sim::young(500);
    let (backup, _) = s.provider("backup");
    let (primary, _) = s.provider("primary");
    s.again(backup, 5, false);
    s.none(backup);
    s.again(primary, 10, false);
    s.none(primary);
    s.owner(backup, false);
    assert!(s.owns(primary) && !s.owns(backup));
}

#[test]
fn after_the_time_of_its_start_a_hub_lets_a_owner_wait() {
    let mut s = Sim::young(500);
    let (backup, _) = s.provider("backup");
    let (primary, _) = s.provider("primary");
    s.again(backup, 5, false);
    s.advance(501);
    s.again(primary, 10, false);
    s.owner(primary, false);
    assert!(s.owns(backup) && !s.owns(primary));
    // the default is the time of 10 s
    assert_eq!(HubConfig::default().preempt_grace_ms, 10_000);
}

#[test]
fn the_first_owner_made_again_at_a_hub_without_owners_is_the_owner() {
    let mut s = Sim::new();
    let (backup, _) = s.provider("backup");
    let (primary, _) = s.provider("primary");
    s.again(backup, 5, false);
    s.none(backup);
    // the one that comes later waits, also with the higher priority
    s.again(primary, 10, false);
    s.owner(primary, false);
    assert!(s.owns(backup) && !s.owns(primary));
    // the rule is for the same path only: a longer path has its own owner
    s.ask(
        primary,
        Some(3),
        own(Own {
            datastore: "main".into(),
            path: "/svc/deep".into(),
            priority: 0,
            on_lost: OnLost::Stale,
            preempt: false,
            restore: true,
            refresh_ms: None,
        }),
    );
    s.ack_ok(primary, 3);
    s.none(primary);
    s.write(primary, Some(4), "/svc/deep/x", "1");
    s.ack_ok(primary, 4);
}

/// The cost of an edit above the data of another owner, for docs/write-ownership-design.md:
/// `cargo test --release -p ydb --lib measure_owner_check_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn measure_owner_check_cost() {
    use std::time::Instant;
    for owner_regs in [10usize, 100, 1_000, 10_000] {
        let mut s = Sim::new();
        let (p1, _) = s.provider("p1");
        let (p2, _) = s.provider("p2");
        s.add_owner(p1, 1, "/ports", 0, OnLost::Stale);
        s.ack_ok(p1, 1);
        for i in 0..owner_regs {
            s.add_owner(p2, 1, &format!("/ports/p{i}"), 0, OnLost::Stale);
            s.ack_ok(p2, 1);
            s.write(
                p2,
                None,
                &format!("/ports/p{i}"),
                "{speed: 1, state: up, rx: 0}",
            );
        }
        s.write(p1, None, "/ports/mine", "{rx: 0}");
        let cases = [
            (
                "merge below, own",
                p1,
                EditKind::Merge,
                "/ports/mine/rx",
                "1",
            ),
            (
                "merge below, other",
                p2,
                EditKind::Merge,
                "/ports/p0/rx",
                "1",
            ),
            (
                "merge above",
                p1,
                EditKind::Merge,
                "/ports",
                "mine: {rx: 1}",
            ),
            (
                "replace above",
                p1,
                EditKind::Replace,
                "/ports",
                "mine: {rx: 1}",
            ),
        ];
        for (name, peer, kind, path, yaml) in cases {
            let rounds = if owner_regs > 1_000 { 3 } else { 20 };
            let t = Instant::now();
            for _ in 0..rounds {
                one(&mut s, peer, 9, kind, path, Some(yaml), false);
                s.ack_ok(peer, 9);
            }
            println!(
                "{owner_regs:>6} owners, {name:<18}: {:?}",
                t.elapsed() / rounds
            );
        }
    }
}

#[test]
fn of_two_parts_of_other_owners_only_the_changed_one_is_refused_or_put_back() {
    let (mut s, p1, _, ui) = nested();
    let (p3, _) = s.provider("p3");
    s.add_owner(p3, 1, "/a/c", 0, OnLost::Stale);
    s.ack_ok(p3, 1);
    s.write(p3, None, "/a/c/k", "7");
    drain(&mut s, ui);
    let yaml = "{x: 5, b: {z: 9}, c: {k: 0}}";
    one(&mut s, p1, 5, EditKind::Merge, "/a", Some(yaml), false);
    match s.take(p1) {
        Message::Reply { reply, .. } => {
            assert_eq!(reply.result.unwrap_err().0, Code::NotOwner);
            assert_eq!(reply.detail.unwrap().error_path.as_deref(), Some("/a/c"));
        }
        other => panic!("{other:?}"),
    }
    one(&mut s, p1, 6, EditKind::Merge, "/a", Some(yaml), true);
    s.ack_ok(p1, 6);
    assert_eq!(
        content_of(&mut s, p1, "/a"),
        Some(v("{b: {z: 9}, c: {k: 7}, x: 5, y: 2}"))
    );
    let (changes, _) = drain(&mut s, ui);
    assert!(changes.iter().all(|(p, _)| p != "/a/b"), "{changes:?}");
    assert_eq!(changes.last(), Some(&("/a/c".to_owned(), false)));
}

/// A subscription that asks for the subset of the schema (docs/peer-schema-design.md).
fn subscribe_with_schema(pattern: &str, schema: Option<&str>) -> Operation {
    watch("main", pattern, true, true, schema)
}

impl Sim {
    /// The message `schema` that comes next for the subscription `sub` of `c`.
    #[track_caller]
    fn schema(&mut self, c: u64, sub: u64) -> (String, Option<Value>) {
        match self.take(c) {
            Message::Notify {
                reg: of,
                notice:
                    Notice::Schema {
                        digest,
                        nodes,
                        more: false,
                    },
            } if of == sub => (digest, nodes),
            other => panic!("{other:?}"),
        }
    }

    /// The content of now and its end come next for the subscription `sub` of `c`.
    #[track_caller]
    fn content(&mut self, c: u64, sub: u64) {
        let first = self.take(c);
        assert!(
            matches!(&first, Message::Notify { reg: of, notice: Notice::Change { .. } } if *of == sub),
            "{first:?}"
        );
        let then = self.take(c);
        assert!(
            matches!(&then, Message::Notify { reg: of, notice: Notice::Synced } if *of == sub),
            "{then:?}"
        );
    }
}

#[test]
fn a_subscription_that_asks_for_it_gets_the_subset_of_the_schema_before_the_content() {
    let (mut s, _fan, _, ui) = ops();
    s.ask(
        ui,
        Some(3),
        subscribe_with_schema("/ports/port/*/name", Some("true")),
    );
    s.ack_ok(ui, 3);
    let (digest, nodes) = s.schema(ui, 3);
    s.content(ui, 3);
    s.none(ui);
    assert_eq!(digest.len(), 16, "{digest}");
    // the subset is that of the schema of the datastore, for the pattern
    let mut subset = crate::node::Node::map();
    subset.insert("nodes", store::node_of(&nodes.unwrap()));
    let schema = crate::schema::SchemaSet::from_subset(&subset).unwrap();
    let names: Vec<&str> = schema.roots().iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["ports"]);
    let port = &schema.roots()[0].children[0];
    assert_eq!((port.name.as_str(), port.children.len()), ("port", 1));
    // another pattern has another subset, so another digest
    s.ask(
        ui,
        Some(4),
        subscribe_with_schema("/ports/**", Some("true")),
    );
    s.ack_ok(ui, 4);
    let (other, nodes) = s.schema(ui, 4);
    assert!(other != digest && nodes.is_some());
}

#[test]
fn the_hub_does_not_send_a_subset_that_the_peer_has() {
    let (mut s, _fan, _, ui) = ops();
    s.ask(
        ui,
        Some(3),
        subscribe_with_schema("/ports/**", Some("true")),
    );
    s.ack_ok(ui, 3);
    let (digest, nodes) = s.schema(ui, 3);
    assert!(nodes.is_some());
    s.content(ui, 3);
    // the peer has the subset with this digest: the hub sends the digest only
    s.ask(
        ui,
        Some(4),
        subscribe_with_schema("/ports/**", Some(&digest)),
    );
    s.ack_ok(ui, 4);
    assert_eq!(s.schema(ui, 4), (digest.clone(), None));
    s.content(ui, 4);
    // the peer has another subset: the hub sends its subset
    s.ask(
        ui,
        Some(5),
        subscribe_with_schema("/ports/**", Some("0000000000000000")),
    );
    s.ack_ok(ui, 5);
    assert_eq!(s.schema(ui, 5), (digest, nodes));
}

#[test]
fn a_subscription_gets_no_subset_if_it_does_not_ask_or_if_there_is_no_schema() {
    let (mut s, _fan, _, ui) = ops();
    s.ask(ui, Some(3), subscribe_with_schema("/ports/**", None));
    s.ack_ok(ui, 3);
    s.content(ui, 3);
    s.none(ui);
    // a datastore without a schema
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (ui, _) = s.consumer("ui");
    s.add_owner(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, None, "/a/x", "1");
    s.ask(ui, Some(3), subscribe_with_schema("/a/**", Some("true")));
    s.ack_ok(ui, 3);
    s.content(ui, 3);
    s.none(ui);
}

/// A module whose subset is larger than the smallest `max_frame`.
fn wide() -> String {
    let leaves: String = (0..30)
        .map(|i| format!("leaf l{i} {{ type string {{ length \"1..10\"; }} }} "))
        .collect();
    format!(
        "module w {{ yang-version 1.1; namespace urn:w; prefix w;
  container box {{
    list item {{ key id; leaf id {{ type string; }} {leaves}
      container more {{ leaf a {{ type string; }} leaf b {{ type boolean; }} }} }}
    leaf last {{ type uint8; }} }} }}"
    )
}

#[test]
fn a_subset_that_is_too_large_for_one_message_comes_in_parts() {
    let mut s = Sim::with(HubConfig::default());
    s.hub = try_hub_of(&wide()).unwrap();
    let (large, _) = s.consumer("large");
    s.ask(large, Some(3), subscribe_with_schema("/**", Some("true")));
    s.ack_ok(large, 3);
    let (digest, whole) = s.schema(large, 3);
    let Some(Value::List(whole)) = whole else {
        panic!("no nodes");
    };
    // a peer that reads only small messages gets the same nodes in parts
    let (small, _) = s.join_with("small", &[Role::Consumer], 1024);
    s.ask(small, Some(4), subscribe_with_schema("/**", Some("true")));
    s.ack_ok(small, 4);
    let (mut all, mut parts) = (Vec::new(), 0);
    loop {
        let m = s.take(small);
        assert!(m.to_bytes().len() <= 1024, "{m:?}");
        let Message::Notify {
            reg: 4,
            notice:
                Notice::Schema {
                    digest: of,
                    nodes: Some(Value::List(part)),
                    more,
                },
        } = m
        else {
            panic!("{m:?}");
        };
        assert_eq!(of, digest);
        split::join_nodes(&mut all, part);
        parts += 1;
        if !more {
            break;
        }
    }
    assert!(parts > 2, "{parts} parts");
    assert_eq!(all, whole);
    assert_eq!(
        read::digest_of(&crate::ipc::wire::emit(&Value::List(all))),
        digest
    );
    // the datastore is empty: the end of the content of now comes next
    let end = s.take(small);
    assert!(
        matches!(
            end,
            Message::Notify {
                reg: 4,
                notice: Notice::Synced
            }
        ),
        "{end:?}"
    );
    // the peer that has the subset gets the digest only, as before
    let (again, _) = s.join_with("again", &[Role::Consumer], 1024);
    s.ask(again, Some(5), subscribe_with_schema("/**", Some(&digest)));
    s.ack_ok(again, 5);
    assert_eq!(s.schema(again, 5), (digest, None));
}

#[test]
fn a_subset_whose_parts_are_more_than_half_the_send_queue_is_not_sent() {
    // the send queue of a connection is 8 times the `max_frame` of the hub
    let leaves: String = (0..200)
        .map(|i| format!("leaf l{i} {{ type string {{ length \"1..10\"; }} }} "))
        .collect();
    let module = format!(
        "module w {{ yang-version 1.1; namespace urn:w; prefix w; container box {{ {leaves} }} }}"
    );
    let mut s = Sim::with(HubConfig::default());
    s.hub = try_hub_with(&module, 1024).unwrap();
    let (ui, _) = s.consumer("ui");
    s.ask(ui, Some(3), subscribe_with_schema("/**", Some("true")));
    s.ack_ok(ui, 3);
    // no part of the subset: the subscription works without it (the datastore is empty)
    let end = s.take(ui);
    assert!(
        matches!(
            end,
            Message::Notify {
                reg: 3,
                notice: Notice::Synced
            }
        ),
        "{end:?}"
    );
    s.none(ui);
    assert!(s.closed.is_empty());
    // a hub with a larger send queue sends it
    let mut s = Sim::with(HubConfig::default());
    s.hub = try_hub_with(&module, 64 * 1024).unwrap();
    let (ui, _) = s.consumer("ui");
    s.ask(ui, Some(3), subscribe_with_schema("/**", Some("true")));
    s.ack_ok(ui, 3);
    assert!(s.schema(ui, 3).1.is_some());
}

#[test]
fn a_subset_with_a_node_that_is_too_large_for_one_message_is_not_sent() {
    let (mut s, _fan, _, _) = ops_with(256);
    let (ui, _) = s.consumer("small");
    // the subset of one leaf fits
    s.ask(
        ui,
        Some(3),
        subscribe_with_schema("/ports/limit", Some("true")),
    );
    s.ack_ok(ui, 3);
    assert!(s.schema(ui, 3).1.is_some());
    s.content(ui, 3);
    // the subset of all does not: the subscription works without it
    s.ask(
        ui,
        Some(4),
        subscribe_with_schema("/ports/port/*/name", Some("true")),
    );
    s.ack_ok(ui, 4);
    s.content(ui, 4);
    s.none(ui);
    assert!(s.closed.is_empty());
}

/// A hub whose datastore `main` has the schema of `module`, with a consumer.
fn hub_of(module: &str) -> (Sim, u64) {
    let mut s = Sim::with(HubConfig::default());
    s.hub = try_hub_of(module).unwrap();
    let (ui, _) = s.consumer("ui");
    (s, ui)
}

/// A hub whose datastore `main` has the schema of `module`, or why it does not start.
fn try_hub_of(module: &str) -> Result<Hub, String> {
    try_hub_with(module, Sim::new().hub.cfg.max_frame)
}

/// [`try_hub_of`] with the `max_frame` of the hub.
fn try_hub_with(module: &str, max_frame: usize) -> Result<Hub, String> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-hub-of-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("m.yang"), module).unwrap();
    let mut set = crate::schema::SchemaSet::new();
    set.load_file(dir.join("m.yang")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let mut schemas = schemas::Schemas::default();
    schemas.sets.insert("m".into(), std::sync::Arc::new(set));
    let mut cfg = Sim::new().hub.cfg.clone();
    cfg.datastores[0].schema = Some("m".into());
    cfg.max_frame = max_frame;
    Hub::with_schemas(cfg, &schemas)
}

/// A module with `depth` containers, one in the other, and a leaf in the last one.
fn deep(depth: usize) -> String {
    let mut text = String::from("module m { yang-version 1.1; namespace urn:m; prefix m;\n");
    for i in 0..depth {
        text.push_str(&format!("container c{i} {{ "));
    }
    text.push_str("leaf v { type uint8 { range \"1..9\"; } }");
    text.push_str(&" }".repeat(depth + 1));
    text
}

#[test]
fn a_hub_does_not_start_with_a_schema_that_nests_too_deep_for_a_subset() {
    // the reader of a peer takes 64 levels (wire::Limits), and a node of a subset is two
    for depth in [1, 20, 28] {
        let (mut s, ui) = hub_of(&deep(depth));
        s.ask(ui, Some(3), subscribe_with_schema("/c0/**", Some("true")));
        s.ack_ok(ui, 3);
        assert!(s.schema(ui, 3).1.is_some(), "{depth}");
    }
    for depth in [29, 40] {
        let e = try_hub_of(&deep(depth)).err().unwrap();
        assert!(e.contains("datastore `main`"), "{e}");
        assert!(e.contains("nests too deep"), "{e}");
        // the error names the deepest node
        let last = format!("/c{}/v", depth - 1);
        assert!(e.contains("/c0/c1/") && e.contains(&last), "{e}");
    }
}

#[test]
fn each_message_with_a_subset_is_one_that_a_peer_can_read() {
    for depth in 1..=28 {
        let (mut s, ui) = hub_of(&deep(depth));
        for pattern in ["/**", "/c0/**", "/**/v"] {
            s.ask(ui, Some(3), subscribe_with_schema(pattern, Some("true")));
            for message in s.inbox.get_mut(&ui).unwrap().drain(..) {
                let text = crate::ipc::wire::emit(&message.to_value());
                let limits = crate::ipc::wire::Limits::default().with_tags();
                assert!(Message::from_text(&text, &limits).is_ok(), "{depth}");
            }
            s.ask(ui, Some(4), Operation::Unregister { reg: 3 });
            s.inbox.get_mut(&ui).unwrap().clear();
        }
    }
}

#[test]
fn a_subscribe_with_too_many_levels_is_refused() {
    let (mut s, ui) = hub_of(&deep(2));
    let long = "/*".repeat(65);
    s.ask(ui, Some(3), subscribe_with_schema(&long, Some("true")));
    assert_eq!(response_code(s.take(ui)), (3, Code::BadValue));
    // a run of `**` is one level: the subscribe works and the hub answers at once
    let run = format!("{}/v", "/**".repeat(2000));
    s.ask(ui, Some(4), subscribe_with_schema(&run, Some("true")));
    s.ack_ok(ui, 4);
}

#[test]
fn a_pattern_with_a_module_name_that_its_node_does_not_have_is_refused() {
    let (mut s, ui) = hub_of(&deep(3));
    let mut id = 10;
    // `eth0:1` and `fe80::1` can be keys of a list entry
    for ok in [
        "/m:c0/**",
        "/c0/m:c1",
        "/**/m:v",
        "/*/m:c1/**",
        "/**/m:c2/v",
        "/**/none",
        "/**/eth0:1",
        "/**/fe80::1/**",
        "/**/c2[k=x:v]",
    ] {
        id += 1;
        s.ask(ui, Some(id), subscribe_with_schema(ok, None));
        s.ack_ok(ui, id);
        let end = s.take(ui);
        assert!(
            matches!(
                end,
                Message::Notify {
                    notice: Notice::Synced,
                    ..
                }
            ),
            "{ok}: {end:?}"
        );
    }
    let mut wrong = Vec::new();
    for bad in [
        "/x:c0/**",
        "/c0/x:c1",
        "/**/x:v",
        "/*/x:c1/**",
        "/**/x:c2/v",
        "/**/m:none",
    ] {
        id += 1;
        s.ask(ui, Some(id), subscribe_with_schema(bad, None));
        let answer = s.take(ui);
        let refused = matches!(
            &answer,
            Message::Reply { reply, .. } if matches!(reply.result, Err((Code::BadValue, _)))
        );
        if !refused {
            wrong.push(bad);
            s.inbox.get_mut(&ui).unwrap().clear();
        }
    }
    assert!(wrong.is_empty(), "not refused: {wrong:?}");
}

/// How much of the time of an edit is the codec (docs/hub-threads-design.md)?
#[test]
#[ignore = "a measurement, not a check"]
fn measure_codec_share() {
    let entries: Vec<String> = (0..1000)
        .map(|i| format!("p{i}: {{speed: 1000, state: up}}"))
        .collect();
    let large = format!("{{{}}}", entries.join(", "));
    for (label, path, yaml, rounds, subscribers) in [
        ("small edit", "/a/k", "1".to_owned(), 20_000u32, 0u64),
        (
            "small edit, 4 subscribers",
            "/a/k",
            "1".to_owned(),
            20_000,
            4,
        ),
        ("31 KB edit", "/a/ports", large.clone(), 200, 0),
        ("31 KB edit, 4 subscribers", "/a/ports", large, 200, 4),
    ] {
        let mut s = Sim::new();
        let (p, _) = s.provider("p");
        s.add_owner(p, 1, "/a", 0, OnLost::Stale);
        for i in 0..subscribers {
            let (ui, _) = s.consumer("ui");
            s.subscribe(ui, 100 + i, "/**");
        }
        s.inbox.clear();
        let request = Message::Request {
            id: Some(7),
            from: None,
            op: edit("main", vec![merge(path, &yaml)], false),
        };
        let bytes = request.to_bytes();
        let text = std::str::from_utf8(&bytes).unwrap().to_owned();
        let limits = Limits::default();
        // the whole work of the hub for the message
        let start = Instant::now();
        let mut outs = Vec::new();
        for _ in 0..rounds {
            outs = s.hub.message(p, &bytes, s.now);
        }
        let whole = start.elapsed() / rounds;
        // the codec alone: read the request, and write each message that goes out
        let sent: Vec<Message> = outs
            .iter()
            .filter_map(|o| match o {
                Out::Send(_, b) => {
                    let text = std::str::from_utf8(b).unwrap();
                    Message::from_text(text, &Limits::default().with_tags()).ok()
                }
                _ => None,
            })
            .collect();
        let start = Instant::now();
        for _ in 0..rounds {
            std::hint::black_box(Message::from_text(&text, &limits).unwrap());
        }
        let read = start.elapsed() / rounds;
        // one notification goes to each subscriber with the same bytes
        let mut kinds: Vec<&Message> = Vec::new();
        for m in &sent {
            if !kinds.iter().any(|k| **k == *m) {
                kinds.push(m);
            }
        }
        let start = Instant::now();
        for _ in 0..rounds {
            for m in &kinds {
                std::hint::black_box(m.to_bytes());
            }
        }
        let write = start.elapsed() / rounds;
        let share = (read + write).as_secs_f64() / whole.as_secs_f64() * 100.0;
        println!(
            "{label:<28} whole {whole:>10.2?}  read {read:>10.2?}  write {write:>10.2?} ({} messages, {} kinds)  codec {share:.0}%",
            sent.len(),
            kinds.len()
        );
    }
}

// The YANG library of the hub (docs/yang-library-design.md).

const LIB_A: &str = "module a {
  yang-version 1.1;
  namespace urn:a;
  prefix a;
  import b { prefix b; }
  include a-sub;
  revision 2024-02-01;
  feature f;
  container top { uses extra; leaf y { type b:small; } }
}
";
const LIB_A_SUB: &str = "submodule a-sub {
  yang-version 1.1;
  belongs-to a { prefix a; }
  revision 2024-01-01;
  grouping extra { leaf x { type uint8; } }
}
";
const LIB_B: &str = "module b {
  namespace urn:b;
  prefix b;
  revision 2020-01-01;
  typedef small { type uint8 { range 0..9; } }
}
";
const LIB_DEV: &str = "module dev {
  namespace urn:dev;
  prefix d;
  import a { prefix x; }
  deviation /x:top/x:y { deviate not-supported; }
}
";

/// A schema of a test hub: its name, the files of its directory, and the files that it
/// loads. The other files are found by an `import` or an `include`.
type LibSchema<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a [&'a str]);

/// A hub with the schemas, and the datastores `(name, schema)`, and a consumer.
fn library_sim(schemas: &[LibSchema<'_>], datastores: &[(&str, Option<&str>)]) -> (Sim, u64) {
    let mut sets = schemas::Schemas::default();
    for (n, (name, files, load)) in schemas.iter().enumerate() {
        let dir = std::env::temp_dir().join(format!(
            "ydb-hub-library-{}-{:?}-{n}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in *files {
            std::fs::write(dir.join(file), text).unwrap();
        }
        let mut set = crate::schema::SchemaSet::new();
        for file in *load {
            set.load_file(dir.join(file)).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
        sets.sets.insert((*name).into(), std::sync::Arc::new(set));
    }
    let cfg = HubConfig {
        datastores: datastores
            .iter()
            .map(|(name, schema)| Datastore {
                name: (*name).into(),
                write_permission: "owner".into(),
                schema: schema.map(str::to_owned),
                content: "all".into(),
                config_from: None,
                message_defaults: "keep".into(),
                commit_to: None,
            })
            .collect(),
        ..HubConfig::default()
    };
    let mut s = Sim::with(HubConfig::default());
    s.hub = Hub::with_schemas(cfg, &sets).unwrap();
    let (c, _) = s.consumer("ui");
    (s, c)
}

const DEVICE: &[(&str, &str)] = &[
    ("a.yang", LIB_A),
    ("a-sub.yang", LIB_A_SUB),
    ("b.yang", LIB_B),
    ("dev.yang", LIB_DEV),
];

impl Sim {
    /// The payload of the reply to `id`.
    #[track_caller]
    fn payload(&mut self, c: u64, id: u64) -> Value {
        match self.take(c) {
            Message::Reply {
                reply:
                    Reply {
                        id: got,
                        result: Ok(Some(p)),
                        ..
                    },
                ..
            } if got == id => p,
            other => panic!("{other:?}"),
        }
    }

    fn get_library(&mut self, c: u64, id: u64) -> Value {
        self.ask(c, Some(id), Operation::GetLibrary);
        self.payload(c, id)
    }

    fn get_module(&mut self, c: u64, id: u64, name: &str, revision: Option<&str>) {
        let op = Operation::GetModule {
            name: name.into(),
            revision: revision.map(str::to_owned),
        };
        self.ask(c, Some(id), op);
    }
}

#[test]
fn get_library_lists_the_schemas_modules_and_datastores() {
    let (mut s, c) = library_sim(
        &[("device", DEVICE, &["a.yang", "dev.yang"])],
        &[("running", Some("device")), ("scratch", None)],
    );
    let p = s.get_library(c, 1);
    let id = p.get("content_id").and_then(Value::as_str).unwrap();
    assert_eq!(id.len(), 16);
    assert!(id.chars().all(|ch| ch.is_ascii_hexdigit()), "{id}");
    let Value::Map(keys) = &p else { panic!() };
    assert_eq!(keys[0].0, "content_id");
    let want = v("
schemas:
  - name: device
    modules:
      - name: a
        revision: 2024-02-01
        namespace: urn:a
        submodules: [{name: a-sub, revision: 2024-01-01}]
        features: [f]
        deviations: [dev]
      - name: dev
        namespace: urn:dev
    import_only:
      - name: b
        revision: 2020-01-01
        namespace: urn:b
datastores:
  - {name: running, schema: device}
  - {name: scratch}
");
    assert_eq!(p.get("schemas"), want.get("schemas"));
    assert_eq!(p.get("datastores"), want.get("datastores"));
}

#[test]
fn the_content_id_does_not_depend_on_the_order_of_the_schemas() {
    let id = |schemas: &[LibSchema<'_>]| {
        let (mut s, c) = library_sim(schemas, &[("running", Some("one"))]);
        let p = s.get_library(c, 1);
        p.get("content_id")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned()
    };
    let one: LibSchema<'_> = ("one", DEVICE, &["a.yang"]);
    let two: LibSchema<'_> = ("two", &[("b.yang", LIB_B)], &["b.yang"]);
    let other: LibSchema<'_> = ("two", DEVICE, &["dev.yang"]);
    assert_eq!(id(&[one, two]), id(&[two, one]));
    assert_ne!(id(&[one, two]), id(&[one, other]));
}

#[test]
fn get_module_gives_the_text_of_a_module_and_of_a_submodule() {
    let (mut s, c) = library_sim(
        &[("device", DEVICE, &["a.yang"])],
        &[("running", Some("device"))],
    );
    s.get_module(c, 1, "a", None);
    let p = s.payload(c, 1);
    assert_eq!(p.get("name").and_then(Value::as_str), Some("a"));
    assert_eq!(
        p.get("revision").and_then(Value::as_str),
        Some("2024-02-01")
    );
    assert_eq!(p.get("text").and_then(Value::as_str), Some(LIB_A));
    s.get_module(c, 2, "a-sub", Some("2024-01-01"));
    let p = s.payload(c, 2);
    assert_eq!(p.get("text").and_then(Value::as_str), Some(LIB_A_SUB));
    // an imported module has its text too
    s.get_module(c, 3, "b", None);
    assert_eq!(
        s.payload(c, 3).get("text").and_then(Value::as_str),
        Some(LIB_B)
    );
}

#[test]
fn get_module_refuses_an_unknown_name_or_revision() {
    let (mut s, c) = library_sim(
        &[("device", DEVICE, &["a.yang"])],
        &[("running", Some("device"))],
    );
    s.get_module(c, 1, "none", None);
    assert_eq!(response_code(s.take(c)), (1, Code::BadValue));
    s.get_module(c, 2, "a", Some("1999-01-01"));
    assert_eq!(response_code(s.take(c)), (2, Code::BadValue));
}

#[test]
fn get_module_finds_a_module_without_a_revision() {
    let (mut s, c) = library_sim(
        &[("device", DEVICE, &["dev.yang"])],
        &[("running", Some("device"))],
    );
    s.get_module(c, 1, "dev", None);
    let p = s.payload(c, 1);
    assert_eq!(p.get("text").and_then(Value::as_str), Some(LIB_DEV));
    assert_eq!(p.get("revision"), None);
    s.get_module(c, 2, "dev", Some("2020-01-01"));
    assert_eq!(response_code(s.take(c)), (2, Code::BadValue));
}

#[test]
fn the_same_module_in_two_schemas_is_not_ambiguous() {
    let (mut s, c) = library_sim(
        &[
            ("one", DEVICE, &["a.yang"]),
            ("two", &[("b.yang", LIB_B)], &["b.yang"]),
        ],
        &[("running", Some("one"))],
    );
    s.get_module(c, 1, "b", None);
    assert_eq!(
        s.payload(c, 1).get("text").and_then(Value::as_str),
        Some(LIB_B)
    );
}

#[test]
fn two_revisions_need_a_revision() {
    let new_b = LIB_B.replace("2020-01-01", "2021-01-01");
    let (mut s, c) = library_sim(
        &[
            ("one", &[("b.yang", LIB_B)], &["b.yang"]),
            ("two", &[("b.yang", &new_b)], &["b.yang"]),
        ],
        &[("running", Some("one"))],
    );
    s.get_module(c, 1, "b", None);
    assert_eq!(response_code(s.take(c)), (1, Code::BadValue));
    s.get_module(c, 2, "b", Some("2020-01-01"));
    assert_eq!(
        s.payload(c, 2).get("text").and_then(Value::as_str),
        Some(LIB_B)
    );
    s.get_module(c, 3, "b", Some("2021-01-01"));
    let p = s.payload(c, 3);
    assert_eq!(p.get("text").and_then(Value::as_str), Some(new_b.as_str()));
}

#[test]
fn two_texts_of_one_revision_are_refused() {
    let other_b = LIB_B.replace("range 0..9", "range 0..8");
    let (mut s, c) = library_sim(
        &[
            ("one", &[("b.yang", LIB_B)], &["b.yang"]),
            ("two", &[("b.yang", &other_b)], &["b.yang"]),
        ],
        &[("running", Some("one"))],
    );
    s.get_module(c, 1, "b", None);
    assert_eq!(response_code(s.take(c)), (1, Code::BadValue));
    s.get_module(c, 2, "b", Some("2020-01-01"));
    assert_eq!(response_code(s.take(c)), (2, Code::BadValue));
}

#[test]
fn import_only_modules_and_deviations_follow_rfc_8525() {
    // `b` has a feature and is only imported. `dv` deviates `a` and is only imported, by `z`.
    let b = LIB_B.replace("revision 2020-01-01;", "revision 2020-01-01;\n  feature g;");
    let dv = LIB_DEV
        .replace("module dev", "module dv")
        .replace("urn:dev", "urn:dv");
    let z = "module z { namespace urn:z; prefix z; import dv { prefix v; } }";
    let files = [
        ("a.yang", LIB_A),
        ("a-sub.yang", LIB_A_SUB),
        ("b.yang", b.as_str()),
        ("dv.yang", dv.as_str()),
        ("z.yang", z),
    ];
    let (mut s, c) = library_sim(
        &[("device", &files, &["a.yang", "z.yang"])],
        &[("running", Some("device"))],
    );
    let p = s.get_library(c, 1);
    let schema = &p.get("schemas").and_then(Value::as_list).unwrap()[0];
    let modules = schema.get("modules").and_then(Value::as_list).unwrap();
    let a = modules
        .iter()
        .find(|m| m.get("name").and_then(Value::as_str) == Some("a"));
    assert_eq!(a.unwrap().get("deviations"), None);
    let import_only = schema.get("import_only").and_then(Value::as_list).unwrap();
    let want =
        v("[{name: b, revision: 2020-01-01, namespace: urn:b}, {name: dv, namespace: urn:dv}]");
    assert_eq!(import_only, want.as_list().unwrap());
}

fn edit_before(edits: Vec<Change>, before: bool) -> Operation {
    let Operation::Edit {
        datastore,
        edits,
        ack,
        ignore,
        if_version,
        ..
    } = edit("main", edits, false)
    else {
        unreachable!()
    };
    Operation::Edit {
        datastore,
        edits,
        ack,
        ignore,
        if_version,
        before,
    }
}

/// `/a` is `x: 1, y: 2, b: {c: 1, d: 2}`.
fn with_b() -> (Sim, u64) {
    let (mut s, p, _) = watched();
    s.write(p, Some(2), "/a/b", "c: 1\nd: 2");
    s.ack_ok(p, 2);
    (s, p)
}

#[test]
fn with_before_a_delete_below_a_replace_finds_the_old_node() {
    let replace = || change(EditKind::Replace, "/a", Some("z: 3"));
    let delete = || change(EditKind::Delete, "/a/x", None);
    let (mut s, p) = with_b();
    s.ask(p, Some(3), edit_before(vec![replace(), delete()], false));
    assert_eq!(s.ack_err(p, 3), Code::Missing);
    s.ask(p, Some(4), edit_before(vec![replace(), delete()], true));
    s.ack_ok(p, 4);
    assert_eq!(content_of(&mut s, p, "/a/x"), None);
    assert_eq!(content_of(&mut s, p, "/a/z"), Some(v("3")));
    // a node that was not there before the edit is missing, also with `before`
    let (mut s, p) = with_b();
    let edits = vec![
        change(EditKind::Create, "/a/n", Some("1")),
        change(EditKind::Delete, "/a/n", None),
    ];
    s.ask(p, Some(3), edit_before(edits, true));
    assert_eq!(s.ack_err(p, 3), Code::Missing);
    assert_eq!(content_of(&mut s, p, "/a/x"), Some(v("1")));
}

#[test]
fn with_before_a_create_below_a_replace_finds_the_old_node() {
    let replace = || change(EditKind::Replace, "/a", Some("z: 3"));
    let create = |path: &str| change(EditKind::Create, path, Some("9"));
    let (mut s, p) = with_b();
    s.ask(
        p,
        Some(3),
        edit_before(vec![replace(), create("/a/x")], false),
    );
    s.ack_ok(p, 3);
    let (mut s, p) = with_b();
    s.ask(
        p,
        Some(3),
        edit_before(vec![replace(), create("/a/x")], true),
    );
    assert_eq!(s.ack_err(p, 3), Code::Exists);
    assert_eq!(content_of(&mut s, p, "/a/x"), Some(v("1")));
    s.ask(
        p,
        Some(4),
        edit_before(vec![replace(), create("/a/n")], true),
    );
    s.ack_ok(p, 4);
    assert_eq!(content_of(&mut s, p, "/a/n"), Some(v("9")));
    assert_eq!(content_of(&mut s, p, "/a/x"), None);
}

#[test]
fn with_before_a_none_below_a_replace_finds_the_old_node() {
    let replace = || change(EditKind::Replace, "/a", Some("z: 3"));
    let none = |path: &str| change(EditKind::None, path, None);
    let (mut s, p) = with_b();
    s.ask(
        p,
        Some(3),
        edit_before(vec![replace(), none("/a/x")], false),
    );
    assert_eq!(s.ack_err(p, 3), Code::Missing);
    s.ask(p, Some(4), edit_before(vec![replace(), none("/a/x")], true));
    s.ack_ok(p, 4);
    assert_eq!(content_of(&mut s, p, "/a/z"), Some(v("3")));
    s.ask(p, Some(5), edit_before(vec![none("/a/n")], true));
    assert_eq!(s.ack_err(p, 5), Code::Missing);
}

#[test]
fn with_before_a_merge_below_a_replace_keeps_the_old_data() {
    let edits = || {
        vec![
            change(EditKind::Replace, "/a", Some("z: 3")),
            merge("/a/b", "c: 5"),
        ]
    };
    let (mut s, p) = with_b();
    s.ask(p, Some(3), edit_before(edits(), false));
    s.ack_ok(p, 3);
    assert_eq!(content_of(&mut s, p, "/a/b/d"), None);
    let (mut s, p) = with_b();
    s.ask(p, Some(3), edit_before(edits(), true));
    s.ack_ok(p, 3);
    assert_eq!(content_of(&mut s, p, "/a/b/c"), Some(v("5")));
    assert_eq!(content_of(&mut s, p, "/a/b/d"), Some(v("2")));
    assert_eq!(content_of(&mut s, p, "/a/x"), None);
    // a merge that is not below a replace merges with the data that is there now
    s.ask(p, Some(4), edit_before(vec![merge("/a/b", "e: 7")], true));
    s.ack_ok(p, 4);
    assert_eq!(content_of(&mut s, p, "/a/b/c"), Some(v("5")));
}

#[test]
fn with_before_a_merge_below_a_replace_keeps_the_data_of_another_owner() {
    let mut s = Sim::new();
    let (p, _) = s.provider("p");
    let (q, _) = s.provider("q");
    s.add_owner(p, 1, "/a", 0, OnLost::Stale);
    s.ack_ok(p, 1);
    s.write(p, Some(2), "/a", "x: 1\nc: {m: 1}");
    s.ack_ok(p, 2);
    s.add_owner(q, 1, "/a/c/s", 0, OnLost::Stale);
    s.ack_ok(q, 1);
    s.write(q, Some(2), "/a/c/s", "[1, 2]");
    s.ack_ok(q, 2);
    let edits = vec![
        change(EditKind::Replace, "/a", Some("z: 3")),
        merge("/a/c", "m: 2"),
    ];
    s.ask(p, Some(3), edit_before(edits, true));
    s.ack_ok(p, 3);
    assert_eq!(content_of(&mut s, p, "/a/c/s"), Some(v("[1, 2]")));
    assert_eq!(content_of(&mut s, p, "/a/c/m"), Some(v("2")));
    assert_eq!(content_of(&mut s, p, "/a/x"), None);
}
