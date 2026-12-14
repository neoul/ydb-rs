//! The local data of a peer (docs/local-data-design.md).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ydb::{
    DatastoreSpec, Edit, Error, HubOptions, HubServer, Incoming, Peer, PeerOptions, Request,
    SchemaSpec,
};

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
        let local = peer.get_local(datastore, path).unwrap();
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
    p.claim("main", "/", 0, "stale").unwrap();
    p.merge("main", "/a/if[name=e0]/mtu", "1500", false)
        .unwrap();
    p.merge("main", "/b", "1", false).unwrap();
    ui.subscribe_local("main", "/a/**").unwrap();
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
        let all = ui.get_local("main", "/").unwrap().yaml.unwrap_or_default();
        assert!(
            !all.contains("b:") && !all.contains("c:"),
            "step {i}: {all}"
        );
    }
    p.delete("main", "/a").unwrap();
    same(&mut ui, "main", &PATHS);
    assert_eq!(ui.get_local("main", "/a").unwrap().yaml, None);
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
            ..DatastoreSpec::any("running")
        }],
        ..HubOptions::default()
    });
    std::fs::remove_dir_all(&dir).unwrap();
    let (mut w, mut ui) = (hub.peer("w"), hub.peer("ui"));
    w.merge("running", "/sys/name", "r1", false).unwrap();
    // the first content is empty: the first changes make the lists
    ui.subscribe_local("running", "/ifs/**").unwrap();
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
        let all = ui
            .get_local("running", "/")
            .unwrap()
            .yaml
            .unwrap_or_default();
        assert!(!all.contains("sys"), "step {i}: {all}");
    }
}

#[test]
fn a_provider_has_the_data_that_it_wrote_when_the_edit_returns() {
    let hub = Hub::start(HubOptions::default());
    let mut p = hub.peer("p");
    p.claim("main", "/s", 0, "stale").unwrap();
    p.subscribe_local("main", "/s").unwrap();
    p.merge("main", "/s/fan[name=f0]/rpm", "1200", false)
        .unwrap();
    let got = p.get_local("main", "/s/fan[name=f0]/rpm").unwrap();
    assert_eq!(got.yaml.as_deref().map(str::trim), Some("1200"));
    // the hub refuses this edit, so the local data does not get it
    assert!(p.merge("main", "/other", "1", false).is_err());
    assert!(p
        .edit("main", &[Edit::create("/s/fan[name=f0]/rpm", "1")], false)
        .is_err());
    assert_eq!(p.get_local("main", "/s/fan[name=f0]/rpm").unwrap(), got);
    // a request of `start` keeps data too
    let id = p
        .start(Request::Subscribe {
            datastore: "main".into(),
            pattern: "/t/**".into(),
            initial: false,
            local: true,
        })
        .unwrap();
    while !p
        .poll(Duration::from_secs(5))
        .unwrap()
        .iter()
        .any(|i| matches!(i, Incoming::Synced { sub } if *sub == id))
    {}
    assert_eq!(p.get_local("main", "/t").unwrap().yaml, None);
}

#[test]
fn a_program_gets_the_events_of_a_local_subscription_without_tags() {
    let hub = Hub::start(HubOptions::default());
    let (mut p, mut ui) = (hub.peer("p"), hub.peer("ui"));
    p.claim("main", "/a", 0, "stale").unwrap();
    p.merge("main", "/a/if[name=e0]/mtu", "1500", false)
        .unwrap();
    let sub = ui.subscribe_local("main", "/a/**").unwrap();
    let plain = ui.subscribe("main", "/a/if/**", true).unwrap();
    let mut yamls = Vec::new();
    let mut synced = 0;
    let end = Instant::now() + Duration::from_secs(5);
    while synced < 2 && Instant::now() < end {
        for i in ui.poll(Duration::from_millis(100)).unwrap() {
            match i {
                Incoming::Change { sub: s, yaml, .. } => {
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
fn a_local_subscription_that_cannot_work_is_refused() {
    let hub = Hub::start(HubOptions::default());
    let mut ui = hub.peer("ui");
    invalid(ui.subscribe_local("main", "a"));
    invalid(ui.get_local("main", "/a"));
    ui.subscribe_local("main", "/a/b/**").unwrap();
    // one change must not come two times
    invalid(ui.subscribe_local("main", "/a/**"));
    invalid(ui.subscribe_local("main", "/a/b/c"));
    invalid(ui.subscribe_local("main", "/a/b"));
    ui.subscribe_local("main", "/a/c").unwrap();
    // patterns with a wildcard: they are refused only if they can have the same data
    ui.subscribe_local("main", "/w/*/x").unwrap();
    ui.subscribe_local("main", "/w/*/y").unwrap();
    invalid(ui.subscribe_local("main", "/w/k/x/z"));
    invalid(ui.subscribe_local("main", "/w/**"));
    invalid(ui.subscribe_local("main", "/**/y"));
    invalid(ui.subscribe_local("main", "/w"));
    invalid(ui.get_local("main", "/w/k/z"));
    assert_eq!(ui.get_local("main", "/w/k/x").unwrap().yaml, None);
    ui.subscribe_local("other", "/a/b").unwrap_err();
    invalid(ui.get_local("other", "/a/b"));
    // what is not kept is not "no data"
    invalid(ui.get_local("main", "/a/d"));
    invalid(ui.get_local("main", "/x"));
    invalid(ui.get_local("main", "/a/*"));
    invalid(ui.get_local("main", "a"));
    assert_eq!(ui.get_local("main", "/a").unwrap().yaml, None);
    assert_eq!(ui.get_local("main", "/a/b/c/d").unwrap().yaml, None);
}

#[test]
fn a_pattern_with_a_wildcard_keeps_only_what_it_matches() {
    let hub = Hub::start(HubOptions::default());
    let (mut p, mut ui) = (hub.peer("p"), hub.peer("ui"));
    p.claim("main", "/", 0, "stale").unwrap();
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
    let mtu = ui.subscribe_local("main", "/a/if/*/mtu").unwrap();
    ui.subscribe_local("main", "/a/if/*/st/**").unwrap();
    ui.subscribe_local("main", "/a/if/*/addr/*/len").unwrap();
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
        let all = ui.get_local("main", "/").unwrap().yaml.unwrap_or_default();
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
    invalid(ui.get_local("main", "/a/if[name=e1]/up"));
    // the end of one subscription removes only its data
    ui.unsubscribe(mtu).unwrap();
    invalid(ui.get_local("main", "/a/if[name=e1]/mtu"));
    same(
        &mut ui,
        "main",
        &["/a/if[name=e1]/st", "/a/if[name=e1]/addr[ip=2]/len"],
    );
    let all = ui.get_local("main", "/").unwrap().yaml.unwrap();
    assert!(!all.contains("mtu"), "{all}");
}

#[test]
fn the_end_of_a_local_subscription_removes_its_data() {
    let hub = Hub::start(HubOptions::default());
    let (mut p, mut ui) = (hub.peer("p"), hub.peer("ui"));
    p.claim("main", "/a", 0, "stale").unwrap();
    p.merge("main", "/a", "{x: 1, y: 2}", false).unwrap();
    let x = ui.subscribe_local("main", "/a/x").unwrap();
    ui.subscribe_local("main", "/a/y").unwrap();
    same(&mut ui, "main", &["/a/x", "/a/y"]);
    ui.unsubscribe(x).unwrap();
    invalid(ui.get_local("main", "/a/x"));
    same(&mut ui, "main", &["/a/y"]);
    let all = ui.get_local("main", "/").unwrap().yaml.unwrap();
    assert!(!all.contains('x'), "{all}");
    // the path can be kept again
    ui.subscribe_local("main", "/a/x").unwrap();
    same(&mut ui, "main", &["/a/x", "/a/y"]);
}

#[test]
fn the_local_data_is_stale_when_its_owner_or_the_hub_is_lost() {
    let mut hub = Hub::start(HubOptions::default());
    let (mut p, mut q, mut ui) = (hub.peer("p"), hub.peer("q"), hub.peer("ui"));
    p.claim("main", "/a/p", 0, "stale").unwrap();
    q.claim("main", "/a/q", 0, "stale").unwrap();
    p.merge("main", "/a/p", "1", false).unwrap();
    q.merge("main", "/a/q", "1", false).unwrap();
    ui.subscribe_local("main", "/a/**").unwrap();
    drop(p);
    // the stale message has no reply to wait for
    let end = Instant::now() + Duration::from_secs(5);
    while ui.get_local("main", "/a/p").unwrap().stale.is_empty() && Instant::now() < end {
        ui.poll(Duration::from_millis(50)).unwrap();
    }
    same(&mut ui, "main", &["/a", "/a/p", "/a/q"]);
    assert_eq!(ui.get_local("main", "/a/p").unwrap().stale, ["/a/p"]);
    // a new owner writes the path again
    let mut p = hub.peer("p");
    p.claim("main", "/a/p", 0, "stale").unwrap();
    p.merge("main", "/a/p", "2", false).unwrap();
    same(&mut ui, "main", &["/a", "/a/p", "/a/q"]);
    assert!(ui.get_local("main", "/a").unwrap().stale.is_empty());
    hub.end();
    let end = Instant::now() + Duration::from_secs(10);
    while ui.poll(Duration::from_millis(50)).is_ok() && Instant::now() < end {}
    let got = ui.get_local("main", "/a/q").unwrap();
    assert_eq!(got.yaml.as_deref().map(str::trim), Some("1"));
    assert_eq!(got.stale, ["/a"]);
}
