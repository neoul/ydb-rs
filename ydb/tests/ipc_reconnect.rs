//! A peer that connects again (docs/reconnect-design.md).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ydb::{
    DatastoreSpec, Error, HubOptions, HubServer, Incoming, Peer, PeerOptions, ReplyError, Request,
    SubOptions,
};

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
        datastores: vec![DatastoreSpec::owner("main")],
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
/// came with it.
#[track_caller]
fn until(p: &mut Peer, last: impl Fn(&Incoming) -> bool) -> Vec<Incoming> {
    let end = Instant::now() + Duration::from_secs(15);
    let mut seen = Vec::new();
    while Instant::now() < end {
        let events = p.poll(Duration::from_millis(20)).unwrap();
        let done = events.iter().any(&last);
        seen.extend(events);
        if done {
            return seen;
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
    q.claim("main", "/svc", 0, "stale").unwrap();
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
    not_connected(p.claim("main", "/a", 0, "stale"));
    not_connected(p.subscribe("main", "/a/**", SubOptions::default()));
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
    // q lost its claim record? No: the peer claims again
    until(&mut q, connected);
    assert_eq!(
        code(
            p.claim("main", "/svc", 0, "stale")
                .and_then(|()| p.merge("main", "/svc", "x: 1", false))
        ),
        "not_owner"
    );
}

#[test]
fn the_claims_and_the_subscriptions_are_there_again() {
    let addr = address();
    let dir = std::env::temp_dir().join(format!("ydb-reconnect-subs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let saved = || HubOptions {
        datastores: vec![DatastoreSpec {
            persist: Some(dir.clone()),
            ..DatastoreSpec::owner("main")
        }],
        ..HubOptions::default()
    };
    let hub = run(&addr, saved());
    let mut p = again(&addr, "p");
    p.claim("main", "/a", 3, "stale").unwrap();
    p.claim("main", "/gone", 0, "stale").unwrap();
    p.unclaim("main", "/gone").unwrap();
    {
        let mut w = peer(&addr, "w");
        w.claim("main", "/b", 0, "keep").unwrap();
        w.merge("main", "/b/k", "1", false).unwrap();
    }
    let first = p.subscribe("main", "/b/**", SubOptions::default()).unwrap();
    until(&mut p, |i| matches!(i, Incoming::Synced { .. }));
    let second = p
        .subscribe("main", "/b/**", SubOptions::no_initial())
        .unwrap();
    let ended = p.subscribe("main", "/b/**", SubOptions::default()).unwrap();
    until(&mut p, |i| matches!(i, Incoming::Synced { .. }));
    p.unsubscribe(ended).unwrap();
    drop(hub);
    until(&mut p, lost);

    let _hub = run(&addr, saved());
    // the subscription with the content of now gets it again
    let mut events = Vec::new();
    while !(events.iter().any(connected) && events.contains(&Incoming::Synced { sub: first })) {
        events.extend(until(&mut p, |_| true));
    }
    let content = Incoming::Change {
        sub: first,
        path: "/b".into(),
        yaml: Some("k: 1\n".into()),
    };
    assert!(events.contains(&content), "{events:?}");
    assert_eq!(events.len(), 3, "{events:?}");
    // the claim: with its priority, and not the one that was given up
    p.merge("main", "/a/x", "1", false).unwrap();
    let mut w = peer(&addr, "w");
    w.claim("main", "/a", 2, "stale").unwrap();
    assert_eq!(code(w.merge("main", "/a/x", "2", false)), "not_owner");
    w.claim("main", "/gone", 0, "stale").unwrap();
    w.merge("main", "/gone/x", "2", false).unwrap();
    // the two subscriptions have their numbers
    w.claim("main", "/b", 0, "keep").unwrap();
    w.merge("main", "/b/k", "2", false).unwrap();
    let mut subs = Vec::new();
    while subs.len() < 2 {
        for i in until(&mut p, |i| matches!(i, Incoming::Change { .. })) {
            match i {
                Incoming::Change { sub, path, .. } if path == "/b/k" => subs.push(sub),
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
fn a_claim_and_a_subscription_that_the_hub_refuses_are_told_and_not_tried_again() {
    let addr = address();
    let two = || HubOptions {
        datastores: vec![DatastoreSpec::owner("main"), DatastoreSpec::owner("more")],
        ..HubOptions::default()
    };
    let hub = run(&addr, two());
    let mut p = again(&addr, "p");
    p.claim("more", "/a", 0, "stale").unwrap();
    p.claim("main", "/a", 0, "stale").unwrap();
    p.subscribe("more", "/s/**", SubOptions::no_initial())
        .unwrap();
    drop(hub);
    until(&mut p, lost);
    let hub = run(&addr, owner());
    let events = until(&mut p, connected);
    let texts: Vec<&str> = events
        .iter()
        .filter_map(|i| match i {
            Incoming::Error { code, message } if code == "bad_value" => Some(&message[..]),
            _ => None,
        })
        .collect();
    assert_eq!((events.len(), texts.len()), (3, 2), "{events:?}");
    assert!(texts[0].contains("claim") && texts[0].contains("`/a`") && texts[0].contains("`more`"));
    assert!(texts[1].contains("subscription") && texts[1].contains("`/s/**`"));
    p.merge("main", "/a/x", "1", false).unwrap();
    drop(hub);
    until(&mut p, lost);
    // the datastore is there again, and the peer does not claim in it
    let _hub = run(&addr, two());
    assert_eq!(until(&mut p, connected), [Incoming::Connected]);
    assert_eq!(code(p.merge("more", "/a/x", "1", false)), "not_owner");
}

#[test]
fn the_data_of_a_provider_is_written_again_from_its_local_data() {
    for kept in [false, true] {
        let addr = address();
        let dir =
            std::env::temp_dir().join(format!("ydb-reconnect-data-{}-{kept}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let options = || HubOptions {
            datastores: vec![DatastoreSpec {
                persist: kept.then(|| dir.clone()),
                ..DatastoreSpec::owner("main")
            }],
            ..HubOptions::default()
        };
        let hub = run(&addr, options());
        let mut p = again(&addr, "p");
        p.claim("main", "/ifs", 0, "stale").unwrap();
        p.claim("main", "/none", 0, "stale").unwrap();
        p.claim("main", "/far", 0, "stale").unwrap();
        let local = p.subscribe("main", "/ifs/**", SubOptions::local()).unwrap();
        p.subscribe("main", "/none/**", SubOptions::local())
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
            |i| matches!(i, Incoming::Synced { sub } if *sub == local),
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
        // the peer does not hold the data of this claim, so the program writes it again
        let far = p.get("main", "/far/x").unwrap().yaml;
        assert_eq!(far.is_some(), kept);
        p.merge("main", "/far/x", "1", false).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn the_local_data_is_that_of_the_hub_if_another_provider_is_the_owner_now() {
    let addr = address();
    let hub = run(&addr, owner());
    let mut p = again(&addr, "p");
    p.claim("main", "/a", 0, "stale").unwrap();
    let local = p.subscribe("main", "/a/**", SubOptions::local()).unwrap();
    p.merge("main", "/a", "{x: 1, mine: 1}", false).unwrap();
    same(&mut p, "/a");
    drop(hub);
    until(&mut p, lost);
    let _hub = run(&addr, owner());
    // the peer tries only when the program polls it, so q is first
    let mut q = peer(&addr, "q");
    q.claim("main", "/a", 5, "stale").unwrap();
    q.merge("main", "/a/x", "2", false).unwrap();
    let events = until(
        &mut p,
        |i| matches!(i, Incoming::Synced { sub } if *sub == local),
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
