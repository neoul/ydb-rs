//! A peer that connects again (docs/reconnect-design.md).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// An owner registration of a program that can have copies: the peers of a test that own
/// one path are in one group.
fn copy(priority: i64) -> Registration {
    Registration {
        group: Some("copies".into()),
        ..Registration::owner(priority)
    }
}

use ydb::{
    DatastoreSpec, Edit, EditOptions, Error, Handle, HubOptions, HubServer, Incoming, OnLost,
    OwnerState, Peer, PeerOptions, Registration, ReplyError, Request, SchemaSpec,
};

mod support;
use support::{own, with_owner};

static N: AtomicUsize = AtomicUsize::new(0);

/// An address that no other test uses.
fn address() -> String {
    let n = N.fetch_add(1, Ordering::SeqCst);
    format!("unix-abstract://ydb-reconnect-{}-{n}", std::process::id())
}

/// A hub that runs until it is dropped.
struct Hub {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn run(addr: &str, options: HubOptions) -> Hub {
    let mut server = HubServer::new(options).unwrap();
    server.listen(addr).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    let thread = std::thread::spawn(move || {
        while !s.load(Ordering::SeqCst) {
            server.run_once(Some(Duration::from_millis(10))).unwrap();
        }
    });
    Hub {
        stop,
        thread: Some(thread),
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn owner() -> HubOptions {
    HubOptions {
        datastores: vec![DatastoreSpec::new("main")],
        ..HubOptions::default()
    }
}

fn peer(addr: &str, name: &str) -> Peer {
    Peer::connect(addr, PeerOptions::new(name)).unwrap()
}

/// A peer that connects again.
fn again(addr: &str, name: &str) -> Peer {
    let options = PeerOptions {
        reconnect: true,
        ..PeerOptions::new(name)
    };
    Peer::connect(addr, options).unwrap()
}

/// Poll until an event is `last`. All the events to that one come back, with those that
/// came with it. The peer answers each load in that time with the data that it held,
/// and these events are not in the result.
#[track_caller]
fn until(p: &mut Peer, last: impl Fn(&Incoming) -> bool) -> Vec<Incoming> {
    until_with(p, last, &mut Vec::new())
}

/// [`until`]. The warnings of the hub about the data of each load go to `warned`.
#[track_caller]
fn until_with(
    p: &mut Peer,
    last: impl Fn(&Incoming) -> bool,
    warned: &mut Vec<String>,
) -> Vec<Incoming> {
    let end = Instant::now() + Duration::from_secs(15);
    let mut seen = Vec::new();
    // the loads that have no result yet
    let mut open = 0;
    let mut done = false;
    while Instant::now() < end {
        let events = p.poll(Duration::from_millis(20)).unwrap();
        // A load can come in a later message than the event `last`. So the wait ends
        // with a poll that gives nothing.
        if done && open == 0 && events.is_empty() {
            return seen;
        }
        for i in events {
            match i {
                // The program gives back the data that the peer held before the loss.
                Incoming::Get(get) => {
                    p.respond_get(&get, get.held.as_deref()).unwrap();
                    open += 1;
                }
                Incoming::Loaded {
                    error, warnings, ..
                } => {
                    assert_eq!(error, None);
                    warned.extend(warnings);
                    open -= 1;
                }
                i => {
                    done |= last(&i);
                    seen.push(i);
                }
            }
        }
    }
    panic!("the event did not come: {seen:?}");
}

fn lost(i: &Incoming) -> bool {
    matches!(i, Incoming::Lost)
}

fn connected(i: &Incoming) -> bool {
    matches!(i, Incoming::Connected)
}

/// The failures of the restore in `events`. No `Connected` and no `Error` is with them.
fn failures(events: &[Incoming]) -> Vec<ydb::RestoreFailure> {
    let bad = |i: &Incoming| matches!(i, Incoming::Connected | Incoming::Error { .. });
    assert!(!events.iter().any(bad), "{events:?}");
    let mut all = Vec::new();
    for e in events {
        if let Incoming::RestoreFailed { failures } = e {
            assert!(all.is_empty(), "two events: {events:?}");
            all = failures.clone();
        }
    }
    all
}

fn restore_failed(i: &Incoming) -> bool {
    matches!(i, Incoming::RestoreFailed { .. })
}

fn not_connected<T: std::fmt::Debug>(r: Result<T, Error>) {
    assert!(matches!(r, Err(Error::NotConnected(_))), "{r:?}");
}

fn code<T: std::fmt::Debug>(r: Result<T, Error>) -> String {
    match r {
        Err(Error::Remote { code, .. }) => code,
        other => panic!("no error of the hub: {other:?}"),
    }
}

/// The local data of `p` at `path` is what the hub has there.
#[track_caller]
fn same(p: &mut Peer, path: &str) -> Option<String> {
    let hub = p.get("main", path).unwrap();
    let local = p.read("main", path).unwrap();
    assert_eq!(local.yaml, hub.yaml, "{path}");
    assert_eq!(local.stale, hub.stale, "{path}");
    hub.yaml
}

#[test]
fn without_the_option_a_peer_ends_with_its_connection() {
    let addr = address();
    let hub = run(&addr, owner());
    let mut p = peer(&addr, "p");
    assert!(p.connected());
    drop(hub);
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        match p.poll(Duration::from_millis(20)) {
            Ok(events) => assert!(!events.iter().any(lost), "{events:?}"),
            Err(e) => break not_connected::<()>(Err(e)),
        }
        assert!(Instant::now() < end);
    }
    assert!(!p.connected());
    let _hub = run(&addr, owner());
    not_connected(p.get("main", "/a"));
    not_connected(p.poll(Duration::from_millis(200)));
}

#[test]
fn a_peer_tells_that_the_connection_is_lost_and_that_it_is_there_again() {
    let addr = address();
    let hub = run(&addr, owner());
    let (mut p, mut q) = (again(&addr, "p"), again(&addr, "q"));
    let fd = p.fd();
    q.register(
        "main",
        "/svc",
        Registration {
            handles: vec![Handle::Call],
            ..Registration::owner(0)
        },
    )
    .unwrap();
    // a call that q does not answer
    let call = p
        .start(Request::Call {
            datastore: "main".into(),
            path: "/svc".into(),
            yaml: None,
            timeout: Duration::from_secs(60),
        })
        .unwrap();
    let asked = until(&mut q, |i| matches!(i, Incoming::Call(_)));
    let Some(Incoming::Call(asked)) = asked.last().cloned() else {
        unreachable!()
    };
    drop(hub);
    // the request that waits fails, then the event comes
    let events = until(&mut p, lost);
    assert!(
        matches!(&events[..], [Incoming::Reply { id, result: Err(ReplyError::NotConnected(_)) }, Incoming::Lost] if *id == call),
        "{events:?}"
    );
    assert!(!p.connected());
    not_connected(p.get("main", "/a"));
    not_connected(p.register(
        "main",
        "/a",
        Registration {
            handles: vec![Handle::Call],
            ..Registration::owner(0)
        },
    ));
    not_connected(p.register("main", "/a/**", Registration::subscriber()));
    assert_eq!(p.poll(Duration::from_millis(300)).unwrap(), []);
    // the call that q did not answer is cancelled
    let events = until(&mut q, lost);
    assert!(
        matches!(&events[..], [Incoming::Cancelled { from, id }, Incoming::Lost] if *from == asked.from && *id == asked.id),
        "{events:?}"
    );
    not_connected(q.respond(&asked, None));

    let _hub = run(&addr, owner());
    assert_eq!(until(&mut p, connected), [Incoming::Connected]);
    assert!(p.connected());
    assert_eq!(p.fd(), fd);
    assert_eq!(p.get("main", "/a").unwrap().yaml, None);
    // q has its owner registration again: a peer of another group is refused there
    until(&mut q, connected);
    assert_eq!(
        code(p.register(
            "main",
            "/svc",
            Registration {
                handles: vec![Handle::Call],
                ..Registration::owner(0)
            }
        )),
        "denied"
    );
}

#[test]
fn the_owners_and_the_subscriptions_are_there_again() {
    let addr = address();
    let dir = std::env::temp_dir().join(format!("ydb-reconnect-subs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let saved = || HubOptions {
        datastores: vec![DatastoreSpec {
            persist: Some(dir.clone()),
            ..DatastoreSpec::new("main")
        }],
        ..HubOptions::default()
    };
    let hub = run(&addr, saved());
    let mut p = again(&addr, "p");
    own(&mut p, "main", "/a", Registration::owner(3));
    let gone = own(&mut p, "main", "/gone", Registration::owner(0));
    p.unregister(gone).unwrap();
    {
        let mut w = peer(&addr, "w");
        w.register(
            "main",
            "/b",
            Registration {
                on_lost: OnLost::Keep,
                ..Registration::owner(0)
            },
        )
        .unwrap();
        w.merge("main", "/b/k", "1", false).unwrap();
    }
    let first = p
        .register("main", "/b/**", Registration::subscriber())
        .unwrap();
    until(&mut p, |i| matches!(i, Incoming::Synced { .. }));
    let second = p
        .register(
            "main",
            "/b/**",
            Registration {
                initial: false,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    let ended = p
        .register("main", "/b/**", Registration::subscriber())
        .unwrap();
    until(&mut p, |i| matches!(i, Incoming::Synced { .. }));
    p.unregister(ended).unwrap();
    drop(hub);
    until(&mut p, lost);

    let _hub = run(&addr, saved());
    // the subscription with the content of now gets it again, and the one without it gets
    // nothing: three events in all
    let mut events = Vec::new();
    while !(events.iter().any(connected) && events.contains(&Incoming::Synced { reg: first })) {
        events.extend(until(&mut p, |_| true));
    }
    let content = Incoming::Change {
        reg: first,
        path: "/b".into(),
        yaml: Some("k: 1\n".into()),
        more: false,
        cause: ydb::Cause::Request,
    };
    assert!(events.contains(&content), "{events:?}");
    assert_eq!(events.len(), 3, "{events:?}");
    // the owner registration: with its priority, and not the one that was given up
    p.merge("main", "/a/x", "1", false).unwrap();
    let mut w = peer(&addr, "w");
    // the path has its owner, which gets the write of another peer and refuses it
    let refused = with_owner(&mut p, false, || w.merge("main", "/a/x", "2", false));
    assert_eq!(code(refused), "denied");
    own(&mut w, "main", "/gone", Registration::owner(0));
    w.merge("main", "/gone/x", "2", false).unwrap();
    // the two subscriptions have their numbers
    w.register(
        "main",
        "/b",
        Registration {
            on_lost: OnLost::Keep,
            ..Registration::owner(0)
        },
    )
    .unwrap();
    w.merge("main", "/b/k", "2", false).unwrap();
    let mut subs = Vec::new();
    while subs.len() < 2 {
        for i in until(&mut p, |i| matches!(i, Incoming::Change { .. })) {
            match i {
                Incoming::Change { reg: sub, path, .. } if path == "/b/k" => subs.push(sub),
                other => panic!("{other:?}"),
            }
        }
    }
    subs.sort_unstable();
    assert_eq!(subs, [first, second]);
    assert_eq!(p.poll(Duration::from_millis(100)).unwrap(), []);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_owner_and_a_subscription_that_the_hub_refuses_are_told_and_not_tried_again() {
    let addr = address();
    let two = || HubOptions {
        datastores: vec![DatastoreSpec::new("main"), DatastoreSpec::new("more")],
        ..HubOptions::default()
    };
    let hub = run(&addr, two());
    let mut p = again(&addr, "p");
    own(&mut p, "more", "/a", Registration::owner(0));
    own(&mut p, "main", "/a", Registration::owner(0));
    p.register(
        "more",
        "/s/**",
        Registration {
            initial: false,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    drop(hub);
    until(&mut p, lost);
    let hub = run(&addr, owner());
    // one event with the two failures, and no `Connected`
    let events = until(&mut p, restore_failed);
    assert_eq!(events.len(), 1, "{events:?}");
    let found = failures(&events);
    let short: Vec<_> = found
        .iter()
        .map(|f| (f.reg, &f.datastore[..], &f.path[..], &f.code[..]))
        .collect();
    assert_eq!(
        short,
        [
            (1, "more", "/a", "bad_value"),
            (3, "more", "/s/**", "bad_value")
        ]
    );
    // the connection works
    assert!(p.connected());
    p.merge("main", "/a/x", "1", false).unwrap();
    drop(hub);
    until(&mut p, lost);
    // the datastore is there again, and the peer does not owner registration in it
    let _hub = run(&addr, two());
    assert_eq!(until(&mut p, connected), [Incoming::Connected]);
    assert_eq!(code(p.event("more", "/a", "x: 1")), "not_owner");
}

#[test]
fn the_data_of_an_owner_is_written_again_from_its_local_data() {
    for kept in [false, true] {
        let addr = address();
        let dir =
            std::env::temp_dir().join(format!("ydb-reconnect-data-{}-{kept}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let options = || HubOptions {
            datastores: vec![DatastoreSpec {
                persist: kept.then(|| dir.clone()),
                ..DatastoreSpec::new("main")
            }],
            ..HubOptions::default()
        };
        let hub = run(&addr, options());
        let mut p = again(&addr, "p");
        own(&mut p, "main", "/ifs", Registration::owner(0));
        own(&mut p, "main", "/none", Registration::owner(0));
        own(&mut p, "main", "/far", Registration::owner(0));
        let local = p
            .register(
                "main",
                "/ifs/**",
                Registration {
                    local: true,
                    ..Registration::subscriber()
                },
            )
            .unwrap();
        p.register(
            "main",
            "/none/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
        p.merge("main", "/ifs/if[name=e0]/mtu", "1500", false)
            .unwrap();
        p.merge(
            "main",
            "/ifs/if[name=e0]/addr[ip=10.0.0.1]/len",
            "24",
            false,
        )
        .unwrap();
        p.merge("main", "/ifs", "tag: !ydb!leaf-list [a, b]", false)
            .unwrap();
        p.merge("main", "/ifs/host", "r1", false).unwrap();
        p.merge("main", "/far/x", "1", false).unwrap();
        let before = same(&mut p, "/ifs");
        assert!(before.is_some());
        drop(hub);
        until(&mut p, lost);
        // the data stays, and it is stale
        let now = p.read("main", "/ifs").unwrap();
        assert_eq!(
            (now.yaml, &now.stale[..]),
            (before.clone(), &["/ifs".to_owned()][..])
        );

        let _hub = run(&addr, options());
        let events = until(
            &mut p,
            |i| matches!(i, Incoming::Synced { reg } if *reg == local),
        );
        assert!(
            !events.iter().any(|i| matches!(i, Incoming::Error { .. })),
            "{events:?}"
        );
        assert_eq!(same(&mut p, "/ifs"), before, "{kept}");
        assert_eq!(same(&mut p, "/none"), None);
        // the lists are lists: an entry merges by its key
        p.merge("main", "/ifs", "if: [{name: e0, mtu: 9000}]", false)
            .unwrap();
        let all = same(&mut p, "/ifs").unwrap();
        assert_eq!(all.matches("name: e0").count(), 1, "{all}");
        assert_eq!(
            same(&mut p, "/ifs/if[name=e0]/addr[ip=10.0.0.1]/len").as_deref(),
            Some("24\n")
        );
        // The peer does not hold the data of this owner registration, so the owner gave no
        // data at the load. The hub has none, also if it saved the data. The program
        // writes it again.
        let far = p.get("main", "/far/x").unwrap().yaml;
        assert_eq!(far, None, "{kept}");
        p.merge("main", "/far/x", "1", false).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_peer_on_tcp_connects_again_and_restores_its_data() {
    // a port that is free now
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("tcp://{}", free.local_addr().unwrap());
    drop(free);
    let hub = run(&addr, owner());
    let mut p = again(&addr, "p");
    own(&mut p, "main", "/ifs", Registration::owner(0));
    let local = p
        .register(
            "main",
            "/ifs/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    p.merge("main", "/ifs/if[name=e0]/mtu", "1500", false)
        .unwrap();
    let before = same(&mut p, "/ifs");
    drop(hub);
    until(&mut p, lost);
    // no hub listens: a try fails, and the function does not wait for it
    let start = Instant::now();
    assert_eq!(p.poll(Duration::from_millis(400)).unwrap(), []);
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
    p.merge("main", "/ifs/if[name=e0]/mtu", "9000", false)
        .unwrap();
    let _hub = run(&addr, owner());
    let events = until(
        &mut p,
        |i| matches!(i, Incoming::Synced { reg } if *reg == local),
    );
    assert!(
        !events.iter().any(|i| matches!(i, Incoming::Error { .. })),
        "{events:?}"
    );
    assert_ne!(same(&mut p, "/ifs"), before);
    assert_eq!(
        same(&mut p, "/ifs/if[name=e0]/mtu").as_deref(),
        Some("9000\n")
    );
}

#[test]
fn the_local_data_is_that_of_the_hub_if_another_owner_is_the_owner_now() {
    let addr = address();
    let hub = run(&addr, owner());
    let mut p = again(&addr, "p");
    own(&mut p, "main", "/a", copy(0));
    let local = p
        .register(
            "main",
            "/a/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    p.merge("main", "/a", "{x: 1, mine: 1}", false).unwrap();
    same(&mut p, "/a");
    drop(hub);
    until(&mut p, lost);
    let _hub = run(&addr, owner());
    // the peer tries only when the program polls it, so q is first
    let mut q = peer(&addr, "q");
    own(&mut q, "main", "/a", copy(5));
    q.merge("main", "/a/x", "2", false).unwrap();
    let events = until(
        &mut p,
        |i| matches!(i, Incoming::Synced { reg } if *reg == local),
    );
    assert!(
        !events.iter().any(|i| matches!(i, Incoming::Error { .. })),
        "{events:?}"
    );
    assert_eq!(same(&mut p, "/a").as_deref(), Some("x: 2\n"));
}

#[test]
fn a_try_that_fails_comes_again_later() {
    let addr = address();
    let hub = run(&addr, owner());
    let mut p = again(&addr, "p");
    drop(hub);
    until(&mut p, lost);
    // the fd tells the program when a try is due
    assert_eq!(p.poll(Duration::ZERO).unwrap(), []);
    let mut watch = libc::pollfd {
        fd: p.fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `watch` is one valid pollfd for the call.
    assert_eq!(unsafe { libc::poll(&mut watch, 1, 3000) }, 1);
    // no hub for a time longer than the first waits
    let end = Instant::now() + Duration::from_millis(900);
    while Instant::now() < end {
        assert_eq!(p.poll(Duration::from_millis(50)).unwrap(), []);
    }
    let start = Instant::now();
    let _hub = run(&addr, owner());
    until(&mut p, connected);
    // the wait doubles from 100 ms, so the next try is less than 1 s away
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
}

const MODULE: &str = "module dev { yang-version 1.1; namespace urn:dev; prefix d;
  container far { leaf x { type string; } }
  container ifs { leaf host { type string; }
    list if { key name; leaf name { type string; } leaf mtu { type uint16; } } } }";

/// The options of a hub with the module `module` for `main`, and with its `validate`.
fn with_module(dir: &std::path::Path, module: &str, validate: Option<&str>) -> HubOptions {
    std::fs::create_dir_all(dir).unwrap();
    let file = dir.join("dev.yang");
    std::fs::write(&file, module).unwrap();
    HubOptions {
        schemas: vec![SchemaSpec {
            name: "dev".into(),
            files: vec![file],
            search: vec![],
        }],
        datastores: vec![DatastoreSpec {
            schema: Some("dev".into()),
            // the tests of this file write the values in use, which are not complete
            validate: Some(validate.unwrap_or("syntax").to_owned()),
            ..DatastoreSpec::new("main")
        }],
        ..HubOptions::default()
    }
}

/// An owner with the owner registration `/ifs`, its data in the local tree, and no connection.
fn owner_without_connection(addr: &str, options: HubOptions) -> (Peer, u64) {
    let hub = run(addr, options);
    let mut p = again(addr, "p");
    own(&mut p, "main", "/ifs", Registration::owner(0));
    own(&mut p, "main", "/far", Registration::owner(0));
    let local = p
        .register(
            "main",
            "/ifs/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    p.merge("main", "/ifs/if[name=e0]/mtu", "1500", false)
        .unwrap();
    p.merge("main", "/ifs/host", "r1", false).unwrap();
    same(&mut p, "/ifs");
    drop(hub);
    until(&mut p, lost);
    (p, local)
}

fn read(p: &mut Peer, path: &str) -> Option<String> {
    p.read("main", path).unwrap().yaml
}

#[test]
fn a_write_without_a_connection_goes_into_the_local_data_and_then_to_the_hub() {
    for kept in [false, true] {
        let addr = address();
        let dir =
            std::env::temp_dir().join(format!("ydb-reconnect-write-{}-{kept}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let options = || HubOptions {
            datastores: vec![DatastoreSpec {
                persist: kept.then(|| dir.clone()),
                ..DatastoreSpec::new("main")
            }],
            ..HubOptions::default()
        };
        let (mut p, local) = owner_without_connection(&addr, options());
        p.merge("main", "/ifs/if[name=e0]/mtu", "9000", false)
            .unwrap();
        assert_eq!(
            read(&mut p, "/ifs/if[name=e0]/mtu").as_deref(),
            Some("9000\n")
        );
        p.merge("main", "/ifs/if[name=e1]/mtu", "1", false).unwrap();
        p.merge(
            "main",
            "/ifs",
            "{host: r2, if: [{name: e0, up: true}]}",
            false,
        )
        .unwrap();
        p.remove("main", "/ifs/nothing").unwrap();
        p.delete("main", "/ifs/host").unwrap();
        let edits = [
            Edit::create("/ifs/host", "r3"),
            Edit::replace("/ifs/if[name=e1]", "{name: e1, mtu: 2}"),
        ];
        p.edit("main", &edits, false).unwrap();
        // a request without a wait gets its reply from `poll`
        let id = p
            .start(Request::Edit {
                timeout: None,
                datastore: "main".into(),
                edits: vec![Edit::merge("/ifs/new", "tag: !ydb!leaf-list [a]")],
                ignore: false,
                if_version: None,
                before: false,
            })
            .unwrap();
        // the program gets no `change` for its writes
        let events = p.poll(Duration::ZERO).unwrap();
        assert!(
            matches!(&events[..], [Incoming::Reply { id: got, result: Ok(_) }] if *got == id),
            "{events:?}"
        );
        let all = read(&mut p, "/ifs").unwrap();
        assert_eq!(all.matches("name: e0").count(), 1, "{all}");
        for part in ["host: r3", "mtu: 9000", "up: \"true\"", "mtu: 2", "- a"] {
            assert!(all.contains(part), "{part} in {all}");
        }
        assert!(!p.connected());

        let _hub = run(&addr, options());
        let events = until(
            &mut p,
            |i| matches!(i, Incoming::Synced { reg } if *reg == local),
        );
        assert!(
            !events.iter().any(|i| matches!(i, Incoming::Error { .. })),
            "{events:?}"
        );
        assert_eq!(same(&mut p, "/ifs"), Some(all), "{kept}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_write_without_a_connection_that_the_peer_cannot_do_is_an_error() {
    let addr = address();
    let (mut p, _) = owner_without_connection(&addr, owner());
    let before = read(&mut p, "/ifs");
    // the peer does not hold the data of the path
    not_connected(p.merge("main", "/far/x", "1", false));
    not_connected(p.merge("main", "/other/x", "1", false));
    not_connected(p.merge("more", "/ifs/x", "1", false));
    let edits = [Edit::merge("/ifs/x", "1"), Edit::merge("/far/x", "1")];
    not_connected(p.edit("main", &edits, false));
    // the peer does not know the version of the hub
    not_connected(p.edit_if("main", "v1", &[Edit::merge("/ifs/x", "1")], false));
    // the peer does not know the datastore of the hub before the edit
    let before_edit = EditOptions {
        before: true,
        ..EditOptions::default()
    };
    not_connected(p.edit_with("main", &[Edit::merge("/ifs/x", "1")], &before_edit));
    // the checks that need no schema
    assert_eq!(
        code(p.edit("main", &[Edit::create("/ifs/host", "r9")], false)),
        "exists"
    );
    assert_eq!(code(p.delete("main", "/ifs/nothing")), "missing");
    assert_eq!(code(p.delete("main", "/ifs/if[name=e0]/name")), "invalid");
    // all the changes of an edit, or none
    let edits = [Edit::merge("/ifs/x", "1"), Edit::create("/ifs/host", "r9")];
    assert_eq!(code(p.edit("main", &edits, false)), "exists");
    // a sequence that the peer does not know as a list
    assert_eq!(
        code(p.merge("main", "/ifs", "routes: [{dst: a}]", false)),
        "bad_value"
    );
    assert_eq!(
        code(p.merge("main", "/ifs/if[name=e0]", "addr: [{ip: a}]", false)),
        "bad_value"
    );
    assert!(matches!(
        p.merge("main", "/ifs", "{", false),
        Err(Error::Yaml(_))
    ));
    assert_eq!(read(&mut p, "/ifs"), before);
    // each other request needs the hub
    not_connected(p.get("main", "/ifs"));
    not_connected(p.event("main", "/ifs", "x: 1"));
    not_connected(p.unregister(1));
    not_connected(
        p.register("main", "/more", Registration::owner(0))
            .map(|_| ()),
    );

    // a peer without the option does not write into its local data
    let hub = run(&addr, owner());
    let mut q = peer(&addr, "q");
    own(&mut q, "main", "/q", Registration::owner(0));
    q.register(
        "main",
        "/q/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    drop(hub);
    while q.poll(Duration::from_millis(20)).is_ok() {}
    not_connected(q.merge("main", "/q/x", "1", false));
    assert_eq!(q.read("main", "/q").unwrap().yaml, None);
}

#[test]
fn the_hub_warns_about_the_writes_of_the_time_without_a_connection() {
    let addr = address();
    let dir = std::env::temp_dir().join(format!("ydb-reconnect-schema-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // The peer checks the types. It has no `must`, so it takes a value that a hub with
    // `validate: full` refuses.
    let module = MODULE.replace("leaf mtu {", "leaf mtu { must \". >= 100\";");
    assert!(module != MODULE);
    let with_schema = |dir: &std::path::Path| with_module(dir, &module, Some("full"));
    let (mut p, local) = owner_without_connection(&addr, with_schema(&dir));
    p.merge("main", "/ifs/if[name=e0]/mtu", "50", false)
        .unwrap();
    p.merge("main", "/ifs/host", "r2", false).unwrap();
    let hub = run(&addr, with_schema(&dir));
    let mut warned = Vec::new();
    let synced = |i: &Incoming| matches!(i, Incoming::Synced { reg } if *reg == local);
    let events = until_with(&mut p, synced, &mut warned);
    assert!(events.iter().any(connected), "{events:?}");
    // The data of an owner is what its system has. The hub takes it, and it tells what the
    // full check finds as a warning (docs/owner-load-design.md).
    // The check is of all the datastore, after the load of each of the two registrations.
    let about = |w: &String| w.contains("must . >= 100");
    assert!(!warned.is_empty() && warned.iter().all(about), "{warned:?}");
    let now = same(&mut p, "/ifs").unwrap();
    assert!(now.contains("mtu: 50") && now.contains("host: r2"), "{now}");
    // the owner corrects its data
    p.merge("main", "/ifs/if[name=e0]/mtu", "1500", false)
        .unwrap();
    drop(hub);
    until(&mut p, lost);
    // writes that the schema accepts
    p.merge(
        "main",
        "/ifs",
        "{host: r3, if: [{name: e0, mtu: 9000}, {name: e1}]}",
        false,
    )
    .unwrap();
    let all = read(&mut p, "/ifs");
    let _hub = run(&addr, with_schema(&dir));
    let events = until(
        &mut p,
        |i| matches!(i, Incoming::Synced { reg } if *reg == local),
    );
    assert!(
        !events.iter().any(|i| matches!(i, Incoming::Error { .. })),
        "{events:?}"
    );
    assert_eq!(same(&mut p, "/ifs"), all);
    assert_eq!(
        same(&mut p, "/ifs/if[name=e0]/mtu").as_deref(),
        Some("9000\n")
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

fn owner_of(i: &Incoming, state: bool) -> bool {
    matches!(i, Incoming::Owner { datastore, path, state: s, .. }
        if datastore == "main" && path == "/svc" && (*s == OwnerState::First) == state)
}

#[test]
fn the_peer_of_a_group_that_connects_first_is_active_after_a_loss() {
    let addr = address();
    let hub = run(&addr, owner());
    let (mut primary, mut backup) = (again(&addr, "primary"), again(&addr, "backup"));
    own(&mut primary, "main", "/svc", copy(10));
    // the peer that waits gets no load
    backup.register("main", "/svc", copy(5)).unwrap();
    // the peer that came later learns that it is not the owner
    let told = until(&mut backup, |i| owner_of(i, false));
    assert_eq!(told.len(), 1, "{told:?}");
    primary.merge("main", "/svc/by", "primary", false).unwrap();
    // the write of the peer that waits goes to the active peer
    let refused = with_owner(&mut primary, false, || {
        backup.merge("main", "/svc/by", "backup", false)
    });
    assert_eq!(code(refused), "denied");
    drop(hub);
    until(&mut primary, lost);
    until(&mut backup, lost);

    // the backup connects first, so it is the active peer at the new hub
    let _hub = run(&addr, owner());
    let events = until(&mut backup, connected);
    assert!(
        !events.iter().any(|i| matches!(i, Incoming::Owner { .. })),
        "{events:?}"
    );
    backup.merge("main", "/svc/by", "backup", false).unwrap();
    // the primary waits, also with the higher priority
    let events = until(&mut primary, connected);
    assert!(events.iter().any(|i| owner_of(i, false)), "{events:?}");
    let refused = with_owner(&mut backup, false, || {
        primary.merge("main", "/svc/by", "primary", false)
    });
    assert_eq!(code(refused), "denied");
    assert_eq!(backup.poll(Duration::from_millis(100)).unwrap(), []);
    // it is active when the active peer is lost
    drop(backup);
    let told = until(&mut primary, |i| owner_of(i, true));
    assert_eq!(told.len(), 1, "{told:?}");
    primary.merge("main", "/svc/by", "primary", false).unwrap();
    let now = primary.get("main", "/svc/by").unwrap().yaml;
    assert_eq!(now.as_deref(), Some("primary\n"));
}

const TYPES: &str = "module dev { yang-version 1.1; namespace \"urn:dev\"; prefix dev;
  identity animal; identity cat { base animal; } identity plant;
  container far { leaf x { type string; } }
  container ifs { leaf host { type string { length \"1..4\"; pattern \"[a-z0-9]+\"; } }
    leaf kind { type identityref { base animal; } }
    leaf main { type leafref { path \"../if/mtu\"; } }
    leaf-list tag { type string { length \"2\"; } }
    list if { key name; leaf name { type string { length \"1..4\"; } }
      leaf mtu { type uint16 { range \"68..9000\" { error-app-tag bad-mtu; } } }
      leaf mode { type enumeration { enum access; enum trunk; } } } } }";

/// The code, the tag, the path and the app-tag of a refusal.
type Refusal = (String, Option<String>, Option<String>, Option<String>);

/// What a write gives: nothing, or its refusal.
fn result_of(r: Result<(), Error>) -> Option<Refusal> {
    match r {
        Ok(()) => None,
        Err(Error::Remote { code, detail, .. }) => {
            let d = detail.unwrap_or_default();
            Some((code, d.error_tag, d.error_path, d.error_app_tag))
        }
        Err(other) => panic!("{other}"),
    }
}

#[test]
fn a_write_without_a_connection_is_refused_as_the_hub_refuses_it() {
    let addr = address();
    let dir = std::env::temp_dir().join(format!("ydb-reconnect-subset-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let options = || with_module(&dir, TYPES, None);
    let hub = run(&addr, options());
    let mut p = again(&addr, "p");
    own(&mut p, "main", "/ifs", Registration::owner(0));
    let local = p
        .register(
            "main",
            "/ifs/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    let writes = [
        ("/ifs/host", "r1"),
        ("/ifs/host", "router"),
        ("/ifs/host", "R1"),
        ("/ifs/kind", "cat"),
        ("/ifs/kind", "dev:cat"),
        ("/ifs/kind", "plant"),
        ("/ifs/kind", "dog"),
        ("/ifs/tag", "[ab, cd]"),
        ("/ifs/tag", "[ab, cde]"),
        ("/ifs/if[name=e0]/mtu", "1500"),
        ("/ifs/if[name=e0]/mtu", "67"),
        ("/ifs/if[name=e0]/mtu", "much"),
        ("/ifs/if[name=e0]/mode", "trunk"),
        ("/ifs/if[name=e0]/mode", "hybrid"),
        ("/ifs/if[name=e0]/none", "1"),
        ("/ifs/if[name=much-too-long]/mtu", "1500"),
        ("/ifs/main", "9000"),
        ("/ifs/main", "9001"),
        ("/ifs", "{host: r2, if: [{name: e1, mtu: 100}]}"),
        ("/ifs", "{host: r2, if: [{name: e1, mtu: 1}]}"),
        ("/ifs", "{host: r2, none: 1}"),
        ("/ifs", "{if: 3}"),
    ];
    let run_all = |p: &mut Peer| -> Vec<_> {
        let all = writes.iter();
        all.map(|(path, yaml)| result_of(p.merge("main", path, yaml, false)))
            .collect()
    };
    let of_hub = run_all(&mut p);
    let refused = of_hub.iter().filter(|r| r.is_some()).count();
    assert_eq!(refused, 14, "{of_hub:?}");
    for r in of_hub.iter().flatten() {
        assert_eq!(r.0, "invalid", "{of_hub:?}");
    }
    assert!(of_hub
        .iter()
        .flatten()
        .any(|r| r.3.as_deref() == Some("bad-mtu")));
    same(&mut p, "/ifs");
    drop(hub);
    until(&mut p, lost);
    let of_peer = run_all(&mut p);
    for ((write, hub), peer) in writes.iter().zip(&of_hub).zip(&of_peer) {
        assert_eq!(peer, hub, "{write:?}");
    }
    // the hub takes all that the peer accepted
    let all = read(&mut p, "/ifs");
    let _hub = run(&addr, options());
    let events = until(
        &mut p,
        |i| matches!(i, Incoming::Synced { reg } if *reg == local),
    );
    assert!(
        !events.iter().any(|i| matches!(i, Incoming::Error { .. })),
        "{events:?}"
    );
    assert_eq!(same(&mut p, "/ifs"), all);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_subset_that_is_larger_than_a_message_comes_in_parts() {
    let addr = address();
    let dir = std::env::temp_dir().join(format!("ydb-reconnect-parts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let hub = run(&addr, with_module(&dir, TYPES, None));
    // the smallest `max_frame`: the subset of `/ifs/**` does not fit in one message
    let options = PeerOptions {
        reconnect: true,
        max_frame: 1024,
        ..PeerOptions::new("p")
    };
    let mut p = Peer::connect(&addr, options).unwrap();
    own(&mut p, "main", "/ifs", Registration::owner(0));
    p.register(
        "main",
        "/ifs/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    let writes = [
        ("/ifs/host", "r1"),
        ("/ifs/host", "router"),
        ("/ifs/kind", "cat"),
        ("/ifs/kind", "plant"),
        ("/ifs/tag", "[ab, cde]"),
        ("/ifs/if[name=e0]/mtu", "1500"),
        ("/ifs/if[name=e0]/mtu", "67"),
        ("/ifs/if[name=e0]/mode", "trunk"),
        ("/ifs/if[name=e0]/mode", "hybrid"),
        ("/ifs/if[name=e0]/none", "1"),
        ("/ifs/if[name=much-too-long]/mtu", "1500"),
        ("/ifs/main", "9001"),
    ];
    let run_all = |p: &mut Peer| -> Vec<_> {
        let all = writes.iter();
        all.map(|(path, yaml)| result_of(p.merge("main", path, yaml, false)))
            .collect()
    };
    let of_hub = run_all(&mut p);
    assert_eq!(
        of_hub.iter().filter(|r| r.is_some()).count(),
        8,
        "{of_hub:?}"
    );
    drop(hub);
    until(&mut p, lost);
    let of_peer = run_all(&mut p);
    for ((write, hub), peer) in writes.iter().zip(&of_hub).zip(&of_peer) {
        assert_eq!(peer, hub, "{write:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_peer_drops_its_subset_when_the_new_hub_has_no_schema() {
    let addr = address();
    let dir = std::env::temp_dir().join(format!("ydb-reconnect-nosubset-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let hub = run(&addr, with_module(&dir, TYPES, None));
    let mut p = again(&addr, "p");
    own(&mut p, "main", "/ifs", Registration::owner(0));
    let local = p
        .register(
            "main",
            "/ifs/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    p.merge("main", "/ifs/host", "r1", false).unwrap();
    same(&mut p, "/ifs");
    drop(hub);
    until(&mut p, lost);
    assert_eq!(
        code(p.merge("main", "/ifs/host", "router", false)),
        "invalid"
    );
    let hub = run(&addr, owner());
    until(
        &mut p,
        |i| matches!(i, Incoming::Synced { reg } if *reg == local),
    );
    drop(hub);
    until(&mut p, lost);
    p.merge("main", "/ifs/host", "router", false).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_write_without_a_connection_needs_a_subscription_that_holds_its_path() {
    // `ifs` is `dev:ifs` and is `wrong:ifs`, but `dev:ifs` is not `wrong:ifs`
    let addr = address();
    let dir = std::env::temp_dir().join(format!("ydb-reconnect-held-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let options = || with_module(&dir, MODULE, None);
    let hub = run(&addr, options());
    let mut p = again(&addr, "p");
    own(&mut p, "main", "/ifs", Registration::owner(0));
    let local = p
        .register(
            "main",
            "/dev:ifs/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    p.merge("main", "/ifs/host", "r1", false).unwrap();
    p.merge("main", "/ifs/if[name=e0]/mtu", "1500", false)
        .unwrap();
    same(&mut p, "/ifs");
    let before = read(&mut p, "/ifs");
    assert!(before.is_some());
    drop(hub);
    until(&mut p, lost);
    not_connected(p.merge("main", "/wrong:ifs/host", "r2", false));
    not_connected(p.merge("main", "/wrong:ifs/if[name=e0]/mtu", "70000", false));
    assert_eq!(read(&mut p, "/ifs"), before);
    // a path that the subscription holds works
    p.merge("main", "/dev:ifs/host", "r3", false).unwrap();
    p.merge("main", "/ifs/host", "r4", false).unwrap();
    // the hub has the data of the owner registration after the restore
    let _hub = run(&addr, options());
    let events = until(
        &mut p,
        |i| matches!(i, Incoming::Synced { reg } if *reg == local),
    );
    assert!(
        !events.iter().any(|i| matches!(i, Incoming::Error { .. })),
        "{events:?}"
    );
    assert_eq!(same(&mut p, "/ifs/host").as_deref(), Some("r4\n"));
    assert_eq!(
        same(&mut p, "/ifs/if[name=e0]/mtu").as_deref(),
        Some("1500\n")
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_hub_does_not_start_with_a_schema_that_nests_too_deep() {
    let dir = std::env::temp_dir().join(format!("ydb-reconnect-deep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let module = |depth: usize| {
        let mut text =
            String::from("module dev { yang-version 1.1; namespace urn:dev; prefix d;\n");
        for i in 0..depth {
            text.push_str(&format!("container c{i} {{ "));
        }
        text.push_str("leaf v { type uint8; }");
        text.push_str(&" }".repeat(depth + 1));
        text
    };
    let e = HubServer::new(with_module(&dir, &module(40), None))
        .err()
        .unwrap();
    assert!(e.to_string().contains("nests too deep"), "{e}");
    // a schema that is not too deep: the local subscription has its subset
    let addr = address();
    let hub = run(&addr, with_module(&dir, &module(28), None));
    let mut p = again(&addr, "p");
    own(&mut p, "main", "/c0", Registration::owner(0));
    p.register(
        "main",
        "/c0/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    drop(hub);
    until(&mut p, lost);
    let deep = format!(
        "/c{}/v",
        (0..28)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("/c")
    );
    p.merge("main", &deep, "7", false).unwrap();
    assert_eq!(code(p.merge("main", &deep, "much", false)), "invalid");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// One write of the comparison: the operation, the path and the value.
type Step = (&'static str, &'static str, &'static str);

/// The writes that the hub and a peer without a connection must answer in the same way.
const STEPS: &[Step] = &[
    ("merge", "/ifs/host", "r1"),
    ("merge", "/ifs/if[name=e0]/mtu", "1500"),
    // the keys of a path
    ("merge", "/ifs/if[nam=e0]/mtu", "1500"),
    ("merge", "/ifs/if[name=e0][x=1]/mtu", "1500"),
    ("merge", "/ifs/if[mtu=1500]/mode", "trunk"),
    ("merge", "/ifs/if[0]/mtu", "100"),
    ("merge", "/ifs/if[7]/mtu", "100"),
    ("merge", "/ifs/if/e0/mtu", "200"),
    ("merge", "/ifs/if/e3/mtu", "300"),
    ("merge", "/ifs/if/much-too-long/mtu", "300"),
    ("merge", "/ifs/if[name=e0]/name", "e0"),
    ("merge", "/ifs/if[name=e0]/name", "e9"),
    // the module of a name
    ("merge", "/dev:ifs/host", "r2"),
    ("merge", "/ifs/dev:host", "r3"),
    ("merge", "/ifs/wrong:host", "r4"),
    ("merge", "/ifs/if[name=e0]/dev:mtu", "1400"),
    // a value that is no data of its kind
    ("merge", "/ifs/host/x", "1"),
    ("merge", "/ifs/host", "{a: 1}"),
    ("merge", "/ifs/if[name=e0]", "3"),
    ("merge", "/ifs/tag", "ab"),
    ("merge", "/ifs/tag", "[cd]"),
    ("merge", "/ifs/tag", "abc"),
    ("merge", "/ifs/tag[0]", "zz"),
    // a list as a mapping
    ("merge", "/ifs", "{if: {e4: {mtu: 400}}}"),
    ("merge", "/ifs", "{if: {much-too-long: {mtu: 400}}}"),
    ("merge", "/ifs", "{if: {e5: {name: e6, mtu: 400}}}"),
    ("merge", "/ifs", "{if: [{mtu: 400}]}"),
    // a refused write leaves nothing
    ("merge", "/ifs/if[name=e7]/mtu", "1"),
    ("merge", "/ifs/if[name=e7]/none", "1"),
    // delete, remove, create, replace
    ("delete", "/ifs/if[name=e0]/name", ""),
    ("delete", "/ifs/if/e0/name", ""),
    ("remove", "/ifs/if[name=e0]/name", ""),
    ("remove", "/ifs/if/e0/name", ""),
    ("delete", "/ifs/if[name=much-too-long]", ""),
    ("remove", "/ifs/if[name=much-too-long]", ""),
    ("delete", "/ifs/if[nam=e0]", ""),
    ("delete", "/ifs/none", ""),
    ("remove", "/ifs/none", ""),
    ("delete", "/ifs/if[name=e3]/mtu", ""),
    ("delete", "/ifs/if[name=e3]/mtu", ""),
    ("create", "/ifs/host", "r5"),
    ("create", "/ifs/kind", "cat"),
    ("create", "/ifs/if[name=e8]/mtu", "1"),
    ("replace", "/ifs/if[name=e0]", "{mode: trunk}"),
    ("replace", "/ifs/if[name=e0]", "{name: e1, mode: trunk}"),
    ("replace", "/ifs/if[name=e0]", "{mode: none}"),
    ("replace", "/ifs/tag", "[xy, zz]"),
    ("delete", "/ifs/tag[0]", ""),
    ("delete", "/ifs/tag", ""),
    ("delete", "/ifs/if/e3", ""),
];

/// The answer to one write and the data after it.
fn step(p: &mut Peer, (op, path, yaml): Step, read: bool) -> (Option<Refusal>, Option<String>) {
    let edit = match op {
        "merge" => Edit::merge(path, yaml),
        "create" => Edit::create(path, yaml),
        "replace" => Edit::replace(path, yaml),
        "delete" => Edit::delete(path),
        _ => Edit::remove(path),
    };
    let answer = match p.edit("main", &[edit], false) {
        Err(Error::NotConnected(m)) => Some((format!("not connected: {m}"), None, None, None)),
        other => result_of(other),
    };
    let data = match read {
        true => p.read("main", "/ifs").unwrap().yaml,
        false => p.get("main", "/ifs").unwrap().yaml,
    };
    (answer, data)
}

/// The writes for a datastore without a schema. The peer has no subset there.
const PLAIN_STEPS: &[Step] = &[
    ("merge", "/ifs/host", "r1"),
    ("merge", "/ifs/if[name=e0]/mtu", "1500"),
    ("merge", "/ifs/if[name=e0]/name", "e9"),
    ("merge", "/ifs/if[nam=e0]/mtu", "1500"),
    ("merge", "/ifs/host/x", "1"),
    ("merge", "/ifs/if[name=e1]", "{mtu: 9}"),
    ("create", "/ifs/host", "r5"),
    ("create", "/ifs/kind", "cat"),
    ("delete", "/ifs/none", ""),
    ("remove", "/ifs/none", ""),
    ("delete", "/ifs/kind", ""),
    ("delete", "/ifs/kind", ""),
    ("delete", "/ifs/if[name=e0]/mtu", ""),
    ("replace", "/ifs/if[name=e1]", "{mode: trunk}"),
    ("replace", "/ifs/host", "r6"),
    ("delete", "/ifs/if[name=e1]", ""),
    ("delete", "/ifs/if[name=e1]", ""),
];

#[test]
fn without_a_schema_the_hub_and_a_peer_without_a_connection_give_the_same_answers() {
    let addr = address();
    let hub = run(&addr, owner());
    let mut p = again(&addr, "p");
    own(&mut p, "main", "/ifs", Registration::owner(0));
    let of_hub: Vec<_> = PLAIN_STEPS
        .iter()
        .map(|s| step(&mut p, *s, false))
        .collect();
    assert!(
        of_hub.iter().filter(|r| r.0.is_some()).count() >= 6,
        "{of_hub:?}"
    );
    p.remove("main", "/ifs").unwrap();
    p.register(
        "main",
        "/ifs/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    drop(hub);
    until(&mut p, lost);
    let of_peer: Vec<_> = PLAIN_STEPS.iter().map(|s| step(&mut p, *s, true)).collect();
    let mut wrong = Vec::new();
    for ((s, hub), peer) in PLAIN_STEPS.iter().zip(&of_hub).zip(&of_peer) {
        if hub != peer {
            wrong.push(format!("{s:?}\n  hub:  {hub:?}\n  peer: {peer:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn the_hub_and_a_peer_without_a_connection_answer_each_write_in_the_same_way() {
    let addr = address();
    let dir = std::env::temp_dir().join(format!("ydb-reconnect-steps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let options = || with_module(&dir, TYPES, None);
    let hub = run(&addr, options());
    let mut p = again(&addr, "p");
    own(&mut p, "main", "/ifs", Registration::owner(0));
    let of_hub: Vec<_> = STEPS.iter().map(|s| step(&mut p, *s, false)).collect();
    p.remove("main", "/ifs").unwrap();
    let local = p
        .register(
            "main",
            "/ifs/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    assert!(local > 0);
    drop(hub);
    until(&mut p, lost);
    let of_peer: Vec<_> = STEPS.iter().map(|s| step(&mut p, *s, true)).collect();
    let mut wrong = Vec::new();
    for ((s, hub), peer) in STEPS.iter().zip(&of_hub).zip(&of_peer) {
        if hub != peer {
            wrong.push(format!("{s:?}\n  hub:  {hub:?}\n  peer: {peer:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_value_of_a_leaf_list_that_comes_alone_is_one_more_value_in_the_local_data() {
    let addr = address();
    let dir = std::env::temp_dir().join(format!("ydb-reconnect-ll-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let options = || with_module(&dir, TYPES, None);
    let hub = run(&addr, options());
    let mut p = again(&addr, "p");
    own(&mut p, "main", "/ifs", Registration::owner(0));
    let local = p
        .register(
            "main",
            "/ifs/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    p.merge("main", "/ifs/tag", "ab", false).unwrap();
    p.merge("main", "/ifs/tag", "cd", false).unwrap();
    assert_eq!(same(&mut p, "/ifs/tag").as_deref(), Some("\n- ab\n- cd\n"));
    // the hub has the two values after the restore
    drop(hub);
    until(&mut p, lost);
    p.merge("main", "/ifs/tag", "ef", false).unwrap();
    let _hub = run(&addr, options());
    until(
        &mut p,
        |i| matches!(i, Incoming::Synced { reg } if *reg == local),
    );
    assert_eq!(
        same(&mut p, "/ifs/tag").as_deref(),
        Some("\n- ab\n- cd\n- ef\n")
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn each_registration_is_there_again_with_its_number() {
    let addr = address();
    let hub = run(&addr, owner());
    let mut p = again(&addr, "p");
    let both = Registration {
        subscriber: true,
        ..Registration::owner(0)
    };
    let own = p.register("main", "/svc", both).unwrap();
    let watch = p
        .register("main", "/other/**", Registration::subscriber())
        .unwrap();
    until(&mut p, |i| *i == Incoming::Synced { reg: watch });
    drop(hub);
    until(&mut p, lost);
    let _hub = run(&addr, owner());
    until(&mut p, connected);
    // the peer is the owner again, and its change comes with the same number
    p.merge("main", "/svc/x", "1", false).unwrap();
    until(
        &mut p,
        |i| matches!(i, Incoming::Change { reg, yaml: Some(_), .. } if *reg == own),
    );
    let mut q = peer(&addr, "q");
    support::own(&mut q, "main", "/other", Registration::owner(0));
    q.merge("main", "/other/y", "2", false).unwrap();
    until(
        &mut p,
        |i| matches!(i, Incoming::Change { reg, yaml: Some(_), .. } if *reg == watch),
    );
    // the numbers that the program holds end the registrations
    p.unregister(own).unwrap();
    p.unregister(watch).unwrap();
    assert_eq!(code(p.event("main", "/svc", "x: 2")), "not_owner");
    assert_eq!(code(p.unregister(own)), "bad_value");
    // a new registration does not get a number that was in use
    let new = support::own(&mut p, "main", "/svc", Registration::owner(0));
    assert!(new != own && new != watch, "{new}");
}

#[test]
fn one_registration_with_the_two_roles_and_local_data_is_restored() {
    let addr = address();
    let hub = run(&addr, owner());
    let mut p = again(&addr, "p");
    let both = Registration {
        subscriber: true,
        local: true,
        ..Registration::owner(0)
    };
    let own = p.register("main", "/svc", both).unwrap();
    p.merge("main", "/svc/x", "1", false).unwrap();
    until(
        &mut p,
        |i| matches!(i, Incoming::Change { reg, .. } if *reg == own),
    );
    drop(hub);
    until(&mut p, lost);
    // the peer holds the data of its owner registration, so it can write without the hub
    p.merge("main", "/svc/x", "2", false).unwrap();
    let _hub = run(&addr, owner());
    until(&mut p, connected);
    let local = p.read("main", "/svc").unwrap();
    assert!(format!("{local:?}").contains("x: 2"), "{local:?}");
    let mut q = peer(&addr, "q");
    let stored = q.get("main", "/svc").unwrap();
    assert!(format!("{stored:?}").contains("x: 2"), "{stored:?}");
    // the peer is the owner again: it gets the write of another peer
    let refused = with_owner(&mut p, false, || q.merge("main", "/svc/x", "3", false));
    assert_eq!(code(refused), "denied");
}

#[test]
fn two_local_subscriptions_with_the_same_data_have_the_data_of_the_new_hub() {
    let addr = address();
    let hub = run(&addr, owner());
    let mut ui = again(&addr, "ui");
    let local = || Registration {
        local: true,
        ..Registration::subscriber()
    };
    {
        let mut p = peer(&addr, "p");
        p.merge("main", "/a", "{b: {c: 1}, x: 1}", false).unwrap();
        ui.register("main", "/a/**", local()).unwrap();
        ui.register("main", "/a/b", local()).unwrap();
    }
    let kept = ui.read("main", "/a/b/c").unwrap();
    assert_eq!(kept.yaml.as_deref(), Some("1\n"));
    drop(hub);
    until(&mut ui, lost);
    // the new hub has other data: the old data goes away, also where the two meet
    let _hub = run(&addr, owner());
    let mut p = peer(&addr, "p");
    p.merge("main", "/a/b/d", "2", false).unwrap();
    until(&mut ui, connected);
    for path in ["/a", "/a/b", "/a/b/c", "/a/b/d"] {
        let hub = ui.get("main", path).unwrap();
        let local = ui.read("main", path).unwrap();
        assert_eq!(local.yaml, hub.yaml, "{path}");
    }
    assert_eq!(ui.read("main", "/a/b/c").unwrap().yaml, None);
}

#[test]
fn the_copy_of_an_owner_is_not_written_again_after_the_peer_connects_again() {
    let addr = address();
    let hub = run(&addr, owner());
    let mut p = again(&addr, "p");
    own(&mut p, "main", "/a", Registration::owner(0));
    p.merge("main", "/a/x", "1", false).unwrap();
    assert!(p.read("main", "/a/x").unwrap().yaml.is_some());
    drop(hub);
    until(&mut p, lost);
    // a write without a connection needs a subscription of the program
    not_connected(p.merge("main", "/a/x", "2", false));

    let _hub = run(&addr, owner());
    until(&mut p, connected);
    // the new hub has no data, and the peer did not write its copy there
    assert_eq!(p.get("main", "/a").unwrap().yaml, None);
    assert_eq!(same(&mut p, "/a"), None);
    // the peer is the owner again
    p.merge("main", "/a/x", "3", false).unwrap();
}
