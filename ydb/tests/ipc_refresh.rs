//! A `get` that asks the provider for fresh data first (docs/pull-read-design.md).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use ydb::{Handle, HubOptions, HubServer, Incoming, Peer, PeerOptions, Registration};

static N: AtomicUsize = AtomicUsize::new(0);

struct Hub {
    addr: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    fn start() -> Hub {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let addr = format!(
            "unix-abstract://ydb-refresh-test-{}-{n}",
            std::process::id()
        );
        let mut server = HubServer::new(HubOptions::default()).unwrap();
        server.listen(&addr).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let thread = std::thread::spawn(move || server.run(&s2).unwrap());
        Hub {
            addr,
            stop,
            thread: Some(thread),
        }
    }

    fn peer(&self, name: &str) -> Peer {
        Peer::connect(&self.addr, PeerOptions::new(name)).unwrap()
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

/// A provider that answers `n` refreshes. Each one writes the counter `rx` with the number
/// of the refresh.
fn provider(mut p: Peer, n: u64) -> JoinHandle<(Peer, Vec<String>)> {
    std::thread::spawn(move || {
        let mut paths = Vec::new();
        for _ in 0..200 {
            for i in p.poll(Duration::from_millis(50)).unwrap() {
                if let Incoming::Refresh(r) = i {
                    paths.push(r.path.clone());
                    let yaml = format!("rx: {}", paths.len());
                    p.merge("main", "/stats", &yaml, false).unwrap();
                    p.respond(&r, None).unwrap();
                }
            }
            if paths.len() as u64 == n {
                break;
            }
        }
        (p, paths)
    })
}

#[test]
fn a_get_brings_fresh_data_from_the_provider() {
    let hub = Hub::start();
    let mut stats = hub.peer("stats");
    let every = Duration::from_secs(60);
    stats
        .register(
            "main",
            "/stats",
            Registration {
                handles: vec![Handle::Refresh],
                refresh: Some(every),
                ..Registration::owner(0)
            },
        )
        .unwrap();
    let t = provider(stats, 1);
    let mut ui = hub.peer("ui");
    let c = ui.get("main", "/stats").unwrap();
    assert_eq!(c.yaml.as_deref().map(str::trim), Some("rx: 1"));
    assert!(c.unrefreshed.is_empty());
    let (_, paths) = t.join().unwrap();
    assert_eq!(paths, ["/stats"]);
    // in the interval, the hub answers from its datastore
    let c = ui.get("main", "/stats").unwrap();
    assert_eq!(c.yaml.as_deref().map(str::trim), Some("rx: 1"));
}

#[test]
fn a_provider_that_does_not_answer_leaves_the_path_unrefreshed() {
    let hub = Hub::start();
    let mut stats = hub.peer("stats");
    let every = Duration::from_secs(60);
    stats
        .register(
            "main",
            "/stats",
            Registration {
                handles: vec![Handle::Refresh],
                refresh: Some(every),
                ..Registration::owner(0)
            },
        )
        .unwrap();
    stats.merge("main", "/stats", "rx: 7", false).unwrap();
    let mut ui = hub.peer("ui");
    let c = ui
        .get_within("main", "/stats", Duration::from_millis(200))
        .unwrap();
    assert_eq!(c.yaml.as_deref().map(str::trim), Some("rx: 7"));
    assert_eq!(c.unrefreshed, ["/stats"]);
    drop(stats);
}

#[test]
fn a_claim_without_refresh_is_not_asked() {
    let hub = Hub::start();
    let mut stats = hub.peer("stats");
    stats
        .register("main", "/stats", Registration::owner(0))
        .unwrap();
    stats.merge("main", "/stats", "rx: 3", false).unwrap();
    let mut ui = hub.peer("ui");
    let c = ui.get("main", "/stats").unwrap();
    assert_eq!(c.yaml.as_deref().map(str::trim), Some("rx: 3"));
    let got = stats.poll(Duration::from_millis(100)).unwrap();
    assert!(
        !got.iter().any(|i| matches!(i, Incoming::Refresh(_))),
        "{got:?}"
    );
}

#[test]
fn a_get_with_a_time_out_of_zero_is_refused() {
    let hub = Hub::start();
    let mut ui = hub.peer("ui");
    let e = ui.get_within("main", "/stats", Duration::ZERO).unwrap_err();
    assert!(e.to_string().contains("timeout"), "{e}");
}
