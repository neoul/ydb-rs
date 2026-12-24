//! A peer against a hub that the test controls message by message
//! (docs/reconnect-design.md).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};

use super::*;
use crate::ipc::op::Role as RegRole;
use crate::ipc::session::Welcome;
use crate::ipc::transport::HEADER_LEN;

/// The stream of a connection: a unix socket or TCP.
trait Stream: Read + Write + Send {
    fn wait(&self, wait: Duration);
}

impl Stream for UnixStream {
    fn wait(&self, wait: Duration) {
        self.set_read_timeout(Some(wait)).unwrap();
    }
}

impl Stream for TcpStream {
    fn wait(&self, wait: Duration) {
        self.set_read_timeout(Some(wait)).unwrap();
    }
}

/// One connection of a peer, as the hub has it.
struct Conn(Box<dyn Stream>);

/// What the hub tells in `welcome`.
struct Terms {
    heartbeat_ms: u64,
    max_frame: usize,
}

const USUAL: Terms = Terms {
    heartbeat_ms: 3_000,
    max_frame: STANDARD_MAX_FRAME,
};

impl Conn {
    fn send(&mut self, m: &Message) {
        let body = m.to_bytes();
        let mut frame = (body.len() as u32).to_be_bytes().to_vec();
        frame.extend([0, 0]);
        frame.extend(body.iter());
        self.0.write_all(&frame).unwrap();
    }

    /// The next message that is no `ping`. `None`: nothing came in `wait`.
    fn next(&mut self, wait: Duration) -> Option<Message> {
        self.0.wait(wait);
        loop {
            let mut header = [0; HEADER_LEN];
            self.0.read_exact(&mut header).ok()?;
            let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
            let mut body = vec![0; len];
            self.0.read_exact(&mut body).ok()?;
            let text = std::str::from_utf8(&body).unwrap();
            let limits = wire::Limits::default().with_tags();
            match Message::from_text(text, &limits).unwrap() {
                Message::Session(Session::Ping { .. }) => {}
                m => return Some(m),
            }
        }
    }

    /// Answer `hello`.
    fn welcome(&mut self) {
        self.welcome_with(USUAL);
    }

    fn welcome_with(&mut self, terms: Terms) {
        let hello = self.next(Duration::from_secs(5));
        assert!(
            matches!(hello, Some(Message::Session(Session::Hello(_)))),
            "{hello:?}"
        );
        self.send(&Message::Session(Session::Welcome(Welcome {
            proto: 1,
            codec: "yaml".into(),
            peer_id: "p.1".into(),
            lease_ms: 10_000,
            heartbeat_ms: terms.heartbeat_ms,
            max_frame: terms.max_frame,
            features: Vec::new(),
            hub_id: "hub".into(),
            hub_state: "active".into(),
            // `running` has a schema
            datastores: vec![crate::ipc::session::Datastore {
                name: "running".into(),
                schema: Some("device".into()),
                content: "all".into(),
                config_from: None,
                message_defaults: "keep".into(),
                commit_to: None,
            }],
        })));
    }

    /// Take the requests that come in `wait`, and accept each one.
    fn accept_requests(&mut self, wait: Duration) -> Vec<Operation> {
        self.answer_requests(wait, |_| None)
    }

    /// Take the requests that come in `wait`. `refuse` gives the error for a request that
    /// the hub refuses. The hub accepts each other one.
    fn answer_requests(
        &mut self,
        wait: Duration,
        refuse: impl Fn(&Operation) -> Option<(Code, &'static str)>,
    ) -> Vec<Operation> {
        let mut seen = Vec::new();
        while let Some(m) = self.next(wait) {
            let Message::Request {
                id: Some(id), op, ..
            } = m
            else {
                panic!("no request: {m:?}");
            };
            let result = match refuse(&op) {
                Some((code, why)) => Err((code, why.to_owned())),
                None => Ok(None),
            };
            seen.push(op);
            self.send(&Message::Reply {
                to: None,
                reply: Reply {
                    version: None,
                    id,
                    result,
                    stale: Vec::new(),
                    detail: None,
                    unrefreshed: Vec::new(),
                },
            });
        }
        seen
    }
}

fn listen(tag: &str) -> (UnixListener, String) {
    let name = format!("ydb-peer-test-{tag}-{}", std::process::id());
    let addr = SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
    (
        UnixListener::bind_addr(&addr).unwrap(),
        format!("unix-abstract://{name}"),
    )
}

fn accept(l: &UnixListener) -> Conn {
    Conn(Box::new(l.accept().unwrap().0))
}

fn is_error(i: &Incoming) -> bool {
    matches!(i, Incoming::Error { .. })
}

fn again(addr: &str) -> Peer {
    let options = PeerOptions {
        reconnect: true,
        ..PeerOptions::new("p")
    };
    Peer::connect(addr, options).unwrap()
}

/// Poll until `last` is in the events. All the events come back.
fn until(p: &mut Peer, last: &Incoming) -> Vec<Incoming> {
    let end = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    while !seen.contains(last) {
        assert!(Instant::now() < end, "no {last:?} in {seen:?}");
        seen.extend(p.poll(Duration::from_millis(20)).unwrap());
    }
    seen
}

/// Poll until the restore has its result: `Connected` or `RestoreFailed`. All the events
/// come back.
fn until_restored(p: &mut Peer) -> Vec<Incoming> {
    let end = Instant::now() + Duration::from_secs(10);
    let result = |i: &Incoming| matches!(i, Incoming::Connected | Incoming::RestoreFailed { .. });
    let mut seen = Vec::new();
    while !seen.iter().any(result) {
        assert!(Instant::now() < end, "no result of the restore in {seen:?}");
        seen.extend(p.poll(Duration::from_millis(20)).unwrap());
    }
    seen
}

/// The failures of the restore in `events`. No `Connected` and no `Error` is with them.
fn failures(events: &[Incoming]) -> Vec<RestoreFailure> {
    assert!(!events.contains(&Incoming::Connected), "{events:?}");
    assert!(!events.iter().any(is_error), "{events:?}");
    let mut all = Vec::new();
    for e in events {
        if let Incoming::RestoreFailed { failures } = e {
            assert!(all.is_empty(), "two events: {events:?}");
            all = failures.clone();
        }
    }
    all
}

/// The hub of a test of the restore: it accepts the requests of the first connection, and
/// answers those of the second one with `refuse`. The result is the requests of the second
/// connection and of a third one, if `more` asks for it.
fn hub_that_refuses(
    tag: &str,
    first: usize,
    refuse: fn(&Operation) -> Option<(Code, &'static str)>,
) -> (std::thread::JoinHandle<Vec<Operation>>, String) {
    let (l, addr) = listen(tag);
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        assert_eq!(c.accept_requests(SHORT).len(), first);
        drop(c);
        let mut c = accept(&l);
        c.welcome();
        c.answer_requests(SHORT * 2, refuse)
    });
    (hub, addr)
}

#[test]
fn a_registration_that_the_hub_refuses_at_the_restore_gives_restore_failed() {
    let refuse = |op: &Operation| match op {
        Operation::Register { reg: 1, .. } => Some((Code::NotOwner, "another peer has it")),
        _ => None,
    };
    let (hub, addr) = hub_that_refuses("restore-refused", 2, refuse);
    let mut p = again(&addr);
    assert_eq!(p.register("main", "/x", owner_only()).unwrap(), 1);
    assert_eq!(p.register("main", "/y", owner_only()).unwrap(), 2);
    until(&mut p, &Incoming::Lost);
    let events = until_restored(&mut p);
    let want = RestoreFailure {
        part: RestorePart::Registration,
        reg: 1,
        datastore: "main".into(),
        path: "/x".into(),
        code: "not_owner".into(),
        message: "another peer has it".into(),
    };
    assert_eq!(failures(&events), [want]);
    // the connection works, and a request goes to the hub
    assert!(p.connected());
    assert_eq!(p.register("main", "/z", owner_only()).unwrap(), 3);
    let seen = hub.join().unwrap();
    assert_eq!(seen.len(), 3, "{seen:?}");
}

#[test]
fn data_that_the_hub_refuses_at_the_restore_gives_restore_failed_and_keeps_the_registration() {
    let refuse = |op: &Operation| match op {
        Operation::Edit { .. } => Some((Code::Invalid, "the schema refuses it")),
        _ => None,
    };
    let (l, addr) = listen("restore-data");
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        assert_eq!(c.accept_requests(SHORT).len(), 2);
        let content = |notice| Message::Notify { reg: 2, notice };
        c.send(&content(Notice::Change {
            datastore: "main".into(),
            path: "/x".into(),
            delete: false,
            payload: Some(wire::parse("a: 1", &wire::Limits::default()).unwrap()),
            more: false,
        }));
        c.send(&content(Notice::Synced));
        assert!(c.next(SHORT).is_none());
        drop(c);
        let mut c = accept(&l);
        c.welcome();
        let second = c.answer_requests(SHORT, refuse);
        drop(c);
        // the registration stays in the record, so the next restore has it
        let mut c = accept(&l);
        c.welcome();
        (second, c.accept_requests(SHORT))
    });
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    let local = Registration {
        local: true,
        ..Registration::subscriber()
    };
    assert_eq!(p.register("main", "/x/**", local).unwrap(), 2);
    until(&mut p, &Incoming::Synced { reg: 2 });
    until(&mut p, &Incoming::Lost);
    let events = until_restored(&mut p);
    let want = RestoreFailure {
        part: RestorePart::Data,
        reg: 1,
        datastore: "main".into(),
        path: "/x".into(),
        code: "invalid".into(),
        message: "the schema refuses it".into(),
    };
    assert_eq!(failures(&events), [want]);
    until(&mut p, &Incoming::Lost);
    until_restored(&mut p);
    let (second, third) = hub.join().unwrap();
    let registers = |ops: &[Operation]| {
        let is = |op: &&Operation| matches!(op, Operation::Register { .. });
        ops.iter().filter(is).count()
    };
    assert_eq!((registers(&second), registers(&third)), (2, 2));
}

#[test]
fn two_failures_of_the_restore_are_one_event() {
    let refuse = |op: &Operation| match op {
        Operation::Register { reg: 1, .. } => Some((Code::NotOwner, "one")),
        Operation::Register { reg: 3, .. } => Some((Code::BadValue, "three")),
        _ => None,
    };
    let (hub, addr) = hub_that_refuses("restore-two", 3, refuse);
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    p.register("main", "/y", owner_only()).unwrap();
    p.register("main", "/z/**", Registration::subscriber())
        .unwrap();
    until(&mut p, &Incoming::Lost);
    let found = failures(&until_restored(&mut p));
    let short: Vec<_> = found
        .iter()
        .map(|f| (f.part, f.reg, f.path.as_str(), f.code.as_str()))
        .collect();
    assert_eq!(
        short,
        [
            (RestorePart::Registration, 1, "/x", "not_owner"),
            (RestorePart::Registration, 3, "/z/**", "bad_value"),
        ]
    );
    hub.join().unwrap();
}

#[test]
fn a_registration_of_a_group_that_waits_at_the_restore_is_no_failure() {
    let (l, addr) = listen("restore-waits");
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        assert_eq!(c.accept_requests(SHORT).len(), 1);
        drop(c);
        // another peer of the group is active now: the notice, then the reply `ok`
        let mut c = accept(&l);
        c.welcome();
        c.send(&Message::Notify {
            reg: 1,
            notice: Notice::Owner {
                datastore: "main".into(),
                path: "/x".into(),
                state: OwnerState::Waiting,
            },
        });
        c.accept_requests(SHORT)
    });
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    until(&mut p, &Incoming::Lost);
    let events = until_restored(&mut p);
    assert!(events.contains(&Incoming::Connected), "{events:?}");
    let waits = |i: &Incoming| {
        matches!(
            i,
            Incoming::Owner {
                reg: 1,
                state: OwnerState::Waiting,
                ..
            }
        )
    };
    assert!(events.iter().any(waits), "{events:?}");
    hub.join().unwrap();
}

const SHORT: Duration = Duration::from_millis(300);

/// An owner that keeps no copy of its data: the hub of these tests sends no content for it.
fn owner_only() -> Registration {
    Registration {
        local: false,
        ..Registration::owner(0)
    }
}

#[test]
fn a_local_subscription_without_its_first_content_does_not_restore_data() {
    let (l, addr) = listen("first-content");
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        // the owner registration and the subscription get their replies, and no content comes
        assert_eq!(c.accept_requests(SHORT).len(), 2);
        drop(c);
        let mut c = accept(&l);
        c.welcome();
        let restored = c.accept_requests(SHORT);
        // the content comes now
        let content = |notice| Message::Notify { reg: 2, notice };
        c.send(&content(Notice::Change {
            datastore: "main".into(),
            path: "/x".into(),
            delete: false,
            payload: Some(wire::parse("a: 1", &wire::Limits::default()).unwrap()),
            more: false,
        }));
        c.send(&content(Notice::Synced));
        drop(c);
        // the peer has the content, so it restores the data
        let mut c = accept(&l);
        c.welcome();
        (restored, c.accept_requests(SHORT))
    });
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    assert_eq!(
        p.register(
            "main",
            "/x/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            }
        )
        .unwrap(),
        2
    );
    until(&mut p, &Incoming::Lost);
    // a write without a connection needs the content too
    assert!(matches!(
        p.merge("main", "/x/a", "2", false),
        Err(Error::NotConnected(_))
    ));
    until(&mut p, &Incoming::Synced { reg: 2 });
    until(&mut p, &Incoming::Lost);
    until(&mut p, &Incoming::Connected);
    let (first, second) = hub.join().unwrap();
    let edits = |ops: &[Operation]| {
        ops.iter()
            .filter(|o| matches!(o, Operation::Edit { .. }))
            .count()
    };
    assert_eq!((first.len(), edits(&first)), (2, 0), "{first:?}");
    assert_eq!((second.len(), edits(&second)), (3, 1), "{second:?}");
}

#[test]
fn a_local_subscription_with_a_part_of_its_new_content_does_not_restore_data() {
    let (l, addr) = listen("part-content");
    let change = |yaml: &str, more: bool| Message::Notify {
        reg: 2,
        notice: Notice::Change {
            datastore: "main".into(),
            path: "/x".into(),
            delete: false,
            payload: Some(wire::parse(yaml, &wire::Limits::default()).unwrap()),
            more,
        },
    };
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        assert_eq!(c.accept_requests(SHORT).len(), 2);
        c.send(&change("{a: 1, b: 2}", false));
        c.send(&Message::Notify {
            reg: 2,
            notice: Notice::Synced,
        });
        drop(c);
        // the content of now comes again, and the connection ends after its first part
        let mut c = accept(&l);
        c.welcome();
        let restored = c.accept_requests(SHORT);
        c.send(&change("{a: 1}", true));
        drop(c);
        let mut c = accept(&l);
        c.welcome();
        (restored, c.accept_requests(SHORT))
    });
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    assert_eq!(
        p.register(
            "main",
            "/x/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            }
        )
        .unwrap(),
        2
    );
    until(&mut p, &Incoming::Synced { reg: 2 });
    until(&mut p, &Incoming::Lost);
    let seen = until(&mut p, &Incoming::Lost);
    assert!(
        seen.iter()
            .any(|i| matches!(i, Incoming::Change { more: true, .. })),
        "{seen:?}"
    );
    // the local data has only `a`: it is not the data of the hub
    assert!(matches!(
        p.merge("main", "/x/a", "2", false),
        Err(Error::NotConnected(_))
    ));
    until(&mut p, &Incoming::Connected);
    let (second, third) = hub.join().unwrap();
    let edits = |ops: &[Operation]| {
        ops.iter()
            .filter(|o| matches!(o, Operation::Edit { .. }))
            .count()
    };
    assert_eq!(edits(&second), 1, "{second:?}");
    assert_eq!((third.len(), edits(&third)), (2, 0), "{third:?}");
}

#[test]
fn a_connection_that_ends_at_the_restore_is_not_told_as_connected() {
    let (l, addr) = listen("restore-ends");
    let (told, closed) = std::sync::mpsc::channel();
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        assert_eq!(c.accept_requests(SHORT).len(), 1);
        drop(c);
        // the hub closes at once after `welcome`
        let mut c = accept(&l);
        c.welcome();
        drop(c);
        told.send(()).unwrap();
        let mut c = accept(&l);
        c.welcome();
        c.accept_requests(SHORT)
    });
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    until(&mut p, &Incoming::Lost);
    // the peer sends `hello`, then reads nothing until the hub closed
    let end = Instant::now() + Duration::from_secs(10);
    while closed.try_recv().is_err() {
        assert!(Instant::now() < end);
        if matches!(p.link, Link::Lost(_)) {
            assert_eq!(p.poll(Duration::ZERO).unwrap(), []);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(until(&mut p, &Incoming::Connected), [Incoming::Connected]);
    assert!(p.connected());
    let restored = hub.join().unwrap();
    assert!(
        matches!(&restored[..], [Operation::Register { .. }]),
        "{restored:?}"
    );
}

#[test]
fn a_loss_after_the_restore_requests_keeps_the_records_for_the_next_try() {
    let (l, addr) = listen("restore-lost");
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        assert_eq!(c.accept_requests(SHORT).len(), 2);
        drop(c);
        // the hub gets the requests, and closes before it answers
        let mut c = accept(&l);
        c.welcome();
        let first = c.next(SHORT);
        assert!(matches!(first, Some(Message::Request { .. })), "{first:?}");
        drop(c);
        let mut c = accept(&l);
        c.welcome();
        c.accept_requests(SHORT)
    });
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    assert_eq!(
        p.register("main", "/x/**", Registration::subscriber())
            .unwrap(),
        2
    );
    until(&mut p, &Incoming::Lost);
    // no error and no second `Lost`: the try failed, and the next one restores all
    assert_eq!(until(&mut p, &Incoming::Connected), [Incoming::Connected]);
    let restored = hub.join().unwrap();
    assert!(
        matches!(
            &restored[..],
            [Operation::Register { .. }, Operation::Register { .. }]
        ),
        "{restored:?}"
    );
}

#[test]
fn a_restore_request_without_a_reply_is_a_refusal_after_the_wait() {
    let (l, addr) = listen("restore-silent");
    let (told, done) = std::sync::mpsc::channel();
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        assert_eq!(c.accept_requests(SHORT).len(), 1);
        drop(c);
        // the hub is there, and does not answer the owner registration
        let mut c = accept(&l);
        c.welcome_with(Terms {
            heartbeat_ms: 60_000,
            ..USUAL
        });
        let owner_reg = c.next(SHORT);
        assert!(
            matches!(owner_reg, Some(Message::Request { .. })),
            "{owner_reg:?}"
        );
        while done.try_recv().is_err() {
            assert!(c.next(Duration::from_millis(50)).is_none());
        }
        drop(c);
        let mut c = accept(&l);
        c.welcome();
        c.accept_requests(SHORT)
    });
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    until(&mut p, &Incoming::Lost);
    let start = Instant::now();
    let mut events = Vec::new();
    let failed = |i: &Incoming| matches!(i, Incoming::RestoreFailed { .. });
    while !events.iter().any(failed) {
        assert!(start.elapsed() < REPLY_TIMEOUT * 2, "{events:?}");
        events.extend(p.poll(Duration::from_millis(50)).unwrap());
    }
    assert!(
        start.elapsed() >= REPLY_TIMEOUT - SHORT,
        "{:?}",
        start.elapsed()
    );
    let found = failures(&events);
    assert!(
        matches!(&found[..], [f] if f.part == RestorePart::Registration
            && f.reg == 1 && f.path == "/x" && f.datastore == "main" && f.code == "timeout"),
        "{events:?}"
    );
    // the peer does not try the owner registration again
    told.send(()).unwrap();
    until(&mut p, &Incoming::Lost);
    until(&mut p, &Incoming::Connected);
    assert_eq!(hub.join().unwrap(), []);
}

#[test]
fn data_that_is_too_large_for_the_hub_is_told_and_the_rest_is_restored() {
    let (l, addr) = listen("restore-large");
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        assert_eq!(c.accept_requests(SHORT).len(), 2);
        let content = |notice| Message::Notify { reg: 2, notice };
        let long = format!("a: {}", "v".repeat(4_000));
        c.send(&content(Notice::Change {
            datastore: "main".into(),
            path: "/x".into(),
            delete: false,
            payload: Some(wire::parse(&long, &wire::Limits::default()).unwrap()),
            more: false,
        }));
        c.send(&content(Notice::Synced));
        // the peer reads the content before the loss
        assert!(c.next(SHORT).is_none());
        drop(c);
        // the next hub takes smaller messages
        let mut c = accept(&l);
        c.welcome_with(Terms {
            max_frame: 2_000,
            ..USUAL
        });
        c.accept_requests(SHORT)
    });
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    assert_eq!(
        p.register(
            "main",
            "/x/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            }
        )
        .unwrap(),
        2
    );
    until(&mut p, &Incoming::Synced { reg: 2 });
    until(&mut p, &Incoming::Lost);
    let events = until_restored(&mut p);
    let found = failures(&events);
    assert!(
        matches!(&found[..], [f] if f.part == RestorePart::Data && f.reg == 1 && f.path == "/x"),
        "{events:?}"
    );
    let restored = hub.join().unwrap();
    assert!(
        matches!(
            &restored[..],
            [Operation::Register { .. }, Operation::Register { .. }]
        ),
        "{restored:?}"
    );
    // the data stays in the peer
    let kept = p.read("main", "/x/a").unwrap().yaml;
    assert_eq!(kept.map(|y| y.len()), Some(4_001));
}

#[test]
fn a_peer_on_tcp_sees_the_loss_by_the_silence_of_the_hub_and_connects_again() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("tcp://{}", l.local_addr().unwrap());
    let (told, done) = std::sync::mpsc::channel::<()>();
    let hub = std::thread::spawn(move || {
        let tcp = |l: &TcpListener| Conn(Box::new(l.accept().unwrap().0));
        let mut c = tcp(&l);
        c.welcome_with(Terms {
            heartbeat_ms: 100,
            ..USUAL
        });
        assert_eq!(c.accept_requests(SHORT).len(), 1);
        // the hub keeps the connection open, and tells nothing more
        let silent = c;
        let mut c = tcp(&l);
        c.welcome();
        let restored = c.accept_requests(SHORT);
        let _ = done.recv();
        drop(silent);
        restored
    });
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    let start = Instant::now();
    until(&mut p, &Incoming::Lost);
    // three times the heartbeat of 100 ms
    assert!(
        start.elapsed() >= Duration::from_millis(300),
        "{:?}",
        start.elapsed()
    );
    assert!(!p.connected());
    assert_eq!(until(&mut p, &Incoming::Connected), [Incoming::Connected]);
    assert!(p.connected());
    told.send(()).unwrap();
    let restored = hub.join().unwrap();
    assert!(
        matches!(&restored[..], [Operation::Register { .. }]),
        "{restored:?}"
    );
}

#[test]
fn a_local_subscribe_returns_when_the_content_of_now_is_in_the_peer() {
    let (l, addr) = listen("local-content");
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        assert_eq!(c.accept_requests(SHORT).len(), 1);
        // the content comes some time after the reply
        let content = |notice| Message::Notify { reg: 1, notice };
        c.send(&content(Notice::Change {
            datastore: "main".into(),
            path: "/x".into(),
            delete: false,
            payload: Some(wire::parse("a: 1", &wire::Limits::default()).unwrap()),
            more: false,
        }));
        c.send(&content(Notice::Synced));
        // a second subscription gets its reply, and no content: the hub ends
        assert_eq!(c.accept_requests(SHORT).len(), 1);
    });
    let mut p = again(&addr);
    assert_eq!(
        p.register(
            "main",
            "/x/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            }
        )
        .unwrap(),
        1
    );
    assert_eq!(p.read("main", "/x/a").unwrap().yaml.as_deref(), Some("1\n"));
    // the events are there for the program
    let events = p.poll(Duration::ZERO).unwrap();
    assert!(events.contains(&Incoming::Synced { reg: 1 }), "{events:?}");
    // without the content, the function returns when the connection is lost
    assert_eq!(
        p.register(
            "main",
            "/y/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            }
        )
        .unwrap(),
        2
    );
    assert!(!p.connected());
    assert_eq!(p.read("main", "/y").unwrap().yaml, None);
    hub.join().unwrap();
}

#[test]
fn a_local_subscription_keeps_the_subset_of_the_schema_and_checks_a_write_with_it() {
    let (l, addr) = listen("subset");
    let hub = std::thread::spawn(move || {
        let content = |c: &mut Conn, schema: Option<Notice>| {
            let notify = |notice| Message::Notify { reg: 2, notice };
            if let Some(schema) = schema {
                c.send(&notify(schema));
            }
            c.send(&notify(Notice::Change {
                datastore: "main".into(),
                path: "/x".into(),
                delete: false,
                payload: Some(wire::parse("a: 1", &wire::Limits::default()).unwrap()),
                more: false,
            }));
            c.send(&notify(Notice::Synced));
        };
        let nodes = "- {name: x, module: m, kind: container, \
                     children: [{name: a, kind: leaf, type: {base: uint8}}]}";
        let nodes = wire::parse(nodes, &wire::Limits::default()).unwrap();
        let mut seen = Vec::new();
        // the hub sends the subset
        let mut c = accept(&l);
        c.welcome();
        seen.push(c.accept_requests(SHORT));
        let digest = || "00000000000000d1".to_owned();
        let subset = Notice::Schema {
            digest: digest(),
            nodes: Some(nodes),
            more: false,
        };
        content(&mut c, Some(subset));
        drop(c);
        // the peer has the subset: the hub sends the digest only
        let mut c = accept(&l);
        c.welcome();
        seen.push(c.accept_requests(SHORT));
        let same = Notice::Schema {
            digest: digest(),
            nodes: None,
            more: false,
        };
        content(&mut c, Some(same));
        drop(c);
        // the hub has no schema now
        let mut c = accept(&l);
        c.welcome();
        seen.push(c.accept_requests(SHORT));
        content(&mut c, None);
        drop(c);
        seen
    });
    let refused = |r: Result<(), Error>| match r {
        Err(Error::Remote {
            code,
            detail: Some(d),
            ..
        }) => (code, d.error_tag.clone(), d.error_path.clone()),
        other => panic!("{other:?}"),
    };
    let tag = |t: &str| Some(t.to_owned());
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    p.register(
        "main",
        "/x/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    for _ in 0..2 {
        until(&mut p, &Incoming::Lost);
        // the write is refused at once, as the hub refuses it
        assert_eq!(
            refused(p.merge("main", "/x/a", "300", false)),
            ("invalid".into(), tag("invalid-value"), tag("/x/a"))
        );
        assert_eq!(
            refused(p.merge("main", "/x", "{a: 2, b: 1}", false)),
            ("invalid".into(), tag("unknown-element"), tag("/x/b"))
        );
        assert_eq!(
            p.read("main", "/x").unwrap().yaml.as_deref(),
            Some("a: 1\n")
        );
        p.merge("main", "/x/a", "1", false).unwrap();
        until(&mut p, &Incoming::Synced { reg: 2 });
    }
    // without a subset, the peer does not check
    until(&mut p, &Incoming::Lost);
    p.merge("main", "/x/a", "300", false).unwrap();
    let seen = hub.join().unwrap();
    let asked = |ops: &[Operation]| {
        ops.iter().find_map(|o| match o {
            Operation::Register { schema, roles, .. } if roles.contains(&RegRole::Subscriber) => {
                Some(schema.clone())
            }
            _ => None,
        })
    };
    assert_eq!(asked(&seen[0]), Some(tag("true")), "{seen:?}");
    assert_eq!(asked(&seen[1]), Some(tag("00000000000000d1")), "{seen:?}");
    assert_eq!(asked(&seen[2]), Some(tag("00000000000000d1")), "{seen:?}");
}

#[test]
fn a_subset_that_the_peer_cannot_read_is_not_used() {
    let (l, addr) = listen("bad-subset");
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        c.accept_requests(SHORT);
        let notify = |notice| Message::Notify { reg: 2, notice };
        let nodes = wire::parse(
            "- {name: x, module: m, kind: tree}",
            &wire::Limits::default(),
        );
        c.send(&notify(Notice::Schema {
            digest: "00000000000000d1".into(),
            nodes: Some(nodes.unwrap()),
            more: false,
        }));
        c.send(&notify(Notice::Synced));
        drop(c);
        let mut c = accept(&l);
        c.welcome();
        c.accept_requests(SHORT)
    });
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    p.register(
        "main",
        "/x/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    until(&mut p, &Incoming::Lost);
    // the peer works as it does without a subset
    p.merge("main", "/x/a", "300", false).unwrap();
    until(&mut p, &Incoming::Connected);
    let again = hub.join().unwrap();
    let asked = again.iter().find_map(|o| match o {
        Operation::Register { schema, roles, .. } if roles.contains(&RegRole::Subscriber) => {
            Some(schema.clone())
        }
        _ => None,
    });
    assert_eq!(asked, Some(Some("true".to_owned())), "{again:?}");
}

#[test]
fn the_parts_of_a_subset_are_one_subset_if_they_give_its_digest() {
    let (l, addr) = listen("subset-parts");
    let hub = std::thread::spawn(move || {
        let part = |leaf: &str| {
            let text = format!(
                "- {{name: x, module: m, kind: container, \
                 children: [{{name: {leaf}, kind: leaf, type: {{base: uint8}}}}]}}"
            );
            wire::parse(&text, &wire::Limits::default()).unwrap()
        };
        let whole = "- {name: x, module: m, kind: container, children: [\
                     {name: a, kind: leaf, type: {base: uint8}}, \
                     {name: b, kind: leaf, type: {base: uint8}}]}";
        let whole = wire::parse(whole, &wire::Limits::default()).unwrap();
        let right = crate::ipc::hub::digest_of(&wire::emit(&whole));
        // first the parts with their digest, then the same parts with another digest
        for digest in [right, "00000000000000d1".to_owned()] {
            let mut c = accept(&l);
            c.welcome();
            c.accept_requests(SHORT);
            let notify = |notice| Message::Notify { reg: 2, notice };
            for (leaf, more) in [("a", true), ("b", false)] {
                c.send(&notify(Notice::Schema {
                    digest: digest.clone(),
                    nodes: Some(part(leaf)),
                    more,
                }));
            }
            c.send(&notify(Notice::Synced));
            drop(c);
        }
        let mut c = accept(&l);
        c.welcome();
        c.accept_requests(SHORT);
    });
    let mut p = again(&addr);
    p.register("main", "/x", owner_only()).unwrap();
    p.register(
        "main",
        "/x/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    until(&mut p, &Incoming::Lost);
    // the two parts are one subset: the peer checks the leaf of each part
    for leaf in ["/x/a", "/x/b"] {
        let r = p.merge("main", leaf, "300", false);
        assert!(
            matches!(&r, Err(Error::Remote { code, .. }) if code == "invalid"),
            "{leaf}: {r:?}"
        );
    }
    assert!(p.merge("main", "/x/c", "1", false).is_err());
    until(&mut p, &Incoming::Synced { reg: 2 });
    until(&mut p, &Incoming::Lost);
    // the parts do not give the digest: the peer works as it does without a subset
    p.merge("main", "/x/b", "300", false).unwrap();
    p.merge("main", "/x/c", "1", false).unwrap();
    until(&mut p, &Incoming::Connected);
    hub.join().unwrap();
}

#[test]
fn a_subscription_that_is_not_local_does_not_ask_for_the_subset() {
    let (l, addr) = listen("no-subset");
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        c.accept_requests(SHORT)
    });
    let mut p = again(&addr);
    let plain = Registration {
        local: false,
        ..Registration::subscriber()
    };
    p.register("main", "/x/**", plain).unwrap();
    let seen = hub.join().unwrap();
    assert!(
        matches!(&seen[..], [Operation::Register { schema: None, .. }]),
        "{seen:?}"
    );
}

#[test]
fn a_peer_that_does_not_connect_again_does_not_ask_for_the_subset() {
    // such a peer does not write without a connection, so it does not use a subset
    let (l, addr) = listen("no-subset-plain");
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        let seen = c.accept_requests(SHORT);
        c.send(&Message::Notify {
            reg: 1,
            notice: Notice::Synced,
        });
        (seen, c)
    });
    let mut p = Peer::connect(&addr, PeerOptions::new("p")).unwrap();
    p.register(
        "main",
        "/x/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    let (seen, _c) = hub.join().unwrap();
    assert!(
        matches!(&seen[..], [Operation::Register { schema: None, .. }]),
        "{seen:?}"
    );
}

#[test]
fn a_owner_made_again_keeps_its_refresh() {
    let (l, addr) = listen("restore-refresh");
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        let first = c.accept_requests(SHORT);
        drop(c);
        let mut c = accept(&l);
        c.welcome();
        (first, c.accept_requests(SHORT))
    });
    let mut p = again(&addr);
    let every = Duration::from_millis(500);
    p.register(
        "main",
        "/x",
        Registration {
            handles: vec![Handle::Refresh],
            refresh: Some(every),
            ..owner_only()
        },
    )
    .unwrap();
    until(&mut p, &Incoming::Lost);
    until(&mut p, &Incoming::Connected);
    let (first, restored) = hub.join().unwrap();
    assert!(
        matches!(
            &first[..],
            [Operation::Register {
                refresh_ms: Some(500),
                ..
            }]
        ),
        "{first:?}"
    );
    assert!(
        matches!(
            &restored[..],
            [Operation::Register {
                refresh_ms: Some(500),
                ..
            }]
        ),
        "{restored:?}"
    );
}

#[test]
fn an_apply_gives_the_differences_of_the_hub_without_tags() {
    let (l, addr) = listen("apply-changes");
    let ask = |id: u64, op: Operation| Message::Request {
        id: Some(id),
        from: Some("hub".into()),
        op,
    };
    let tagged = |tag: &str, v: Value| Value::Tagged(tag.into(), Box::new(v));
    let named = |name: &str| ("name".to_owned(), Value::scalar(name));
    // an entry of a list with a list in it, and a leaf
    let sub = tagged(
        "!ydb!list:name",
        Value::List(vec![Value::Map(vec![named("s1")])]),
    );
    let entry = Value::Map(vec![named("p2"), ("sub".into(), sub)]);
    let changes = vec![
        op::Difference {
            op: op::DifferenceOp::Created,
            path: "/t:a/port[name=p2]".into(),
            old: None,
            new: Some(entry),
        },
        op::Difference {
            op: op::DifferenceOp::Modified,
            path: "/t:a/mtu".into(),
            old: Some(Value::scalar("1")),
            new: Some(Value::scalar("2")),
        },
    ];
    let apply = move |back: bool| Operation::Apply {
        reg: 1,
        datastore: "running".into(),
        timeout_ms: 1000,
        changes: match back {
            false => changes.clone(),
            true => changes.iter().map(op::Difference::back).collect(),
        },
        back,
    };
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        c.accept_requests(SHORT);
        c.send(&ask(6, apply(false)));
        // the hub takes the change back: the differences the other way
        c.send(&ask(7, apply(true)));
        c
    });
    let mut p = again(&addr);
    let registration = Registration {
        handles: vec![Handle::Apply],
        ..owner_only()
    };
    p.register("running", "/a", registration).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    while seen.len() < 2 {
        assert!(Instant::now() < end, "{seen:?}");
        let got = p.poll(Duration::from_millis(20)).unwrap();
        seen.extend(got.into_iter().filter_map(|i| match i {
            Incoming::Apply(c) => Some(c),
            _ => None,
        }));
    }
    let _c = hub.join().unwrap();
    let (first, back) = (&seen[0], &seen[1]);
    // the request has the path of the registration, and the entries that of the hub
    assert_eq!((first.request.id, first.request.path.as_str()), (6, "/a"));
    assert!(!first.back && back.back);
    let made = &first.changes[0];
    assert_eq!(
        (made.op, made.path.as_str()),
        (DeltaOp::Created, "/t:a/port[name=p2]")
    );
    let new = made.new.as_deref().unwrap();
    assert!(!new.contains('!'), "{new}");
    assert_eq!(
        value_of(new).unwrap(),
        value_of("{name: p2, sub: [{name: s1}]}").unwrap()
    );
    let leaf = Delta {
        op: DeltaOp::Modified,
        path: "/t:a/mtu".into(),
        old: Some("1\n".into()),
        new: Some("2\n".into()),
    };
    assert_eq!(first.changes[1], leaf);
    // a change that the hub takes back is an event of its own
    assert_eq!(back.changes[0].op, DeltaOp::Deleted);
    assert_eq!(
        (&back.changes[0].old, &back.changes[0].new),
        (&made.new, &None)
    );
    // the registration keeps no data, so the peer has no trees for the change
    let no_copy = p.trees(first);
    assert!(
        matches!(no_copy, Err(Error::InvalidValue(_))),
        "{no_copy:?}"
    );
}

// The payloads of `get_library` and `get_module` (docs/yang-library-design.md).

fn payload(yaml: &str) -> Option<Value> {
    Some(crate::ipc::wire::parse(yaml, &crate::ipc::wire::Limits::default()).unwrap())
}

const GOOD_LIBRARY: &str = "content_id: 0123456789abcdef
schemas:
  - name: device
    modules:
      - {name: a, revision: 2024-02-01, namespace: urn:a, submodules: [{name: s}], features: [f]}
    import_only: []
datastores:
  - {name: running, schema: device}
";

#[test]
fn a_library_payload_is_read() {
    let l = library(payload(GOOD_LIBRARY)).unwrap();
    assert_eq!(l.content_id, "0123456789abcdef");
    let a = &l.schemas[0].modules[0];
    assert_eq!(a.submodules, vec![("s".to_owned(), None)]);
    assert_eq!(a.features, vec!["f".to_owned()]);
    assert!(a.deviations.is_empty());
    assert_eq!(l.datastores[0].schema.as_deref(), Some("device"));
}

#[test]
fn a_bad_library_payload_is_a_protocol_error() {
    let bad = [
        GOOD_LIBRARY.replace("content_id: 0123456789abcdef\n", ""),
        GOOD_LIBRARY.replace(", namespace: urn:a", ""),
        GOOD_LIBRARY.replace("{name: s}", "{revision: x}"),
        GOOD_LIBRARY.replace("features: [f]", "features: f"),
        GOOD_LIBRARY.replace("features: [f]", "features: [[f]]"),
        GOOD_LIBRARY.replace("    import_only: []\n", "    import_only: x\n"),
        GOOD_LIBRARY.replace("datastores:\n  - {name: running, schema: device}\n", ""),
        "schemas: []\ndatastores: []\n".to_owned(),
        "content_id: 1\ndatastores: []\n".to_owned(),
    ];
    for b in &bad {
        assert!(
            matches!(library(payload(b)), Err(ReplyError::Protocol(_))),
            "{b}"
        );
    }
    assert!(matches!(library(None), Err(ReplyError::Protocol(_))));
}

#[test]
fn a_module_payload_is_read_and_a_bad_one_is_a_protocol_error() {
    let t = module_text(payload("{name: a, text: \"module a {}\"}")).unwrap();
    assert_eq!(
        (t.name.as_str(), t.revision, t.text.as_str()),
        ("a", None, "module a {}")
    );
    for b in ["{name: a}", "{text: x}", "{name: a, text: [x]}"] {
        assert!(
            matches!(module_text(payload(b)), Err(ReplyError::Protocol(_))),
            "{b}"
        );
    }
    assert!(matches!(module_text(None), Err(ReplyError::Protocol(_))));
}

#[test]
fn the_names_of_modules_are_in_the_paths_and_not_in_the_values_that_the_program_gets() {
    let (l, addr) = listen("apply-modules");
    // The hub writes the module of a member that is of another module than the node above
    // it, and of each member at the first level.
    let new = Value::Map(vec![
        ("name".into(), Value::scalar("r1")),
        ("x:extra".into(), Value::scalar("e")),
    ]);
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        c.accept_requests(SHORT);
        c.send(&Message::Request {
            id: Some(6),
            from: Some("hub".into()),
            op: Operation::Apply {
                reg: 1,
                datastore: "running".into(),
                timeout_ms: 1000,
                changes: vec![op::Difference {
                    op: op::DifferenceOp::Created,
                    path: "/t:a".into(),
                    old: None,
                    new: Some(new),
                }],
                back: false,
            },
        });
        c
    });
    let mut p = again(&addr);
    let registration = Registration {
        handles: vec![Handle::Apply],
        ..owner_only()
    };
    p.register("running", "/", registration).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let change = loop {
        assert!(Instant::now() < end);
        let got = p.poll(Duration::from_millis(20)).unwrap();
        let found = got.into_iter().find_map(|i| match i {
            Incoming::Apply(c) => Some(c),
            _ => None,
        });
        if let Some(c) = found {
            break c;
        }
    };
    // the value has the names that a `get` gives
    let got = crate::Node::from_yaml(change.changes[0].new.as_deref().unwrap()).unwrap();
    let want = crate::Node::from_yaml("{name: r1, extra: e}").unwrap();
    assert_eq!(got.to_json(), want.to_json());
    // the paths are in the form of a notice
    let paths: Vec<&str> = change.changes.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(paths, ["/t:a"]);
    drop(hub.join().unwrap());
}

#[test]
fn a_content_of_a_datastore_with_a_schema_has_names_without_the_module() {
    let v = value_of("{'d:sys': {mtu: 1, 'x:rate': 2}}").unwrap();
    let text = content_yaml(&Some(v), true).unwrap();
    assert_eq!(
        value_of(&text).unwrap(),
        value_of("{sys: {mtu: 1, rate: 2}}").unwrap()
    );
}

#[test]
fn a_content_keeps_each_member_when_two_names_differ_only_in_the_module() {
    // two modules can give a member with the same name to one node
    let v = value_of("{'a:b': 1, 'c:b': 2, 'a:d': 3}").unwrap();
    let text = content_yaml(&Some(v), true).unwrap();
    let kept = value_of("{'a:b': 1, 'c:b': 2, d: 3}").unwrap();
    assert_eq!(value_of(&text).unwrap(), kept);
}

#[test]
fn a_content_of_a_datastore_without_a_schema_keeps_its_names() {
    // without a schema, `a:b` is a name, not a name with a module
    let v = value_of("{'a:b': 1, b: 2}").unwrap();
    let text = content_yaml(&Some(v.clone()), false).unwrap();
    assert_eq!(value_of(&text).unwrap(), v);
}

#[test]
fn the_reply_of_an_owner_registration_comes_when_its_copy_is_complete() {
    let (l, addr) = listen("copy-reply");
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let hub = std::thread::spawn(move || {
        let mut c = accept(&l);
        c.welcome();
        // the reply comes, and the content of now comes later
        let seen = c.accept_requests(SHORT);
        let [Operation::Register { reg, roles, .. }] = seen.as_slice() else {
            panic!("{seen:?}");
        };
        assert_eq!(roles, &[RegRole::Subscriber, RegRole::Owner]);
        let _ = wait.recv();
        c.send(&Message::Notify {
            reg: *reg,
            notice: Notice::Synced,
        });
        // a registration without the copy gets its reply at once
        assert_eq!(c.accept_requests(SHORT).len(), 1);
        let _ = wait.recv();
    });
    let mut p = Peer::connect(&addr, PeerOptions::new("p")).unwrap();
    let register = |registration| Request::Register {
        datastore: "main".into(),
        path: "/x".into(),
        registration,
    };
    let id = p.start(register(Registration::owner(0))).unwrap();
    // the hub accepted the registration, and the copy is not complete
    assert_eq!(p.poll(SHORT * 2).unwrap(), []);
    go.send(()).unwrap();
    let reply = Incoming::Reply {
        id,
        result: Ok(Answer::Done),
    };
    assert_eq!(until(&mut p, &reply), [reply]);
    let id = p.start(register(owner_only())).unwrap();
    let reply = Incoming::Reply {
        id,
        result: Ok(Answer::Done),
    };
    assert_eq!(until(&mut p, &reply), [reply]);
    go.send(()).unwrap();
    hub.join().unwrap();
}
