//! The local data of a peer (docs/local-data-design.md).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ydb::{
    DatastoreSpec, Edit, Error, HubOptions, HubServer, Incoming, Peer, PeerOptions, Registration,
    Request, SchemaSpec,
};

mod support;
use support::own_with;

static N: AtomicUsize = AtomicUsize::new(0);

struct Hub {
    addr: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    fn start(options: HubOptions) -> Hub {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let addr = format!("unix-abstract://ydb-local-test-{}-{n}", std::process::id());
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
        }
    }

    fn peer(&self, name: &str) -> Peer {
        Peer::connect(&self.addr, PeerOptions::new(name)).unwrap()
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

/// The local data of `peer` at each path is what the hub has there.
#[track_caller]
fn same(peer: &mut Peer, datastore: &str, paths: &[&str]) {
    for path in paths {
        // the reply of `get` comes after the changes that the hub sent before it
        let hub = peer.get(datastore, path).unwrap();
        let local = peer.read(datastore, path).unwrap();
        assert_eq!(local.yaml, hub.yaml, "{path}");
        assert_eq!(local.stale, hub.stale, "{path}");
    }
}

fn invalid<T: std::fmt::Debug>(r: Result<T, Error>) {
    assert!(matches!(r, Err(Error::InvalidValue(_))), "{r:?}");
}

const PATHS: [&str; 4] = ["/a", "/a/if", "/a/if[name=e0]", "/a/if[name=e0]/mtu"];

#[test]
fn the_local_data_follows_the_hub_without_a_schema() {
    let hub = Hub::start(HubOptions::default());
    let (mut p, mut ui) = (hub.peer("p"), hub.peer("ui"));
    p.register("main", "/", Registration::owner(0)).unwrap();
    p.merge("main", "/a/if[name=e0]/mtu", "1500", false)
        .unwrap();
    p.merge("main", "/b", "1", false).unwrap();
    ui.register(
        "main",
        "/a/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    same(&mut ui, "main", &PATHS);
    let steps: [&dyn Fn(&mut Peer); 9] = [
        &|p| {
            p.merge("main", "/a/if[name=e0]/mtu", "9000", false)
                .unwrap()
        },
        &|p| {
            p.merge("main", "/a/if[name=e1]", "{up: true}", false)
                .unwrap()
        },
        &|p| {
            p.merge("main", "/a/if[name=e0]/addr[ip=1.1.1.1]/len", "8", false)
                .unwrap()
        },
        &|p| {
            let yaml =
                "if: [{name: e0, addr: [{ip: 1.1.1.1, len: 24}, {ip: 2.2.2.2}]}, {name: e2}]";
            p.merge("main", "/a", yaml, false).unwrap()
        },
        // above the pattern: only the part of `/a` is kept
        &|p| {
            p.merge(
                "main",
                "/",
                "{a: {x: 1, if: [{name: e3}]}, b: 2, c: {d: 3}}",
                false,
            )
            .unwrap()
        },
        &|p| {
            p.edit(
                "main",
                &[Edit::replace("/a/if[name=e0]", "{mtu: 1}")],
                false,
            )
            .unwrap()
        },
        &|p| p.delete("main", "/a/if[name=e1]").unwrap(),
        &|p| p.remove("main", "/a/x").unwrap(),
        &|p| p.merge("main", "/a/tags", "[x, y]", false).unwrap(),
    ];
    for (i, step) in steps.iter().enumerate() {
        step(&mut p);
        same(&mut ui, "main", &PATHS);
        same(&mut ui, "main", &["/a/if[name=e0]/addr", "/a/tags", "/a/x"]);
        let all = ui.read("main", "/").unwrap().yaml.unwrap_or_default();
        assert!(
            !all.contains("b:") && !all.contains("c:"),
            "step {i}: {all}"
        );
    }
    p.delete("main", "/a").unwrap();
    same(&mut ui, "main", &PATHS);
    assert_eq!(ui.read("main", "/a").unwrap().yaml, None);
}

const MODULE: &str = "module dev { yang-version 1.1; namespace urn:dev; prefix d;
  container ifs {
    list if { key name; leaf name { type string; } leaf mtu { type uint16; }
      list addr { key ip; leaf ip { type string; } leaf len { type uint8; } }
      leaf-list tag { type string; } }
    list route { key \"dst via\"; leaf dst { type string; } leaf via { type string; }
      leaf metric { type uint8; } } }
  container sys { leaf name { type string; } } }";

#[test]
fn the_local_data_follows_the_hub_with_a_schema() {
    let dir = std::env::temp_dir().join(format!("ydb-local-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("dev.yang");
    std::fs::write(&file, MODULE).unwrap();
    let hub = Hub::start(HubOptions {
        schemas: vec![SchemaSpec {
            name: "dev".into(),
            files: vec![file],
            search: vec![],
        }],
        datastores: vec![DatastoreSpec {
            schema: Some("dev".into()),
            ..DatastoreSpec::new("running")
        }],
        ..HubOptions::default()
    });
    std::fs::remove_dir_all(&dir).unwrap();
    let (mut w, mut ui) = (hub.peer("w"), hub.peer("ui"));
    w.merge("running", "/sys/name", "r1", false).unwrap();
    // the first content is empty: the first changes make the lists
    ui.register(
        "running",
        "/ifs/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    let paths = [
        "/ifs",
        "/ifs/if",
        "/ifs/if[name=e0]",
        "/ifs/if[name=e0]/addr",
        "/ifs/if[name=e0]/tag",
        "/ifs/route",
    ];
    same(&mut ui, "running", &paths);
    let steps: [&dyn Fn(&mut Peer); 8] = [
        &|w| {
            w.merge("running", "/ifs/if[name=e0]/mtu", "1500", false)
                .unwrap()
        },
        &|w| {
            w.merge(
                "running",
                "/ifs/if[name=e0]/addr[ip=1.1.1.1]/len",
                "8",
                false,
            )
            .unwrap()
        },
        &|w| {
            let yaml = "if: [{name: e0, addr: [{ip: 1.1.1.1, len: 24}, {ip: 2.2.2.2}], tag: [a]}, {name: e1}]";
            w.merge("running", "/ifs", yaml, false).unwrap()
        },
        &|w| {
            w.merge("running", "/ifs/if[name=e0]/tag", "[a, b]", false)
                .unwrap()
        },
        &|w| {
            w.merge(
                "running",
                "/",
                "{ifs: {if: [{name: e0, mtu: 9000}]}, sys: {name: r2}}",
                false,
            )
            .unwrap()
        },
        &|w| {
            w.merge("running", "/ifs/route[dst=d][via=v]/metric", "1", false)
                .unwrap()
        },
        &|w| {
            w.merge(
                "running",
                "/ifs",
                "route: [{dst: d, via: v, metric: 2}, {dst: d, via: w}]",
                false,
            )
            .unwrap()
        },
        &|w| {
            w.delete("running", "/ifs/if[name=e0]/addr[ip=1.1.1.1]")
                .unwrap()
        },
    ];
    for (i, step) in steps.iter().enumerate() {
        step(&mut w);
        same(&mut ui, "running", &paths);
        let all = ui.read("running", "/").unwrap().yaml.unwrap_or_default();
        assert!(!all.contains("sys"), "step {i}: {all}");
    }
}

#[test]
fn an_owner_has_the_data_that_it_wrote_when_the_edit_returns() {
    let hub = Hub::start(HubOptions::default());
    let mut p = hub.peer("p");
    p.register("main", "/s", Registration::owner(0)).unwrap();
    p.register(
        "main",
        "/s",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    p.merge("main", "/s/fan[name=f0]/rpm", "1200", false)
        .unwrap();
    let got = p.read("main", "/s/fan[name=f0]/rpm").unwrap();
    assert_eq!(got.yaml.as_deref().map(str::trim), Some("1200"));
    // the hub refuses this edit, so the local data does not get it
    assert!(p.delete("main", "/s/fan[name=f9]").is_err());
    assert!(p
        .edit("main", &[Edit::create("/s/fan[name=f0]/rpm", "1")], false)
        .is_err());
    assert_eq!(p.read("main", "/s/fan[name=f0]/rpm").unwrap(), got);
    // a request of `start` keeps data too
    let id = p
        .start(Request::Register {
            datastore: "main".into(),
            path: "/t/**".into(),
            registration: Registration::subscriber(),
        })
        .unwrap();
    while !p
        .poll(Duration::from_secs(5))
        .unwrap()
        .iter()
        .any(|i| matches!(i, Incoming::Synced { reg } if *reg == id))
    {}
    assert_eq!(p.read("main", "/t").unwrap().yaml, None);
}

#[test]
fn a_program_gets_the_events_of_a_local_subscription_without_tags() {
    let hub = Hub::start(HubOptions::default());
    let (mut p, mut ui) = (hub.peer("p"), hub.peer("ui"));
    p.register("main", "/a", Registration::owner(0)).unwrap();
    p.merge("main", "/a/if[name=e0]/mtu", "1500", false)
        .unwrap();
    let sub = ui
        .register(
            "main",
            "/a/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    let plain = ui
        .register("main", "/a/if/**", Registration::subscriber())
        .unwrap();
    let mut yamls = Vec::new();
    let mut synced = 0;
    let end = Instant::now() + Duration::from_secs(5);
    while synced < 2 && Instant::now() < end {
        for i in ui.poll(Duration::from_millis(100)).unwrap() {
            match i {
                Incoming::Change { reg: s, yaml, .. } => {
                    assert!(s == sub || s == plain);
                    yamls.push(yaml.unwrap());
                }
                Incoming::Synced { .. } => synced += 1,
                other => panic!("{other:?}"),
            }
        }
    }
    assert_eq!(yamls.len(), 2);
    for y in yamls {
        assert!(y.contains("name: e0") && !y.contains('!'), "{y}");
    }
    // the other subscription does not change the local data a second time
    same(&mut ui, "main", &PATHS);
}

#[test]
fn the_options_of_subscribe_say_what_comes_first_and_what_is_kept() {
    let hub = Hub::start(HubOptions::default());
    let (mut p, mut ui) = (hub.peer("p"), hub.peer("ui"));
    p.register("main", "/a", Registration::owner(0)).unwrap();
    p.merge("main", "/a/x", "1", false).unwrap();
    // the default: the content of now, and the peer keeps it
    let default = Registration::subscriber();
    assert!(default.initial && default.local);
    let kept = ui
        .register("main", "/a/**", Registration::subscriber())
        .unwrap();
    assert_eq!(
        ui.read("main", "/a/x").unwrap().yaml.as_deref(),
        Some("1\n")
    );
    ui.unregister(kept).unwrap();
    // without `local`, the peer keeps nothing
    let options = Registration {
        local: false,
        ..Registration::subscriber()
    };
    let plain = ui.register("main", "/a/**", options).unwrap();
    invalid(ui.read("main", "/a/x"));
    ui.unregister(plain).unwrap();
    // Without the content of now, the peer keeps nothing: a copy needs that content.
    // Nothing comes before the first change: no `Synced`.
    let mut late = hub.peer("late");
    late.register(
        "main",
        "/a/**",
        Registration {
            initial: false,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    let first = late.poll(std::time::Duration::from_millis(100)).unwrap();
    assert!(first.is_empty(), "{first:?}");
    invalid(late.read("main", "/a/x"));
}

#[test]
fn a_local_subscription_that_cannot_work_is_refused() {
    let hub = Hub::start(HubOptions::default());
    let mut ui = hub.peer("ui");
    invalid(ui.register(
        "main",
        "a",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    ));
    invalid(ui.read("main", "/a"));
    ui.register(
        "main",
        "/a/b/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    ui.register(
        "main",
        "/a/c",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    // patterns with a wildcard
    ui.register(
        "main",
        "/w/*/x",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    ui.register(
        "main",
        "/w/*/y",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    invalid(ui.read("main", "/w/k/z"));
    assert_eq!(ui.read("main", "/w/k/x").unwrap().yaml, None);
    ui.register(
        "other",
        "/a/b",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap_err();
    invalid(ui.read("other", "/a/b"));
    // what is not kept is not "no data"
    invalid(ui.read("main", "/a/d"));
    invalid(ui.read("main", "/x"));
    invalid(ui.read("main", "/a/*"));
    invalid(ui.read("main", "a"));
    assert_eq!(ui.read("main", "/a").unwrap().yaml, None);
    assert_eq!(ui.read("main", "/a/b/c/d").unwrap().yaml, None);
}

#[test]
fn a_pattern_with_a_wildcard_keeps_only_what_it_matches() {
    let hub = Hub::start(HubOptions::default());
    let (mut p, mut ui) = (hub.peer("p"), hub.peer("ui"));
    p.register("main", "/", Registration::owner(0)).unwrap();
    // the path makes a list with the key `name`
    p.merge(
        "main",
        "/a/if[name=e0]",
        "{mtu: 1500, up: true, st: {rx: 1, tx: 2}}",
        false,
    )
    .unwrap();
    p.merge("main", "/a/if[name=e0]/addr[ip=1]/len", "8", false)
        .unwrap();
    let mtu = ui
        .register(
            "main",
            "/a/if/*/mtu",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    ui.register(
        "main",
        "/a/if/*/st/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    ui.register(
        "main",
        "/a/if/*/addr/*/len",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    let held = [
        "/a/if[name=e0]/mtu",
        "/a/if[name=e0]/st",
        "/a/if[name=e0]/st/rx",
        "/a/if[name=e0]/addr[ip=1]/len",
        "/a/if[name=e1]/mtu",
        "/a/if[name=e1]/st",
        "/a/if[name=e1]/addr[ip=2]/len",
    ];
    let check = |ui: &mut Peer, step: &str| {
        same(ui, "main", &held);
        let all = ui.read("main", "/").unwrap().yaml.unwrap_or_default();
        assert!(
            !all.contains("up") && !all.contains("other"),
            "{step}: {all}"
        );
    };
    check(&mut ui, "first");
    let steps: [&dyn Fn(&mut Peer); 8] = [
        &|p| {
            p.merge("main", "/a/if[name=e0]/mtu", "9000", false)
                .unwrap()
        },
        &|p| {
            p.merge(
                "main",
                "/a/if[name=e0]",
                "{up: false, st: {rx: 5}, other: 1}",
                false,
            )
            .unwrap()
        },
        &|p| {
            let yaml = "if: [{name: e1, mtu: 1, up: true, st: {tx: 1}}]";
            p.merge("main", "/a", yaml, false).unwrap()
        },
        &|p| {
            p.merge(
                "main",
                "/",
                "{a: {if: [{name: e0, mtu: 2, up: true}]}, other: 1}",
                false,
            )
            .unwrap()
        },
        &|p| {
            p.merge(
                "main",
                "/a/if[name=e1]/addr[ip=2]",
                "{len: 24, other: x}",
                false,
            )
            .unwrap()
        },
        &|p| p.delete("main", "/a/if[name=e0]/st/rx").unwrap(),
        &|p| {
            p.edit(
                "main",
                &[Edit::replace("/a/if[name=e1]", "{mtu: 7, up: true}")],
                false,
            )
            .unwrap()
        },
        &|p| p.delete("main", "/a/if[name=e0]").unwrap(),
    ];
    for (i, step) in steps.iter().enumerate() {
        step(&mut p);
        check(&mut ui, &i.to_string());
    }
    // what a pattern does not match is not kept
    invalid(ui.read("main", "/a/if[name=e1]/up"));
    // the end of one subscription removes only its data
    ui.unregister(mtu).unwrap();
    invalid(ui.read("main", "/a/if[name=e1]/mtu"));
    same(
        &mut ui,
        "main",
        &["/a/if[name=e1]/st", "/a/if[name=e1]/addr[ip=2]/len"],
    );
    let all = ui.read("main", "/").unwrap().yaml.unwrap();
    assert!(!all.contains("mtu"), "{all}");
}

#[test]
fn the_end_of_a_local_subscription_removes_its_data() {
    let hub = Hub::start(HubOptions::default());
    let (mut p, mut ui) = (hub.peer("p"), hub.peer("ui"));
    p.register("main", "/a", Registration::owner(0)).unwrap();
    p.merge("main", "/a", "{x: 1, y: 2}", false).unwrap();
    let x = ui
        .register(
            "main",
            "/a/x",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    ui.register(
        "main",
        "/a/y",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    same(&mut ui, "main", &["/a/x", "/a/y"]);
    ui.unregister(x).unwrap();
    invalid(ui.read("main", "/a/x"));
    same(&mut ui, "main", &["/a/y"]);
    let all = ui.read("main", "/").unwrap().yaml.unwrap();
    assert!(!all.contains('x'), "{all}");
    // the path can be kept again
    ui.register(
        "main",
        "/a/x",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    same(&mut ui, "main", &["/a/x", "/a/y"]);
}

#[test]
fn the_local_data_is_stale_when_its_owner_or_the_hub_is_lost() {
    let mut hub = Hub::start(HubOptions::default());
    let (mut p, mut q, mut ui) = (hub.peer("p"), hub.peer("q"), hub.peer("ui"));
    p.register("main", "/a/p", Registration::owner(0)).unwrap();
    q.register("main", "/a/q", Registration::owner(0)).unwrap();
    p.merge("main", "/a/p", "1", false).unwrap();
    q.merge("main", "/a/q", "1", false).unwrap();
    ui.register(
        "main",
        "/a/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    drop(p);
    // the stale message has no reply to wait for
    let end = Instant::now() + Duration::from_secs(5);
    while ui.read("main", "/a/p").unwrap().stale.is_empty() && Instant::now() < end {
        ui.poll(Duration::from_millis(50)).unwrap();
    }
    same(&mut ui, "main", &["/a", "/a/p", "/a/q"]);
    assert_eq!(ui.read("main", "/a/p").unwrap().stale, ["/a/p"]);
    // a new owner writes the path again
    let mut p = hub.peer("p");
    p.register("main", "/a/p", Registration::owner(0)).unwrap();
    p.merge("main", "/a/p", "2", false).unwrap();
    same(&mut ui, "main", &["/a", "/a/p", "/a/q"]);
    assert!(ui.read("main", "/a").unwrap().stale.is_empty());
    hub.end();
    let end = Instant::now() + Duration::from_secs(10);
    while ui.poll(Duration::from_millis(50)).is_ok() && Instant::now() < end {}
    let got = ui.read("main", "/a/q").unwrap();
    assert_eq!(got.yaml.as_deref().map(str::trim), Some("1"));
    assert_eq!(got.stale, ["/a"]);
}

fn local() -> Registration {
    Registration {
        local: true,
        ..Registration::subscriber()
    }
}

#[test]
fn two_local_subscriptions_can_have_the_same_data() {
    let hub = Hub::start(HubOptions::default());
    let (mut p, mut ui) = (hub.peer("p"), hub.peer("ui"));
    p.merge("main", "/a", "{b: {c: 1, d: 2}, x: 1}", false)
        .unwrap();
    let wide = ui.register("main", "/a/**", local()).unwrap();
    ui.register("main", "/a/b/c", local()).unwrap();
    ui.register("main", "/a/b", local()).unwrap();
    same(&mut ui, "main", &["/a", "/a/b", "/a/b/c"]);
    // a change comes one time for each subscription, and the data has it one time
    p.merge("main", "/a/b/c", "5", false).unwrap();
    p.remove("main", "/a/b/d").unwrap();
    p.merge("main", "/a/b/e", "{f: 1}", false).unwrap();
    same(&mut ui, "main", &["/a", "/a/b", "/a/b/c"]);
    // the end of one subscription keeps the data that the others have
    ui.unregister(wide).unwrap();
    same(&mut ui, "main", &["/a/b", "/a/b/c"]);
    invalid(ui.read("main", "/a/x"));
    let all = ui.read("main", "/").unwrap().yaml.unwrap();
    assert!(!all.contains('x'), "{all}");
}

#[test]
fn a_subscriber_with_more_than_one_path_keeps_the_data_of_each_path() {
    let hub = Hub::start(HubOptions::default());
    let (mut p, mut ui) = (hub.peer("p"), hub.peer("ui"));
    p.merge("main", "/a", "{x: 1, y: 2, z: 3}", false).unwrap();
    p.merge("main", "/b", "k: 1", false).unwrap();
    let paths = |more: &[&str]| Registration {
        more_paths: more.iter().map(|p| (*p).to_owned()).collect(),
        ..Registration::subscriber()
    };
    // a path that is no pattern: the registration is refused, and nothing is kept
    invalid(ui.register("main", "/a/x", paths(&["b"])));
    invalid(ui.read("main", "/a/x"));
    let reg = ui
        .register("main", "/a/x", paths(&["/a/y", "/b/**"]))
        .unwrap();
    same(&mut ui, "main", &["/a/x", "/a/y", "/b", "/b/k"]);
    invalid(ui.read("main", "/a/z"));
    p.merge("main", "/a/y", "5", false).unwrap();
    p.merge("main", "/b/n", "{m: 1}", false).unwrap();
    p.merge("main", "/a/z", "9", false).unwrap();
    same(&mut ui, "main", &["/a/x", "/a/y", "/b", "/b/n/m"]);
    let all = ui.read("main", "/a").unwrap().yaml.unwrap();
    assert!(!all.contains('z'), "{all}");
    ui.unregister(reg).unwrap();
    invalid(ui.read("main", "/a/x"));
    invalid(ui.read("main", "/b"));
}

#[test]
fn an_owner_keeps_the_data_of_its_paths_and_reads_it() {
    let hub = Hub::start(HubOptions::default());
    let (mut ui, mut p) = (hub.peer("ui"), hub.peer("p"));
    // the content of now: another peer wrote it before the registration
    ui.merge("main", "/s/mode", "auto", false).unwrap();
    // the system of the owner has this data, and the owner gives it to the hub
    let has = Some("s: {mode: auto}");
    let reg = own_with(&mut p, "main", "/s", Registration::owner(0), has);
    let got = p.read("main", "/s/mode").unwrap();
    assert_eq!(got.yaml.as_deref().map(str::trim), Some("auto"));
    // what the owner writes
    p.merge("main", "/s/rpm", "1200", false).unwrap();
    let got = p.read("main", "/s/rpm").unwrap();
    assert_eq!(got.yaml.as_deref().map(str::trim), Some("1200"));
    // the program did not ask for the changes, so it gets no event of the copy
    let events = p.poll(Duration::from_millis(200)).unwrap();
    assert!(events.is_empty(), "{events:?}");
    // the end of the registration removes the copy
    p.unregister(reg).unwrap();
    invalid(p.read("main", "/s/rpm"));
}

#[test]
fn an_owner_without_the_copy_reads_nothing() {
    let hub = Hub::start(HubOptions::default());
    let mut p = hub.peer("p");
    let no_copy = Registration {
        local: false,
        ..Registration::owner(0)
    };
    p.register("main", "/s", no_copy).unwrap();
    p.merge("main", "/s/rpm", "1200", false).unwrap();
    invalid(p.read("main", "/s/rpm"));
    // the hub has no subscription for it
    let peers = p.list_peers(None).unwrap();
    let mine = peers.iter().find(|i| i.name == "p").unwrap();
    assert!(!mine.registrations[0].subscriber);
}

#[test]
fn an_owner_that_is_a_subscriber_too_gets_the_events() {
    let hub = Hub::start(HubOptions::default());
    let mut p = hub.peer("p");
    let both = Registration {
        subscriber: true,
        ..Registration::owner(0)
    };
    let id = p
        .start(Request::Register {
            datastore: "main".into(),
            path: "/s".into(),
            registration: both,
        })
        .unwrap();
    let mut events = Vec::new();
    while !events.contains(&Incoming::Synced { reg: id }) {
        events.extend(p.poll(Duration::from_secs(5)).unwrap());
    }
}

/// The values of a leaf-list in the hub and in the copy of a subscriber
/// (docs/leaf-list-design.md).
#[test]
fn a_leaf_list_of_state_has_the_same_values_in_a_local_copy() {
    let dir = std::env::temp_dir().join(format!("ydb-local-ll-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("m.yang");
    let module = "module m { yang-version 1.1; namespace 'u:m'; prefix m; container cpu {
      leaf-list use { type uint8; config false; }
      leaf-list bind { type uint8; ordered-by user; } } }";
    std::fs::write(&file, module).unwrap();
    let hub = Hub::start(HubOptions {
        schemas: vec![SchemaSpec {
            name: "m".into(),
            files: vec![file],
            search: vec![],
        }],
        datastores: vec![DatastoreSpec {
            schema: Some("m".into()),
            ..DatastoreSpec::new("running")
        }],
        ..HubOptions::default()
    });
    std::fs::remove_dir_all(&dir).unwrap();
    let (mut w, mut ui) = (hub.peer("w"), hub.peer("ui"));
    own_with(
        &mut w,
        "running",
        "/cpu",
        Registration::owner(0),
        Some("{cpu: {use: [10, 20, 10], bind: [1, 2]}}"),
    );
    ui.register("running", "/cpu", Registration::subscriber())
        .unwrap();
    let has = |ui: &mut Peer, values: &str| {
        same(ui, "running", &["/cpu", "/cpu/use"]);
        let text = ui.read("running", "/cpu/use").unwrap().yaml.unwrap();
        assert_eq!(text.replace("- ", "").trim().replace('\n', " "), values);
    };
    has(&mut ui, "10 20 10");
    for (edit, values) in [
        (Edit::merge("/cpu/use", "[10, 20, 10]"), "10 20 10"),
        (Edit::merge("/cpu/use[1]", "10"), "10 10 10"),
        (Edit::replace("/cpu/use[0]", "30"), "30 10 10"),
        (Edit::remove("/cpu/use[.=10]"), "30 10"),
        (Edit::merge("/cpu", "{use: [10, 10]}"), "30 10 10"),
        (Edit::replace("/cpu/use", "[5, 5]"), "5 5"),
    ] {
        w.edit("running", std::slice::from_ref(&edit), false)
            .unwrap_or_else(|e| panic!("{edit:?}: {e}"));
        has(&mut ui, values);
    }
    // a value of the configuration does not change, and the refusal changes nothing
    for edit in [
        Edit::merge("/cpu/bind[0]", "2"),
        Edit::replace("/cpu/bind[0]", "3"),
        Edit::replace("/cpu/bind[.=1]", "3"),
    ] {
        match w.edit("running", &[edit], false) {
            Err(Error::Remote { code, message, .. }) => {
                assert_eq!(code, "invalid");
                assert!(message.contains("cannot change the value"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }
    let bind = ui.read("running", "/cpu/bind").unwrap().yaml.unwrap();
    assert_eq!(bind.trim(), "- 1\n- 2");
    let change = [
        Edit::remove("/cpu/bind[.=1]"),
        Edit::merge("/cpu/bind[.=3]", "3"),
    ];
    w.edit("running", &change, false).unwrap();
    same(&mut ui, "running", &["/cpu"]);
    let bind = ui.read("running", "/cpu/bind").unwrap().yaml.unwrap();
    assert_eq!(bind.trim(), "- 2\n- 3");
}
