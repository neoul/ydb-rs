//! Measurements of a hub under load (docs/hub-threads-design.md). They are not checks.
//!
//! ```sh
//! cargo test --release -p ydb --test hub_load -- --ignored --nocapture --test-threads 1
//! ```
//!
//! The environment sets the options of the hub (`HubServer::new` reads it):
//! `YDB_HUB_IO_THREADS` (a number) and `YDB_HUB_PERSIST_THREAD` (`1` or `nowait`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ydb::{DatastoreSpec, HubOptions, HubServer, Incoming, Peer, PeerOptions, Registration};

static N: AtomicUsize = AtomicUsize::new(0);

struct Hub {
    addr: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    dir: Option<std::path::PathBuf>,
}

/// The options of the hub from the environment, as text for the report.
fn mode() -> String {
    let get = |name: &str| std::env::var(name).unwrap_or_else(|_| "0".into());
    format!(
        "io_threads={} persist_thread={}",
        get("YDB_HUB_IO_THREADS"),
        get("YDB_HUB_PERSIST_THREAD")
    )
}

impl Hub {
    /// A hub with the datastore `main`. With `persist`, the datastore is saved.
    fn start(persist: bool) -> Hub {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let addr = format!("unix-abstract://ydb-load-{}-{n}", std::process::id());
        let dir = persist.then(|| {
            let dir = std::env::temp_dir().join(format!("ydb-load-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            dir
        });
        let options = HubOptions {
            datastores: vec![DatastoreSpec {
                persist: dir.clone(),
                ..DatastoreSpec::owner("main")
            }],
            ..HubOptions::default()
        };
        let mut server = HubServer::new(options).unwrap();
        server.listen(&addr).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let thread = std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                server.run_once(Some(Duration::from_millis(20))).unwrap();
            }
        });
        Hub {
            addr,
            stop,
            thread: Some(thread),
            dir,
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
        if let Some(dir) = &self.dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// A subscriber of all that counts its `change` events on a thread, until `want` came.
fn subscriber(hub: &Hub, name: &str, want: usize) -> JoinHandle<Duration> {
    let mut p = hub.peer(name);
    p.register("main", "/**", Registration::subscriber())
        .unwrap();
    std::thread::spawn(move || {
        let start = Instant::now();
        let mut got = 0;
        while got < want {
            for i in p.poll(Duration::from_millis(100)).unwrap() {
                got += usize::from(matches!(i, Incoming::Change { .. }));
            }
            assert!(
                start.elapsed() < Duration::from_secs(300),
                "{got} of {want}"
            );
        }
        start.elapsed()
    })
}

/// `writers` providers write `edits` values each, at the same time. `payload` gives the
/// path below the owner registration and the YAML of the write number `i`. The time is that of the
/// slowest writer.
fn write_all(
    hub: &Hub,
    writers: usize,
    edits: usize,
    payload: impl Fn(usize) -> (String, String) + Send + Sync + 'static,
) -> Duration {
    let payload = Arc::new(payload);
    let gate = Arc::new(Barrier::new(writers + 1));
    let threads: Vec<_> = (0..writers)
        .map(|w| {
            let mut p = hub.peer(&format!("w{w}"));
            p.register("main", &format!("/w{w}"), Registration::owner(0))
                .unwrap();
            let (gate, payload) = (gate.clone(), payload.clone());
            std::thread::spawn(move || {
                gate.wait();
                for i in 0..edits {
                    let (below, yaml) = payload(i);
                    p.merge("main", &format!("/w{w}{below}"), &yaml, false)
                        .unwrap();
                }
            })
        })
        .collect();
    gate.wait();
    let start = Instant::now();
    for t in threads {
        t.join().unwrap();
    }
    start.elapsed()
}

fn rate(count: usize, time: Duration) -> String {
    format!("{:>9.0}/s", count as f64 / time.as_secs_f64())
}

/// Small writes of some providers, with some subscribers of all.
fn small_writes(label: &str, persist: bool, writers: usize, edits: usize, subscribers: usize) {
    let hub = Hub::start(persist);
    let subs: Vec<_> = (0..subscribers)
        .map(|s| subscriber(&hub, &format!("s{s}"), writers * edits))
        .collect();
    let time = write_all(&hub, writers, edits, |i| {
        (format!("/k{}", i % 100), i.to_string())
    });
    let told: Vec<Duration> = subs.into_iter().map(|s| s.join().unwrap()).collect();
    let last = told.into_iter().max().unwrap_or_default();
    println!(
        "{label:<34} {writers:>2} writers {subscribers:>3} subscribers: {} edits, all told after {last:.2?}",
        rate(writers * edits, time)
    );
}

#[test]
#[ignore = "a measurement, not a check"]
fn measure_small_writes() {
    println!("-- small writes ({})", mode());
    small_writes("one writer", false, 1, 20_000, 0);
    small_writes("one writer, subscribers", false, 1, 20_000, 4);
    small_writes("writers", false, 8, 5_000, 0);
    small_writes("writers, subscribers", false, 8, 5_000, 4);
    small_writes("one writer, many subscribers", false, 1, 2_000, 200);
}

#[test]
#[ignore = "a measurement, not a check"]
fn measure_saved_writes() {
    println!("-- small writes of a saved datastore ({})", mode());
    small_writes("one writer, saved", true, 1, 1_000, 0);
    small_writes("writers, saved", true, 8, 500, 0);
    small_writes("writers, subscribers, saved", true, 8, 500, 4);
    small_writes("many writers, saved", true, 32, 200, 0);
}

#[test]
#[ignore = "a measurement, not a check"]
fn measure_large_writes() {
    println!("-- large writes ({})", mode());
    // 1000 entries of two leaves: about 40 KB of YAML
    let entries: Vec<String> = (0..1000)
        .map(|i| format!("p{i}: {{speed: 1000, state: up}}"))
        .collect();
    let yaml = format!("{{{}}}", entries.join(", "));
    let size = yaml.len();
    for (writers, subscribers) in [(1, 0), (4, 0), (4, 4)] {
        let hub = Hub::start(false);
        let edits = 100;
        let subs: Vec<_> = (0..subscribers)
            .map(|s| subscriber(&hub, &format!("s{s}"), writers * edits))
            .collect();
        let text = yaml.clone();
        let time = write_all(&hub, writers, edits, move |_| {
            ("/ports".into(), text.clone())
        });
        let last = subs.into_iter().map(|s| s.join().unwrap()).max();
        let mb = (writers * edits * size) as f64 / (1024.0 * 1024.0) / time.as_secs_f64();
        println!(
            "{writers:>2} writers {subscribers:>3} subscribers: {} edits of {} KB, {mb:.1} MB/s, all told after {:.2?}",
            rate(writers * edits, time),
            size / 1024,
            last.unwrap_or_default()
        );
    }
}

#[test]
#[ignore = "a measurement, not a check"]
fn measure_content_of_now() {
    println!("-- the content of now of a large datastore ({})", mode());
    for entries in [10_000usize, 100_000] {
        let hub = Hub::start(false);
        let mut p = hub.peer("p");
        p.register("main", "/", Registration::owner(0)).unwrap();
        for part in (0..entries).collect::<Vec<_>>().chunks(2_000) {
            let items: Vec<String> = part
                .iter()
                .map(|i| format!("p{i}: {{speed: 1000, state: up}}"))
                .collect();
            p.merge(
                "main",
                "/ports",
                &format!("{{{}}}", items.join(", ")),
                false,
            )
            .unwrap();
        }
        // another peer asks for a small value all the time: how long does it wait?
        let done = Arc::new(AtomicBool::new(false));
        let asker = {
            let (mut q, done) = (hub.peer("q"), done.clone());
            std::thread::spawn(move || {
                let (mut worst, mut count) = (Duration::ZERO, 0u32);
                while !done.load(Ordering::SeqCst) {
                    let t = Instant::now();
                    q.get("main", "/ports/p1/speed").unwrap();
                    worst = worst.max(t.elapsed());
                    count += 1;
                }
                (worst, count)
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        let readers = 4;
        let start = Instant::now();
        let threads: Vec<_> = (0..readers)
            .map(|r| {
                let mut ui = hub.peer(&format!("ui{r}"));
                std::thread::spawn(move || {
                    let t = Instant::now();
                    ui.register(
                        "main",
                        "/**",
                        Registration {
                            local: true,
                            ..Registration::subscriber()
                        },
                    )
                    .unwrap();
                    t.elapsed()
                })
            })
            .collect();
        let slowest = threads.into_iter().map(|t| t.join().unwrap()).max();
        let all = start.elapsed();
        done.store(true, Ordering::SeqCst);
        let (worst, count) = asker.join().unwrap();
        println!(
            "{entries:>7} entries: {readers} local subscriptions synced after {all:.2?} (slowest {:.2?}); a small get waited {worst:.2?} at the most ({count} gets)",
            slowest.unwrap_or_default()
        );
    }
}

/// The processor time of the process `pid` in seconds, and its memory (RSS) in KB.
fn usage(pid: u32) -> (f64, u64) {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    // after the name, which can have spaces: the fields 14 and 15 are in ticks of 10 ms
    let fields: Vec<&str> = stat[stat.rfind(')').unwrap() + 2..].split(' ').collect();
    let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let rss = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    let rss = rss.split_whitespace().nth(1).unwrap().parse().unwrap();
    (ticks as f64 / 100.0, rss)
}

/// Stops a hub in its own process.
struct Process(std::process::Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Connections that stay for a long time, with a steady load. `YDB_LOAD_SECONDS` sets the
/// time of one case (default 20).
#[test]
#[ignore = "a measurement, not a check"]
fn measure_kept_connections() {
    const WRITERS: usize = 8;
    const SUBSCRIBERS: usize = 4;
    const PARTS: usize = 4;
    let seconds = std::env::var("YDB_LOAD_SECONDS").ok();
    let seconds: u64 = seconds.and_then(|s| s.parse().ok()).unwrap_or(20);
    let part = Duration::from_millis(seconds * 1000 / PARTS as u64);
    println!("-- connections that stay, {seconds} s each ({})", mode());
    for (idle, pause_ms) in [(0usize, 10u64), (300, 10), (300, 1)] {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let addr = format!("unix-abstract://ydb-kept-{}-{n}", std::process::id());
        let child = std::process::Command::new(env!("CARGO_BIN_EXE_yhub"))
            .args(["--listen", &addr])
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let _process = Process(child);
        let connect = |name: &str| {
            let end = Instant::now() + Duration::from_secs(5);
            loop {
                match Peer::connect(&addr, PeerOptions::new(name)) {
                    Ok(p) => return p,
                    Err(e) => assert!(Instant::now() < end, "{e}"),
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        // peers that hear of nothing; they only keep their connection
        let mut quiet: Vec<Peer> = (0..idle)
            .map(|i| {
                let mut p = connect(&format!("idle{i}"));
                p.register("main", "/never/**", Registration::subscriber())
                    .unwrap();
                p
            })
            .collect();
        let s = stop.clone();
        let keeper = std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                for p in &mut quiet {
                    p.poll(Duration::ZERO).unwrap();
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            quiet.iter().filter(|p| p.connected()).count()
        });
        let told = Arc::new(AtomicUsize::new(0));
        let subs: Vec<_> = (0..SUBSCRIBERS)
            .map(|i| {
                let mut p = connect(&format!("s{i}"));
                p.register(
                    "main",
                    "/**",
                    Registration {
                        initial: false,
                        ..Registration::subscriber()
                    },
                )
                .unwrap();
                let (s, told) = (stop.clone(), told.clone());
                std::thread::spawn(move || {
                    while !s.load(Ordering::SeqCst) {
                        for i in p.poll(Duration::from_millis(50)).unwrap() {
                            let is = matches!(i, Incoming::Change { .. });
                            told.fetch_add(usize::from(is), Ordering::SeqCst);
                        }
                    }
                })
            })
            .collect();
        let start = Instant::now();
        let writers: Vec<_> = (0..WRITERS)
            .map(|w| {
                let mut p = connect(&format!("w{w}"));
                p.register("main", &format!("/w{w}"), Registration::owner(0))
                    .unwrap();
                std::thread::spawn(move || {
                    let mut times: Vec<Vec<Duration>> = vec![Vec::new(); PARTS];
                    let mut i = 0u64;
                    loop {
                        let at = (start.elapsed().as_millis() / part.as_millis()) as usize;
                        if at >= PARTS {
                            return times;
                        }
                        let t = Instant::now();
                        p.merge("main", &format!("/w{w}/k"), &i.to_string(), false)
                            .unwrap();
                        times[at].push(t.elapsed());
                        i += 1;
                        std::thread::sleep(Duration::from_millis(pause_ms));
                    }
                })
            })
            .collect();
        let mut before = usage(pid);
        println!("{idle} idle connections, each writer pauses {pause_ms} ms:");
        let mut used = Vec::new();
        for i in 0..PARTS {
            let end = start + part * (i as u32 + 1);
            std::thread::sleep(end.saturating_duration_since(Instant::now()));
            let now = usage(pid);
            used.push(((now.0 - before.0) / part.as_secs_f64() * 100.0, now.1));
            before = now;
        }
        let times: Vec<_> = writers.into_iter().map(|w| w.join().unwrap()).collect();
        let count: usize = times.iter().flatten().map(Vec::len).sum();
        for (i, (cpu, rss)) in used.into_iter().enumerate() {
            let mut all: Vec<Duration> = times.iter().flat_map(|t| t[i].clone()).collect();
            all.sort();
            let at = |q: f64| all[((all.len() - 1) as f64 * q) as usize];
            println!(
                "  part {}: {} edits, reply p50 {:>8.1?} p99 {:>8.1?} max {:>8.1?}, hub {cpu:>4.0}% cpu {rss:>6} KB",
                i + 1,
                rate(all.len(), part),
                at(0.5),
                at(0.99),
                at(1.0)
            );
        }
        // each subscriber hears of each change
        let end = Instant::now() + Duration::from_secs(10);
        while told.load(Ordering::SeqCst) < count * SUBSCRIBERS && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        stop.store(true, Ordering::SeqCst);
        for s in subs {
            s.join().unwrap();
        }
        assert_eq!(told.load(Ordering::SeqCst), count * SUBSCRIBERS);
        assert_eq!(keeper.join().unwrap(), idle, "a connection was lost");
    }
}
