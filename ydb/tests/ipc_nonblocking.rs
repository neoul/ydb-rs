//! Requests of a peer that do not block (docs/nonblocking-design.md).

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ydb::{
    Answer, Edit, Error, Handle, HubOptions, HubServer, Incoming, IncomingCall, OnLost, Peer,
    PeerOptions, Registration, ReplyError, Request,
};

static N: AtomicUsize = AtomicUsize::new(0);

/// A hub in a thread that a test can stop for a moment.
struct Hub {
    addr: String,
    stop: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    fn start() -> Hub {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let addr = format!("unix-abstract://ydb-nb-test-{}-{n}", std::process::id());
        let mut server = HubServer::new(HubOptions::default()).unwrap();
        server.listen(&addr).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let pause = Arc::new(AtomicBool::new(false));
        let (s, p) = (stop.clone(), pause.clone());
        let thread = std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                if p.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                } else {
                    server.run_once(Some(Duration::from_millis(20))).unwrap();
                }
            }
        });
        Hub {
            addr,
            stop,
            pause,
            thread: Some(thread),
        }
    }

    fn peer(&self, name: &str) -> Peer {
        Peer::connect(&self.addr, PeerOptions::new(name)).unwrap()
    }

    /// The hub reads nothing until `resume`.
    fn pause(&self) {
        self.pause.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(60));
    }

    fn resume(&self) {
        self.pause.store(false, Ordering::SeqCst);
    }

    fn end(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.end();
    }
}

fn readable(fd: RawFd, timeout_ms: i32) -> bool {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one `pollfd` that lives for the call.
    unsafe { libc::poll(&mut p, 1, timeout_ms) == 1 }
}

thread_local! {
    /// What a `poll` gave and the test did not look at yet, for each peer.
    static KEPT: RefCell<HashMap<String, VecDeque<Incoming>>> = RefCell::default();
}

/// Wait on the fd, as an event loop does, until `want` accepts what arrived.
fn until<T>(peer: &mut Peer, mut want: impl FnMut(&Incoming) -> Option<T>) -> T {
    let id = peer.id().to_owned();
    let end = Instant::now() + Duration::from_secs(15);
    while Instant::now() < end {
        let found = KEPT.with_borrow_mut(|k| {
            let queue = k.entry(id.clone()).or_default();
            let (at, t) = queue
                .iter()
                .enumerate()
                .find_map(|(at, i)| want(i).map(|t| (at, t)))?;
            queue.remove(at);
            Some(t)
        });
        if let Some(t) = found {
            return t;
        }
        if readable(peer.fd(), 1000) {
            let got = peer.poll(Duration::ZERO).unwrap();
            KEPT.with_borrow_mut(|k| k.entry(id.clone()).or_default().extend(got));
        }
    }
    panic!("nothing arrived");
}

fn reply(peer: &mut Peer, id: u64) -> Result<Answer, ReplyError> {
    until(peer, |i| match i {
        Incoming::Reply {
            id: got, result, ..
        } if *got == id => Some(result.clone()),
        _ => None,
    })
}

fn next_call(peer: &mut Peer) -> IncomingCall {
    until(peer, |i| match i {
        Incoming::Call(c) => Some(c.clone()),
        _ => None,
    })
}

fn refused(r: Result<Answer, ReplyError>) -> String {
    match r {
        Err(ReplyError::Remote { code, .. }) => code,
        other => panic!("not refused by the hub: {other:?}"),
    }
}

fn get(path: &str) -> Request {
    Request::Get {
        datastore: "main".into(),
        path: path.into(),
        timeout: None,
        content: ydb::Nodes::All,
        metadata: false,
    }
}

fn call(path: &str, yaml: &str, timeout: Duration) -> Request {
    Request::Call {
        datastore: "main".into(),
        path: path.into(),
        yaml: Some(yaml.into()),
        timeout,
    }
}

fn add_owner(path: &str) -> Request {
    Request::Register {
        datastore: "main".into(),
        path: path.into(),
        registration: Registration {
            handles: vec![Handle::Call],
            ..Registration::owner(0)
        },
    }
}

fn merge(path: &str, yaml: &str) -> Request {
    Request::Edit {
        timeout: None,
        datastore: "main".into(),
        edits: vec![Edit::merge(path, yaml)],
        ignore: false,
        if_version: None,
        before: false,
    }
}

const LONG: Duration = Duration::from_secs(5);

#[test]
fn start_sends_and_the_reply_comes_from_poll() {
    let hub = Hub::start();
    let mut p = hub.peer("p");
    hub.pause();
    let begin = Instant::now();
    let id = p.start(get("/x")).unwrap();
    assert!(begin.elapsed() < Duration::from_millis(500));
    assert!(p.poll(Duration::ZERO).unwrap().is_empty());
    hub.resume();
    let Ok(Answer::Content(c)) = reply(&mut p, id) else {
        panic!("no content");
    };
    assert_eq!(c.yaml, None);
    assert!(!c.version.is_empty());
}

#[test]
fn each_request_gets_its_answer() {
    let hub = Hub::start();
    let mut p = hub.peer("p");
    let ids = [
        p.start(add_owner("/x")).unwrap(),
        p.start(merge("/x/y", "1")).unwrap(),
    ];
    for id in ids {
        assert_eq!(reply(&mut p, id), Ok(Answer::Done));
    }
    let id = p.start(get("/x/y")).unwrap();
    let Ok(Answer::Content(c)) = reply(&mut p, id) else {
        panic!("no content");
    };
    assert!(c.yaml.unwrap().starts_with('1'));
    let id = p.start(Request::ListPeers { name: None }).unwrap();
    let Ok(Answer::Peers(peers)) = reply(&mut p, id) else {
        panic!("no peers");
    };
    assert_eq!(peers[0].id, p.id());
    // the YANG library (docs/yang-library-design.md): this hub has no schema
    let id = p.start(Request::GetLibrary).unwrap();
    let Ok(Answer::Library(library)) = reply(&mut p, id) else {
        panic!("no library");
    };
    assert!(library.schemas.is_empty());
    assert_eq!(library.datastores[0].name, "main");
    let module = Request::GetModule {
        name: "none".into(),
        revision: None,
    };
    let id = p.start(module).unwrap();
    assert_eq!(refused(reply(&mut p, id)), "bad_value");

    let id = p
        .start(Request::Commit {
            timeout: None,
            datastore: "main".into(),
        })
        .unwrap();
    assert_eq!(refused(reply(&mut p, id)), "bad_value");
    let id = p
        .start(Request::Get {
            datastore: "nothing".into(),
            path: "/x".into(),
            timeout: None,
            content: ydb::Nodes::All,
            metadata: false,
        })
        .unwrap();
    assert_eq!(refused(reply(&mut p, id)), "bad_value");
}

#[test]
fn a_request_that_cannot_be_made_is_refused_at_once() {
    let hub = Hub::start();
    let mut p = hub.peer("p");
    assert!(matches!(p.start(merge("/x", "[")), Err(Error::Yaml(_))));
    // a registration without a role
    let bad = Request::Register {
        datastore: "main".into(),
        path: "/x".into(),
        registration: Registration::default(),
    };
    assert!(matches!(p.start(bad), Err(Error::InvalidValue(_))));
    assert!(p.poll(Duration::from_millis(100)).unwrap().is_empty());
}

#[test]
fn a_subscription_has_the_id_of_its_request() {
    let hub = Hub::start();
    let mut p = hub.peer("p");
    let sub = p
        .start(Request::Register {
            datastore: "main".into(),
            path: "/x/**".into(),
            registration: Registration::subscriber(),
        })
        .unwrap();
    assert_eq!(reply(&mut p, sub), Ok(Answer::Done));
    until(&mut p, |i| {
        (*i == Incoming::Synced { reg: sub }).then_some(())
    });
    let id = p.start(Request::Unregister { reg: sub }).unwrap();
    assert_eq!(reply(&mut p, id), Ok(Answer::Done));
    let id = p.start(Request::Unregister { reg: sub }).unwrap();
    assert_eq!(refused(reply(&mut p, id)), "bad_value");
}

#[test]
fn many_calls_wait_at_once_and_replies_come_in_any_order() {
    let hub = Hub::start();
    let mut owner = hub.peer("owner");
    let mut ui = hub.peer("ui");
    owner
        .register(
            "main",
            "/x",
            Registration {
                handles: vec![Handle::Call],
                ..Registration::owner(0)
            },
        )
        .unwrap();
    let a = ui.start(call("/x", "a", LONG)).unwrap();
    let b = ui.start(call("/x", "b", LONG)).unwrap();
    let first = next_call(&mut owner);
    let second = next_call(&mut owner);
    owner.respond(&second, Some("B")).unwrap();
    assert!(matches!(reply(&mut ui, b), Ok(Answer::Call(Some(y))) if y.starts_with('B')));
    owner.respond(&first, None).unwrap();
    assert_eq!(reply(&mut ui, a), Ok(Answer::Call(None)));
}

#[test]
fn a_peer_can_call_a_path_that_it_serves() {
    let hub = Hub::start();
    let mut p = hub.peer("p");
    p.register(
        "main",
        "/x",
        Registration {
            handles: vec![Handle::Call],
            ..Registration::owner(0)
        },
    )
    .unwrap();
    let id = p.start(call("/x", "q", LONG)).unwrap();
    let c = next_call(&mut p);
    p.respond(&c, Some("done")).unwrap();
    assert!(matches!(reply(&mut p, id), Ok(Answer::Call(Some(_)))));
}

#[test]
fn a_blocking_function_keeps_the_replies_of_other_requests() {
    let hub = Hub::start();
    let mut p = hub.peer("p");
    p.register("main", "/x", Registration::owner(0)).unwrap();
    let first = p.start(get("/x")).unwrap();
    p.merge("main", "/x/y", "1", false).unwrap();
    assert!(matches!(reply(&mut p, first), Ok(Answer::Content(_))));
}

#[test]
fn a_cancel_drops_a_call_and_tells_the_owner() {
    let hub = Hub::start();
    let mut owner = hub.peer("owner");
    let mut ui = hub.peer("ui");
    owner
        .register(
            "main",
            "/x",
            Registration {
                handles: vec![Handle::Call],
                ..Registration::owner(0)
            },
        )
        .unwrap();
    let id = ui.start(call("/x", "q", LONG)).unwrap();
    let c = next_call(&mut owner);
    ui.cancel(id).unwrap();
    until(&mut owner, |i| {
        matches!(i, Incoming::Cancelled { id: got, .. } if *got == id).then_some(())
    });
    owner.respond(&c, Some("late")).unwrap();
    assert!(ui.poll(Duration::from_millis(300)).unwrap().is_empty());
    // a second cancel, and a cancel of an id that was never used, do nothing
    ui.cancel(id).unwrap();
    ui.cancel(999).unwrap();
}

#[test]
fn a_cancel_drops_a_reply_that_waits_in_the_peer() {
    let hub = Hub::start();
    let mut p = hub.peer("p");
    p.register(
        "main",
        "/x",
        Registration {
            handles: vec![Handle::Call],
            ..Registration::owner(0)
        },
    )
    .unwrap();
    let id = p.start(call("/x", "q", LONG)).unwrap();
    let c = next_call(&mut p);
    p.respond(&c, Some("done")).unwrap();
    // a blocking function reads the reply of the call and keeps it
    p.get("main", "/x").unwrap();
    p.cancel(id).unwrap();
    assert!(p.poll(Duration::from_millis(200)).unwrap().is_empty());
}

#[test]
fn only_a_call_can_be_cancelled() {
    let hub = Hub::start();
    let mut p = hub.peer("p");
    let id = p.start(get("/x")).unwrap();
    assert!(matches!(p.cancel(id), Err(Error::InvalidValue(_))));
    assert!(matches!(reply(&mut p, id), Ok(Answer::Content(_))));
}

#[test]
fn a_request_without_a_reply_times_out_and_the_fd_tells() {
    let hub = Hub::start();
    let mut p = hub.peer("p");
    hub.pause();
    let begin = Instant::now();
    let id = p
        .start(call("/x", "q", Duration::from_millis(100)))
        .unwrap();
    assert_eq!(reply(&mut p, id), Err(ReplyError::Timeout));
    // the timeout of the call and 2 s for the hub to say so
    let took = begin.elapsed();
    assert!(
        took >= Duration::from_secs(2) && took < Duration::from_secs(5),
        "{took:?}"
    );
    hub.resume();
    // the reply of the hub comes late and is ignored
    assert!(p.poll(Duration::from_millis(300)).unwrap().is_empty());
}

#[test]
fn requests_fail_when_the_hub_goes_away() {
    let mut hub = Hub::start();
    let mut p = hub.peer("p");
    hub.pause();
    let a = p.start(get("/x")).unwrap();
    let b = p.start(get("/y")).unwrap();
    hub.end();
    let mut failed = Vec::new();
    let end = Instant::now() + Duration::from_secs(10);
    while failed.len() < 2 && Instant::now() < end {
        for i in p.poll(Duration::from_millis(100)).unwrap() {
            if let Incoming::Reply { id, result, .. } = i {
                assert!(
                    matches!(result, Err(ReplyError::NotConnected(_))),
                    "{result:?}"
                );
                failed.push(id);
            }
        }
    }
    failed.sort_unstable();
    assert_eq!(failed, [a, b]);
    assert!(matches!(p.start(get("/x")), Err(Error::NotConnected(_))));
    assert!(matches!(
        p.poll(Duration::ZERO),
        Err(Error::NotConnected(_))
    ));
}

#[test]
fn the_hub_refuses_more_than_its_limit_of_pending_calls() {
    let hub = Hub::start();
    let mut owner = hub.peer("owner");
    let mut ui = hub.peer("ui");
    owner
        .register(
            "main",
            "/x",
            Registration {
                handles: vec![Handle::Call],
                ..Registration::owner(0)
            },
        )
        .unwrap();
    let ids: Vec<u64> = (0..1025)
        .map(|_| ui.start(call("/x", "q", Duration::from_secs(30))).unwrap())
        .collect();
    assert_eq!(refused(reply(&mut ui, ids[1024])), "busy");
}

#[test]
fn start_does_not_wait_for_a_hub_that_does_not_read() {
    let hub = Hub::start();
    let mut p = hub.peer("p");
    p.register("main", "/x", Registration::owner(0)).unwrap();
    hub.pause();
    let big = format!("\"{}\"", "a".repeat(4 * 1024 * 1024));
    let begin = Instant::now();
    let id = p.start(merge("/x/y", &big)).unwrap();
    assert!(
        begin.elapsed() < Duration::from_secs(1),
        "{:?}",
        begin.elapsed()
    );
    hub.resume();
    // the fd tells when the socket takes more
    assert_eq!(reply(&mut p, id), Ok(Answer::Done));
}

#[test]
fn a_reply_is_not_lost_when_the_peer_is_dropped_at_once() {
    let hub = Hub::start();
    let mut owner = hub.peer("owner");
    let mut ui = hub.peer("ui");
    owner
        .register(
            "main",
            "/x",
            Registration {
                handles: vec![Handle::Call],
                on_lost: OnLost::Keep,
                ..Registration::owner(0)
            },
        )
        .unwrap();
    let id = ui.start(call("/x", "q", LONG)).unwrap();
    let c = next_call(&mut owner);
    hub.pause();
    let big = format!("\"{}\"", "a".repeat(4 * 1024 * 1024));
    owner.respond(&c, Some(&big)).unwrap();
    // the hub reads again while the drop waits
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            hub.resume();
        });
        drop(owner);
    });
    let Ok(Answer::Call(Some(y))) = reply(&mut ui, id) else {
        panic!("no reply");
    };
    assert!(y.len() > 4 * 1024 * 1024);
}

#[test]
fn poll_max_gives_at_most_max_and_the_fd_tells_of_the_rest() {
    let hub = Hub::start();
    let mut p = hub.peer("p");
    let ids: Vec<u64> = (0..3).map(|_| p.start(get("/x")).unwrap()).collect();
    assert!(readable(p.fd(), 5000));
    // let the three replies arrive in the socket
    std::thread::sleep(Duration::from_millis(200));
    let first = p.poll_max(Duration::ZERO, 1).unwrap();
    assert_eq!(first.len(), 1);
    assert!(readable(p.fd(), 0), "the fd tells that events wait");
    let rest = p.poll_max(Duration::from_secs(5), 10).unwrap();
    assert_eq!(rest.len(), 2);
    let got: Vec<u64> = first
        .iter()
        .chain(&rest)
        .map(|e| match e {
            Incoming::Reply { id, .. } => *id,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(got, ids);
}

#[test]
fn poll_max_refuses_zero() {
    let hub = Hub::start();
    let mut p = hub.peer("p");
    let e = p.poll_max(Duration::ZERO, 0).unwrap_err();
    assert!(matches!(e, Error::InvalidValue(_)), "{e:?}");
}

#[test]
fn a_full_send_queue_is_queue_full_and_the_peer_stays_connected() {
    let hub = Hub::start();
    let mut o = PeerOptions::new("p");
    o.send_queue = 4096;
    let mut p = Peer::connect(&hub.addr, o).unwrap();
    p.register("main", "/big", Registration::owner(0)).unwrap();
    // a request that is larger than the queue does not fit, whatever the socket takes
    let value = "v".repeat(8192);
    for e in [
        p.start(merge("/big/v", &value)).unwrap_err(),
        p.merge("main", "/big/v", &value, false).unwrap_err(),
    ] {
        assert!(matches!(e, Error::QueueFull(_)), "{e:?}");
        assert_eq!(e.code(), "queue_full");
        assert_eq!(e.error_tag(), "resource-denied");
    }
    // the connection is there
    p.merge("main", "/big/v", "small", false).unwrap();
    let id = p.start(get("/big")).unwrap();
    assert!(reply(&mut p, id).is_ok());
}

#[test]
fn a_send_queue_of_zero_is_refused() {
    let hub = Hub::start();
    let mut o = PeerOptions::new("p");
    o.send_queue = 0;
    let e = Peer::connect(&hub.addr, o).err().expect("refused");
    assert!(matches!(e, Error::InvalidValue(_)), "{e:?}");
}
