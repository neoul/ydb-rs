//! End-to-end IPC tests over real sockets.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ydb::Ydb;

fn pump(dbs: &mut [&mut Ydb], mut done: impl FnMut(&mut [&mut Ydb]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done(dbs) {
        assert!(Instant::now() < deadline, "condition not reached in time");
        for db in dbs.iter_mut() {
            db.serve(Some(Duration::from_millis(5))).unwrap();
        }
    }
}

/// Run a publisher in its own thread so that blocking calls (`sync`) in
/// subscribers get answered.
fn spawn_publisher(
    addr: String,
    setup: impl FnOnce(&mut Ydb) + Send + 'static,
) -> (Arc<AtomicBool>, thread::JoinHandle<Ydb>) {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let h = thread::spawn(move || {
        let mut p = Ydb::new("pub");
        p.set_id("pub");
        setup(&mut p);
        p.connect(&addr, "pub").unwrap();
        tx.send(()).unwrap();
        while !s.load(Ordering::Relaxed) {
            p.serve(Some(Duration::from_millis(5))).unwrap();
        }
        p
    });
    rx.recv().unwrap();
    (stop, h)
}

fn sub(id: &str, addr: &str, flags: &str) -> Ydb {
    let mut s = Ydb::new(id);
    s.set_id(id);
    s.connect(addr, flags).unwrap();
    s
}

fn scenario(addr: &str) {
    let (stop, h) = spawn_publisher(addr.to_owned(), |p| {
        p.write("system:\n  hostname: box\n").unwrap();
        let mut n = 0;
        p.on_read("/stats", move |_| {
            n += 1;
            Some(format!("rx: {n}\n"))
        })
        .unwrap();
    });

    let mut w = sub("w", addr, "sub:w");
    let mut r = sub("r", addr, "sub");

    // Both subscribers receive the publisher's data.
    pump(&mut [&mut w, &mut r], |d| {
        d.iter_mut()
            .all(|x| x.root().at(".system.hostname").is_some())
    });
    assert_eq!(
        r.root().at(".system.hostname").unwrap().origin(),
        Some("pub")
    );
    assert_eq!(r.peers()[0].name, "pub");

    // A writable subscriber's change reaches the publisher and other subscribers.
    w.set(".system.fan[+].speed", "100").unwrap();
    pump(&mut [&mut w, &mut r], |d| {
        d[1].root().at(".system.fan[0].speed").is_some()
    });
    assert_eq!(
        r.root().at(".system.fan[0].speed").unwrap().origin(),
        Some("w")
    );

    // A read-only subscriber's change stays local.
    r.set(".local", "x").unwrap();

    // sync runs the publisher's read hook and brings the result back.
    r.sync("/stats").unwrap();
    assert_eq!(r.root().at(".stats.rx").and_then(|n| n.as_str()), Some("1"));

    // Whisper: r asks the owner of .system.fan (w) to change it.
    r.whisper_write(".system.fan[0].speed = 120").unwrap();
    pump(&mut [&mut w, &mut r], |d| {
        d.iter()
            .all(|x| x.root().at(".system.fan[0].speed").and_then(|n| n.as_str()) == Some("120"))
    });

    // Deletes propagate.
    w.remove(".system.fan").unwrap();
    pump(&mut [&mut w, &mut r], |d| {
        d[1].root().at(".system.fan").is_none()
    });

    // sync-before-read subscriber sees fresh hook data on every read.
    let mut s = sub("s", addr, "sub:s");
    let first: u32 = s.read(".stats.rx").unwrap();
    let second: u32 = s.read(".stats.rx").unwrap();
    assert!(second > first);

    w.flush().unwrap();
    r.disconnect(addr).unwrap();
    assert!(!r.is_connected());
    stop.store(true, Ordering::Relaxed);
    let p = h.join().unwrap();
    assert!(p.root().at(".local").is_none());
    assert!(p.root().at(".system.fan").is_none());
    assert_eq!(
        p.root().at(".system.hostname").unwrap().as_str(),
        Some("box")
    );
}

#[test]
fn abstract_socket() {
    scenario(&format!("uss://ydb-test-{}", std::process::id()));
}

#[test]
fn unix_socket_file() {
    let path = std::env::temp_dir().join(format!("ydb-test-{}.sock", std::process::id()));
    scenario(&format!("us://{}", path.display()));
    assert!(
        !path.exists(),
        "socket file is removed when the publisher closes"
    );
}

#[test]
fn tcp() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    scenario(&format!("tcp://127.0.0.1:{port}"));
}

#[test]
fn writable_subscriber_brings_its_data() {
    let addr = format!("uss://ydb-test-own-{}", std::process::id());
    let (stop, h) = spawn_publisher(addr.clone(), |_| {});
    let mut w = Ydb::new("w2");
    w.set_id("w2");
    w.write("agent:\n  state: up\n").unwrap();
    w.connect(&addr, "sub:w").unwrap();
    w.flush().unwrap();
    let mut r = sub("r2", &addr, "sub");
    pump(&mut [&mut r], |d| d[0].root().at(".agent.state").is_some());
    assert_eq!(r.root().at(".agent.state").unwrap().origin(), Some("w2"));
    assert!(w.connect(&addr, "sub").is_err(), "same address twice");
    stop.store(true, Ordering::Relaxed);
    h.join().unwrap();
}
